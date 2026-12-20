// 実験034: CEX上場のメンテ告知前後の先物-現物ベーシス乖離（型外）
//
// 仮説: 入出金停止/メンテ告知時に、裁定参加者が片側ヘッジ（現物の持ち込み/
// 持ち出し）を外すため、同一取引所内の Perp-現物ベーシスが一時的に広がる。
// Bitget / Gate / KuCoin の入出金ステータス（公開API・鍵なし）を60秒間隔で
// 監視し、停止検出〜復旧+60分のイベント窓内だけ、同一取引所の現物板と
// Perp板（最良気配）の出口込み往復 net を合格判定に数える。平常行も全て
// 記録し「普通の日」のベーシス分布と比較できるようにする。
//
// 合格の形: イベント窓内で出口込み往復 net >= +0.30% のイベントが
// 30日で5件以上（同一 event_id は1件。行数は数えない）。
// source_type は全行 market_ref（最良気配の参照価格。約定保証なし。
// 合格しても仮昇格・要再測）。
// 取れない方向（long_perp_short_spot = 現物ショート/借入必須）は
// direction_feasible=0 で分離し、candidate/qualified に数えない。
// funding は net に入れず分離記録する（exp-008 funding 分離の教訓）。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 43200回 x 60秒 = 30日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SOURCE_TYPE: &str = "market_ref";
const DEFAULT_TRADE_USD: f64 = 65.0; // ¥10,000 相当（想定金額。板の厚みは未測）
const DEFAULT_THRESHOLD_PCT: f64 = 0.30; // 合格の形: 窓内往復 net +0.30%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.10; // 候補帯（終了条件の判定にも使う）
const DEFAULT_POST_RECOVERY_MIN: u64 = 60; // 復旧後も窓に含める分数
const DEFAULT_SPOT_TAKER_PCT: f64 = 0.10; // 前提値（取引所・ティアで異なる）
const DEFAULT_PERP_TAKER_PCT: f64 = 0.06; // 前提値（同上）
const DEFAULT_CALL_INTERVAL_MS: u64 = 200; // API への配慮（直列取得）
const STALE_SEC: u64 = 600; // 直前既知状態からこれ超空いた遷移は窓を開かない
const CLUSTER_SEC: u64 = 600; // 同一取引所でこの間隔内の停止は同一イベント
const SANITY_RAW_PCT: f64 = 5.0; // |raw| がこれ超は異常値として合格に数えない

const CSV_HEADER: &str = "timestamp,exchange,symbol,source_type,\
deposit_enabled_any,withdraw_enabled_any,deposit_chains_enabled,\
withdraw_chains_enabled,chains_total,status_event,event_id,event_phase,\
in_event_window,minutes_since_event_start,spot_bid,spot_ask,perp_bid,\
perp_ask,funding_rate_pct,raw_short_perp_pct,raw_long_perp_pct,direction,\
direction_feasible,raw_spread_pct,cost_pct,roundtrip_net_pct,candidate,\
qualified,is_qualified_event_first,error";

// チェーン固有の入出金メンテが起きうるネイティブ系銘柄を中心に12銘柄。
// 2026-12-20 実測で3取引所とも現物+Perp の USDT ペア存在を確認したものだけ
// （TON は3取引所とも USDT ペア無しのため対象外。DESIGN 参照）。
const SYMBOLS: &[&str] = &[
    "BTC", "ETH", "SOL", "XRP", "DOGE", "ADA", "LINK", "AVAX", "NEAR", "SUI", "TRX", "APT",
];
const EXCHANGES: &[&str] = &["bitget", "gate", "kucoin"];

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
fn env_f64(key: &str, default: f64) -> f64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
fn parse_f64(v: &Value) -> Option<f64> {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| v.as_f64())
}
fn sanitize(s: &str) -> String {
    s.replace(',', ";").replace('\n', " ")
}
fn fmt_opt(v: Option<f64>, prec: usize) -> String {
    match v {
        Some(x) => format!("{x:.prec$}"),
        None => String::new(),
    }
}
fn fmt_bool(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "1",
        Some(false) => "0",
        None => "",
    }
}

/// 入出金ステータスの集約。チェーン単位で取れる取引所は全チェーン分を数え、
/// 通貨単位の KuCoin は chains_total=1 として扱う。
#[derive(Clone, Copy, PartialEq, Debug)]
struct Status {
    deposit_any: bool,     // 1チェーンでも入金可
    withdraw_any: bool,    // 1チェーンでも出金可
    deposit_chains: u32,   // 入金可チェーン数
    withdraw_chains: u32,  // 出金可チェーン数
    chains_total: u32,
}

impl Status {
    fn from_chains(chains: &[(bool, bool)]) -> Option<Status> {
        if chains.is_empty() {
            return None;
        }
        let deposit_chains = chains.iter().filter(|c| c.0).count() as u32;
        let withdraw_chains = chains.iter().filter(|c| c.1).count() as u32;
        Some(Status {
            deposit_any: deposit_chains > 0,
            withdraw_any: withdraw_chains > 0,
            deposit_chains,
            withdraw_chains,
            chains_total: chains.len() as u32,
        })
    }
    /// 一部でも止まっている（全面停止含む）か。初回観測の注記用。
    fn partially_suspended(&self) -> bool {
        self.deposit_chains < self.chains_total || self.withdraw_chains < self.chains_total
    }
}

/// Bitget: data[0].chains[] 全チェーン。rechargeable/withdrawable は文字列。
/// 例（2026-12-20実測）: BTC は BTC/BEP20 可・LIGHTNING 不可で 2/3 が平常。
fn parse_bitget_status(body: &Value) -> Result<Status, String> {
    let chains = body["data"][0]["chains"]
        .as_array()
        .ok_or_else(|| format!("bitget chains missing code={}", body["code"]))?;
    let parsed: Vec<(bool, bool)> = chains
        .iter()
        .map(|c| {
            (
                c["rechargeable"].as_str() == Some("true"),
                c["withdrawable"].as_str() == Some("true"),
            )
        })
        .collect();
    Status::from_chains(&parsed).ok_or_else(|| "bitget chains empty".to_string())
}

/// Gate: chains[] 全チェーン。deposit_disabled/withdraw_disabled は bool。
/// 例（2026-12-20実測）: SUI は SUI チェーン停止・SUINEW 可で 1/2。
fn parse_gate_status(body: &Value) -> Result<Status, String> {
    if let Some(chains) = body["chains"].as_array() {
        if !chains.is_empty() {
            let parsed: Vec<(bool, bool)> = chains
                .iter()
                .map(|c| {
                    (
                        c["deposit_disabled"].as_bool() == Some(false),
                        c["withdraw_disabled"].as_bool() == Some(false),
                    )
                })
                .collect();
            return Status::from_chains(&parsed)
                .ok_or_else(|| "gate chains empty".to_string());
        }
    }
    // chains が無い通貨はトップレベルの disabled フラグで1チェーン扱い
    let dep = body["deposit_disabled"]
        .as_bool()
        .ok_or_else(|| format!("gate status missing label={}", body["label"]))?;
    let wd = body["withdraw_disabled"].as_bool().unwrap_or(true);
    Status::from_chains(&[(!dep, !wd)]).ok_or_else(|| "gate status empty".to_string())
}

/// KuCoin: 通貨単位（チェーン分割なし）。code 400302 等はエラーとして残す。
fn parse_kucoin_status(body: &Value) -> Result<Status, String> {
    if body["code"].as_str() != Some("200000") {
        return Err(format!(
            "kucoin code={} {}",
            body["code"],
            body["msg"].as_str().unwrap_or("")
        ));
    }
    let dep = body["data"]["isDepositEnabled"]
        .as_bool()
        .ok_or("kucoin isDepositEnabled missing")?;
    let wd = body["data"]["isWithdrawEnabled"]
        .as_bool()
        .ok_or("kucoin isWithdrawEnabled missing")?;
    Status::from_chains(&[(dep, wd)]).ok_or_else(|| "kucoin status empty".to_string())
}

fn parse_status(exchange: &str, body: &Value) -> Result<Status, String> {
    match exchange {
        "bitget" => parse_bitget_status(body),
        "gate" => parse_gate_status(body),
        "kucoin" => parse_kucoin_status(body),
        _ => Err(format!("unknown exchange {exchange}")),
    }
}

fn status_url(exchange: &str, symbol: &str) -> String {
    match exchange {
        "bitget" => format!("https://api.bitget.com/api/v2/spot/public/coins?coin={symbol}"),
        "gate" => format!("https://api.gateio.ws/api/v4/spot/currencies/{symbol}"),
        _ => format!("https://api.kucoin.com/api/v1/currencies/{symbol}"),
    }
}

/// 板の最良気配（bid, ask）と funding（取れる取引所のみ。単位は割合）。
#[derive(Clone, Copy)]
struct Book {
    bid: f64,
    ask: f64,
    funding_rate: Option<f64>,
}

fn book_of(bid: Option<f64>, ask: Option<f64>, funding_rate: Option<f64>) -> Option<Book> {
    match (bid, ask) {
        (Some(b), Some(a)) if b > 0.0 && a > 0.0 => Some(Book {
            bid: b,
            ask: a,
            funding_rate,
        }),
        _ => None,
    }
}

/// 一括ティッカーを symbol -> Book に変換する。キーは実験内の銘柄名（BTC等）。
fn parse_spot_tickers(exchange: &str, body: &Value) -> HashMap<String, Book> {
    let mut out = HashMap::new();
    match exchange {
        "bitget" => {
            if let Some(arr) = body["data"].as_array() {
                for t in arr {
                    if let Some(sym) = t["symbol"].as_str().and_then(|s| s.strip_suffix("USDT")) {
                        if let Some(b) =
                            book_of(parse_f64(&t["bidPr"]), parse_f64(&t["askPr"]), None)
                        {
                            out.insert(sym.to_string(), b);
                        }
                    }
                }
            }
        }
        "gate" => {
            if let Some(arr) = body.as_array() {
                for t in arr {
                    if let Some(sym) = t["currency_pair"]
                        .as_str()
                        .and_then(|s| s.strip_suffix("_USDT"))
                    {
                        if let Some(b) = book_of(
                            parse_f64(&t["highest_bid"]),
                            parse_f64(&t["lowest_ask"]),
                            None,
                        ) {
                            out.insert(sym.to_string(), b);
                        }
                    }
                }
            }
        }
        _ => {
            // kucoin: data.ticker[] buy=最良買い気配 sell=最良売り気配
            if let Some(arr) = body["data"]["ticker"].as_array() {
                for t in arr {
                    if let Some(sym) = t["symbol"].as_str().and_then(|s| s.strip_suffix("-USDT"))
                    {
                        if let Some(b) =
                            book_of(parse_f64(&t["buy"]), parse_f64(&t["sell"]), None)
                        {
                            out.insert(sym.to_string(), b);
                        }
                    }
                }
            }
        }
    }
    out
}

fn parse_perp_tickers(exchange: &str, body: &Value) -> HashMap<String, Book> {
    let mut out = HashMap::new();
    match exchange {
        "bitget" => {
            if let Some(arr) = body["data"].as_array() {
                for t in arr {
                    if let Some(sym) = t["symbol"].as_str().and_then(|s| s.strip_suffix("USDT")) {
                        if let Some(b) = book_of(
                            parse_f64(&t["bidPr"]),
                            parse_f64(&t["askPr"]),
                            parse_f64(&t["fundingRate"]),
                        ) {
                            out.insert(sym.to_string(), b);
                        }
                    }
                }
            }
        }
        "gate" => {
            if let Some(arr) = body.as_array() {
                for t in arr {
                    if let Some(sym) = t["contract"]
                        .as_str()
                        .and_then(|s| s.strip_suffix("_USDT"))
                    {
                        if let Some(b) = book_of(
                            parse_f64(&t["highest_bid"]),
                            parse_f64(&t["lowest_ask"]),
                            parse_f64(&t["funding_rate"]),
                        ) {
                            out.insert(sym.to_string(), b);
                        }
                    }
                }
            }
        }
        _ => {
            // kucoin futures: data[] symbol=SOLUSDTM（BTC のみ XBTUSDTM）。
            // funding は一括ティッカーに無いため別途取得する。
            if let Some(arr) = body["data"].as_array() {
                for t in arr {
                    if let Some(raw) = t["symbol"].as_str().and_then(|s| s.strip_suffix("USDTM"))
                    {
                        let sym = if raw == "XBT" { "BTC" } else { raw };
                        if let Some(b) = book_of(
                            parse_f64(&t["bestBidPrice"]),
                            parse_f64(&t["bestAskPrice"]),
                            None,
                        ) {
                            out.insert(sym.to_string(), b);
                        }
                    }
                }
            }
        }
    }
    out
}

fn spot_tickers_url(exchange: &str) -> &'static str {
    match exchange {
        "bitget" => "https://api.bitget.com/api/v2/spot/market/tickers",
        "gate" => "https://api.gateio.ws/api/v4/spot/tickers",
        _ => "https://api.kucoin.com/api/v1/market/allTickers",
    }
}
fn perp_tickers_url(exchange: &str) -> &'static str {
    match exchange {
        "bitget" => "https://api.bitget.com/api/v2/mix/market/tickers?productType=USDT-FUTURES",
        "gate" => "https://api.gateio.ws/api/v4/futures/usdt/tickers",
        _ => "https://api-futures.kucoin.com/api/v1/allTickers",
    }
}
fn kucoin_funding_url(symbol: &str) -> String {
    let base = if symbol == "BTC" { "XBT" } else { symbol };
    format!("https://api-futures.kucoin.com/api/v1/funding-rate/{base}USDTM/current")
}

/// ベーシス計算。両方向の raw と採用方向（raw 最大）を返す。
/// - short_perp_long_spot: Perp bid で売り現物 ask で買う。現物借入不要＝取れる方向
/// - long_perp_short_spot: 現物 bid で売り Perp ask で買う。現物ショート必須＝取れない
/// 出口はベーシスが0へ収束した時点の反対売買を前提に、往復コスト
/// （入口・出口とも現物+Perp の taker）を引く。funding は含めない。
struct Basis {
    raw_short_perp_pct: f64,
    raw_long_perp_pct: f64,
    direction: &'static str,
    feasible: bool,
    raw_spread_pct: f64,
    cost_pct: f64,
    roundtrip_net_pct: f64,
    sanity_ok: bool,
}

fn compute_basis(spot: &Book, perp: &Book, spot_taker_pct: f64, perp_taker_pct: f64) -> Basis {
    let raw_short = (perp.bid / spot.ask - 1.0) * 100.0;
    let raw_long = (spot.bid / perp.ask - 1.0) * 100.0;
    let (direction, feasible, raw) = if raw_short >= raw_long {
        ("short_perp_long_spot", true, raw_short)
    } else {
        ("long_perp_short_spot", false, raw_long)
    };
    let cost = 2.0 * (spot_taker_pct + perp_taker_pct);
    let sanity_ok = raw.abs() <= SANITY_RAW_PCT && spot.bid <= spot.ask && perp.bid <= perp.ask;
    Basis {
        raw_short_perp_pct: raw_short,
        raw_long_perp_pct: raw_long,
        direction,
        feasible,
        raw_spread_pct: raw,
        cost_pct: cost,
        roundtrip_net_pct: raw - cost,
        sanity_ok,
    }
}

/// 合格判定: イベント窓内・取れる方向・異常値でない・net が閾値以上。
/// 窓外の大きな乖離や現物ショート必須方向は数えない（記録は継続）。
fn is_qualified(in_window: bool, basis: &Basis, threshold_pct: f64) -> bool {
    in_window && basis.feasible && basis.sanity_ok && basis.roundtrip_net_pct >= threshold_pct
}

#[derive(Clone, Copy)]
struct ActiveEvent {
    id: u64,
    start_ts: u64,
    recovered_ts: Option<u64>, // 復旧検出時刻。窓は +POST_RECOVERY_MIN で閉じる
}

#[derive(Default)]
struct PairState {
    prev: Option<Status>,
    last_known_ts: u64,
    active: Option<ActiveEvent>,
}

struct Observation {
    status_event: String,
    event_id: Option<u64>,
    event_phase: &'static str, // "suspended" / "post_recovery" / ""
    in_window: bool,
    minutes_since_start: Option<f64>,
}

/// 停止/復旧イベントの追跡（判定前に定義固定。DESIGN 参照）。
/// - 停止: deposit/withdraw の「可チェーン数」減少（全面停止含む）
/// - 復旧: 可チェーン数増加（減少が同時なら mixed_change として窓を維持）
/// - 初回観測は基準でありイベントにしない（停止中なら baseline_suspended と記録）
/// - 取得失敗（None）は遷移として扱わず直前の既知状態と比較する
/// - 直前既知から STALE_SEC 超空いた遷移は event_stale とし窓を開かない
/// - 同一取引所で CLUSTER_SEC 以内に始まった停止は同一 event_id に束ねる
#[derive(Default)]
struct EventTracker {
    pairs: HashMap<String, PairState>,
    // exchange -> (event_id, 開始時刻)。クラスタ判定用
    cluster: HashMap<String, (u64, u64)>,
    next_id: u64,
    qualified_events: HashSet<u64>,
}

impl EventTracker {
    fn observe(
        &mut self,
        exchange: &str,
        symbol: &str,
        status: Option<Status>,
        now: u64,
        post_recovery_sec: u64,
    ) -> Observation {
        let key = format!("{exchange}|{symbol}");
        let st = self.pairs.entry(key).or_default();
        let mut status_event = String::new();

        // 復旧後窓の期限切れでイベントを閉じる
        if let Some(ev) = st.active {
            if let Some(rec) = ev.recovered_ts {
                if now > rec + post_recovery_sec {
                    st.active = None;
                }
            }
        }

        if let Some(cur) = status {
            match st.prev {
                None => {
                    if cur.partially_suspended() {
                        status_event = "baseline_suspended".to_string();
                    }
                }
                Some(prev) => {
                    let decreased = cur.deposit_chains < prev.deposit_chains
                        || cur.withdraw_chains < prev.withdraw_chains;
                    let increased = cur.deposit_chains > prev.deposit_chains
                        || cur.withdraw_chains > prev.withdraw_chains;
                    let stale = now.saturating_sub(st.last_known_ts) > STALE_SEC;
                    if decreased && increased {
                        status_event = "mixed_change".to_string();
                    } else if decreased {
                        if stale {
                            status_event = "event_stale".to_string();
                        } else if let Some(ev) = st.active.as_mut() {
                            // 窓内での追加停止: 同一イベントを延長（復旧済みなら再停止）
                            status_event = if ev.recovered_ts.is_some() {
                                "suspend_again".to_string()
                            } else {
                                "suspend_extend".to_string()
                            };
                            ev.recovered_ts = None;
                        } else {
                            // クラスタ: 同一取引所の直近イベントに束ねる
                            let clustered = self
                                .cluster
                                .get(exchange)
                                .filter(|(_, started)| now.saturating_sub(*started) <= CLUSTER_SEC)
                                .map(|(id, _)| *id);
                            let id = match clustered {
                                Some(id) => id,
                                None => {
                                    self.next_id += 1;
                                    self.cluster.insert(exchange.to_string(), (self.next_id, now));
                                    self.next_id
                                }
                            };
                            st.active = Some(ActiveEvent {
                                id,
                                start_ts: now,
                                recovered_ts: None,
                            });
                            status_event = "suspend_start".to_string();
                        }
                    } else if increased {
                        if stale {
                            // 復旧時刻が特定できない: 窓は検出時点で閉じる（保守側）
                            if st.active.is_some() {
                                status_event = "recover_stale".to_string();
                                st.active = None;
                            } else {
                                status_event = "event_stale".to_string();
                            }
                        } else if let Some(ev) = st.active.as_mut() {
                            if ev.recovered_ts.is_none() {
                                ev.recovered_ts = Some(now);
                                status_event = "recover".to_string();
                            }
                        }
                        // アクティブでない増加（基準からの復旧等）はイベントにしない
                    }
                }
            }
            st.prev = Some(cur);
            st.last_known_ts = now;
        }

        match st.active {
            Some(ev) => Observation {
                status_event,
                event_id: Some(ev.id),
                event_phase: if ev.recovered_ts.is_some() {
                    "post_recovery"
                } else {
                    "suspended"
                },
                in_window: true,
                minutes_since_start: Some(now.saturating_sub(ev.start_ts) as f64 / 60.0),
            },
            None => Observation {
                status_event,
                event_id: None,
                event_phase: "",
                in_window: false,
                minutes_since_start: None,
            },
        }
    }

    /// qualified 行を記録し、その event_id で初めてなら true。
    fn mark_qualified(&mut self, event_id: u64) -> bool {
        self.qualified_events.insert(event_id)
    }
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    // 403/429 と未対応（400/404）は再試行せず即記録する（exp-010/031 と同じ）。
    // それ以外は最大3回まで再試行し、間欠失敗を「乖離なし」と誤認しない。
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
        }
        match client
            .get(url)
            .header("Accept", "application/json")
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.map_err(|e| format!("body: {e}"))?;
                return serde_json::from_str(&text).map_err(|e| format!("json: {e}"));
            }
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                let snippet: String = text.chars().take(160).collect();
                last_err = format!("http {status}: {snippet}");
                let code = status.as_u16();
                if code == 403 || code == 429 || code == 400 || code == 404 {
                    return Err(last_err);
                }
            }
            Err(e) => last_err = format!("request: {e:?}"),
        }
    }
    Err(last_err)
}

struct Config {
    rounds: u64,
    interval_sec: u64,
    threshold_pct: f64,
    candidate_pct: f64,
    post_recovery_sec: u64,
    spot_taker_pct: f64,
    perp_taker_pct: f64,
    trade_usd: f64,
    call_interval_ms: u64,
}

impl Config {
    fn from_env() -> Self {
        Config {
            rounds: env_u64("ROUNDS", 43200), // 30日 x 1440回/日
            interval_sec: env_u64("INTERVAL_SEC", 60),
            threshold_pct: env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT),
            candidate_pct: env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT),
            post_recovery_sec: env_u64("POST_RECOVERY_MIN", DEFAULT_POST_RECOVERY_MIN) * 60,
            spot_taker_pct: env_f64("SPOT_TAKER_PCT", DEFAULT_SPOT_TAKER_PCT),
            perp_taker_pct: env_f64("PERP_TAKER_PCT", DEFAULT_PERP_TAKER_PCT),
            trade_usd: env_f64("TRADE_USD", DEFAULT_TRADE_USD),
            call_interval_ms: env_u64("CALL_INTERVAL_MS", DEFAULT_CALL_INTERVAL_MS),
        }
    }
}

#[tokio::main]
async fn main() {
    let cfg = Config::from_env();
    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-034 cex-maintenance-perp-spot-basis: rounds={} interval={}s \
         threshold={}% candidate={}% trade=${} source_type={} -> {path}",
        cfg.rounds, cfg.interval_sec, cfg.threshold_pct, cfg.candidate_pct, cfg.trade_usd,
        SOURCE_TYPE
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("cex-maintenance-perp-spot-basis/0.1")
        .build()
        .expect("client");

    let mut tracker = EventTracker::default();

    for round in 1..=cfg.rounds {
        let ts = now_unix();
        let mut errors = 0usize;
        let mut in_window_rows = 0usize;
        let mut best_line = String::new();
        let mut best_net = f64::MIN;

        for exchange in EXCHANGES {
            // 一括ティッカー（現物・Perp）。失敗したらその取引所の全行に error を残す
            tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
            let spot_books = match get_json(&client, spot_tickers_url(exchange)).await {
                Ok(body) => Ok(parse_spot_tickers(exchange, &body)),
                Err(e) => Err(format!("spot_tickers: {e}")),
            };
            tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
            let perp_books = match get_json(&client, perp_tickers_url(exchange)).await {
                Ok(body) => Ok(parse_perp_tickers(exchange, &body)),
                Err(e) => Err(format!("perp_tickers: {e}")),
            };

            for symbol in SYMBOLS {
                let mut row_errors: Vec<String> = Vec::new();

                tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
                let status = match get_json(&client, &status_url(exchange, symbol)).await {
                    Ok(body) => match parse_status(exchange, &body) {
                        Ok(s) => Some(s),
                        Err(e) => {
                            row_errors.push(format!("status: {e}"));
                            None
                        }
                    },
                    Err(e) => {
                        row_errors.push(format!("status: {e}"));
                        None
                    }
                };
                let obs = tracker.observe(exchange, symbol, status, ts, cfg.post_recovery_sec);
                if obs.in_window {
                    in_window_rows += 1;
                }

                let spot = match &spot_books {
                    Ok(map) => match map.get(*symbol) {
                        Some(b) => Some(*b),
                        None => {
                            row_errors.push("spot book missing".to_string());
                            None
                        }
                    },
                    Err(e) => {
                        row_errors.push(e.clone());
                        None
                    }
                };
                let mut perp = match &perp_books {
                    Ok(map) => match map.get(*symbol) {
                        Some(b) => Some(*b),
                        None => {
                            row_errors.push("perp book missing".to_string());
                            None
                        }
                    },
                    Err(e) => {
                        row_errors.push(e.clone());
                        None
                    }
                };
                // KuCoin の funding は銘柄別エンドポイント（失敗しても net には影響しない。
                // 空欄＝不明とし、0で偽装しない）
                if *exchange == "kucoin" {
                    if let Some(p) = perp.as_mut() {
                        tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
                        match get_json(&client, &kucoin_funding_url(symbol)).await {
                            Ok(body) => {
                                p.funding_rate = parse_f64(&body["data"]["value"]);
                                if p.funding_rate.is_none() {
                                    row_errors.push("funding: value missing".to_string());
                                }
                            }
                            Err(e) => row_errors.push(format!("funding: {e}")),
                        }
                    }
                }

                let basis = match (spot, perp) {
                    (Some(s), Some(p)) => {
                        Some(compute_basis(&s, &p, cfg.spot_taker_pct, cfg.perp_taker_pct))
                    }
                    _ => None,
                };
                let candidate = basis
                    .as_ref()
                    .map(|b| is_qualified(obs.in_window, b, cfg.candidate_pct))
                    .unwrap_or(false);
                let qualified = basis
                    .as_ref()
                    .map(|b| is_qualified(obs.in_window, b, cfg.threshold_pct))
                    .unwrap_or(false);
                let is_first = if qualified {
                    obs.event_id
                        .map(|id| tracker.mark_qualified(id))
                        .unwrap_or(false)
                } else {
                    false
                };
                if let Some(b) = &basis {
                    if b.roundtrip_net_pct > best_net {
                        best_net = b.roundtrip_net_pct;
                        best_line = format!(
                            "top {exchange} {symbol} {} net {:+.3}%{}",
                            b.direction,
                            b.roundtrip_net_pct,
                            if obs.in_window { " [in_window]" } else { "" }
                        );
                    }
                }
                if !row_errors.is_empty() {
                    errors += 1;
                }

                let (dep_any, wd_any, dep_ch, wd_ch, total) = match status {
                    Some(s) => (
                        fmt_bool(Some(s.deposit_any)).to_string(),
                        fmt_bool(Some(s.withdraw_any)).to_string(),
                        s.deposit_chains.to_string(),
                        s.withdraw_chains.to_string(),
                        s.chains_total.to_string(),
                    ),
                    None => Default::default(),
                };
                let _ = writeln!(
                    file,
                    "{ts},{exchange},{symbol},{SOURCE_TYPE},{dep_any},{wd_any},{dep_ch},\
                     {wd_ch},{total},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                    obs.status_event,
                    obs.event_id.map(|id| id.to_string()).unwrap_or_default(),
                    obs.event_phase,
                    if obs.in_window { 1 } else { 0 },
                    fmt_opt(obs.minutes_since_start, 1),
                    fmt_opt(spot.map(|b| b.bid), 8),
                    fmt_opt(spot.map(|b| b.ask), 8),
                    fmt_opt(perp.map(|b| b.bid), 8),
                    fmt_opt(perp.map(|b| b.ask), 8),
                    fmt_opt(perp.and_then(|b| b.funding_rate).map(|r| r * 100.0), 5),
                    fmt_opt(basis.as_ref().map(|b| b.raw_short_perp_pct), 4),
                    fmt_opt(basis.as_ref().map(|b| b.raw_long_perp_pct), 4),
                    basis.as_ref().map(|b| b.direction).unwrap_or(""),
                    basis
                        .as_ref()
                        .map(|b| if b.feasible { "1" } else { "0" })
                        .unwrap_or(""),
                    fmt_opt(basis.as_ref().map(|b| b.raw_spread_pct), 4),
                    fmt_opt(basis.as_ref().map(|b| b.cost_pct), 4),
                    fmt_opt(basis.as_ref().map(|b| b.roundtrip_net_pct), 4),
                    if candidate { 1 } else { 0 },
                    if qualified { 1 } else { 0 },
                    if is_first { 1 } else { 0 },
                    sanitize(&row_errors.join("; ")),
                );
            }
        }

        println!(
            "[{round}/{}] ts={ts} errors={errors} in_window_rows={in_window_rows} \
             qualified_events={} | {}",
            cfg.rounds,
            tracker.qualified_events.len(),
            if best_line.is_empty() {
                "⚠️ no book".to_string()
            } else {
                best_line
            }
        );
        let _ = file.flush();
        if round < cfg.rounds {
            tokio::time::sleep(Duration::from_secs(cfg.interval_sec)).await;
        }
    }
    println!(
        "done qualified_events={} -> {path}",
        tracker.qualified_events.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(dep_chains: u32, wd_chains: u32, total: u32) -> Status {
        Status {
            deposit_any: dep_chains > 0,
            withdraw_any: wd_chains > 0,
            deposit_chains: dep_chains,
            withdraw_chains: wd_chains,
            chains_total: total,
        }
    }
    fn book(bid: f64, ask: f64) -> Book {
        Book {
            bid,
            ask,
            funding_rate: None,
        }
    }

    #[test]
    fn basis_direction_feasibility_and_net_identity() {
        // Perp が現物より高い: short_perp_long_spot（取れる方向）
        let b = compute_basis(&book(100.0, 100.1), &book(100.8, 100.9), 0.10, 0.06);
        assert_eq!(b.direction, "short_perp_long_spot");
        assert!(b.feasible);
        // raw = 100.8/100.1-1 = +0.6993%、cost = 2*(0.10+0.06)=0.32%
        assert!((b.raw_spread_pct - 0.6993).abs() < 0.001);
        assert!((b.cost_pct - 0.32).abs() < 1e-9);
        assert!((b.roundtrip_net_pct - (b.raw_spread_pct - b.cost_pct)).abs() < 1e-9);
        assert!(b.sanity_ok);

        // 現物が Perp より高い: long_perp_short_spot（現物ショート必須＝取れない）
        let b = compute_basis(&book(101.0, 101.1), &book(100.0, 100.1), 0.10, 0.06);
        assert_eq!(b.direction, "long_perp_short_spot");
        assert!(!b.feasible);

        // 平常時（ベーシスほぼ0）: 両方向 raw はスプレッド分マイナス
        let b = compute_basis(&book(100.0, 100.05), &book(100.02, 100.07), 0.10, 0.06);
        assert!(b.raw_short_perp_pct < 0.0 && b.raw_long_perp_pct < 0.0);
        assert!(b.roundtrip_net_pct < 0.0);
    }

    #[test]
    fn qualified_requires_window_feasible_threshold_sanity() {
        // 窓内・取れる方向・net +0.379% >= +0.30% → 合格
        let good = compute_basis(&book(100.0, 100.1), &book(100.8, 100.9), 0.10, 0.06);
        assert!(is_qualified(true, &good, 0.30));
        // 窓外は同じ乖離でも数えない
        assert!(!is_qualified(false, &good, 0.30));
        // 候補帯 +0.10% では候補になる
        assert!(is_qualified(true, &good, 0.10));
        // 現物ショート必須方向は窓内でも数えない
        let short_spot = compute_basis(&book(101.0, 101.1), &book(100.0, 100.1), 0.10, 0.06);
        assert!(!is_qualified(true, &short_spot, 0.30));
        // 異常値（raw > 5%）は数えない
        let anomaly = compute_basis(&book(100.0, 100.1), &book(110.0, 110.1), 0.10, 0.06);
        assert!(!anomaly.sanity_ok);
        assert!(!is_qualified(true, &anomaly, 0.30));
        // 閾値未満は数えない
        let small = compute_basis(&book(100.0, 100.1), &book(100.4, 100.5), 0.10, 0.06);
        assert!(!is_qualified(true, &small, 0.30));
    }

    #[test]
    fn suspend_opens_window_recovery_closes_after_post_period() {
        let mut tr = EventTracker::default();
        let post = 3600;
        // 初回は基準。イベントにしない
        let o = tr.observe("gate", "SOL", Some(st(1, 1, 1)), 0, post);
        assert!(!o.in_window && o.status_event.is_empty());
        // 停止検出で窓が開く
        let o = tr.observe("gate", "SOL", Some(st(0, 0, 1)), 60, post);
        assert_eq!(o.status_event, "suspend_start");
        assert!(o.in_window && o.event_phase == "suspended" && o.event_id == Some(1));
        // 停止継続中も窓内
        let o = tr.observe("gate", "SOL", Some(st(0, 0, 1)), 3600, post);
        assert!(o.in_window && o.status_event.is_empty());
        assert!((o.minutes_since_start.unwrap() - 59.0).abs() < 0.01);
        // 復旧後も60分は窓内（post_recovery）
        let o = tr.observe("gate", "SOL", Some(st(1, 1, 1)), 3660, post);
        assert_eq!(o.status_event, "recover");
        assert!(o.in_window && o.event_phase == "post_recovery");
        let o = tr.observe("gate", "SOL", Some(st(1, 1, 1)), 3660 + 3600, post);
        assert!(o.in_window);
        // 復旧+60分超で窓が閉じる
        let o = tr.observe("gate", "SOL", Some(st(1, 1, 1)), 3660 + 3601, post);
        assert!(!o.in_window && o.event_id.is_none());
    }

    #[test]
    fn partial_chain_suspend_and_cluster_and_baseline() {
        let mut tr = EventTracker::default();
        let post = 3600;
        // 初回から一部停止（Gate SUI 型: 1/2）は基準でありイベントにしない
        let o = tr.observe("gate", "SUI", Some(st(1, 1, 2)), 0, post);
        assert_eq!(o.status_event, "baseline_suspended");
        assert!(!o.in_window);
        // 基準からの復旧もイベントにしない
        let o = tr.observe("gate", "SUI", Some(st(2, 2, 2)), 60, post);
        assert!(!o.in_window && o.status_event.is_empty());
        // 部分停止（2/2 -> 1/2）でイベント開始
        let o = tr.observe("gate", "SUI", Some(st(1, 2, 2)), 120, post);
        assert_eq!(o.status_event, "suspend_start");
        assert_eq!(o.event_id, Some(1));
        // 同一取引所で10分以内の別銘柄停止は同一 event_id（1回のメンテ=1件）
        tr.observe("gate", "SOL", Some(st(1, 1, 1)), 120, post);
        let o = tr.observe("gate", "SOL", Some(st(0, 1, 1)), 180, post);
        assert_eq!(o.event_id, Some(1));
        // 別取引所は別イベント
        tr.observe("bitget", "SOL", Some(st(1, 1, 1)), 120, post);
        let o = tr.observe("bitget", "SOL", Some(st(0, 0, 1)), 180, post);
        assert_eq!(o.event_id, Some(2));
        // 窓内での追加停止は延長（同一 id、復旧タイマーリセット）
        let o = tr.observe("gate", "SUI", Some(st(0, 0, 2)), 240, post);
        assert_eq!(o.status_event, "suspend_extend");
        assert_eq!(o.event_id, Some(1));
    }

    #[test]
    fn unknown_and_stale_do_not_fake_events() {
        let mut tr = EventTracker::default();
        let post = 3600;
        tr.observe("kucoin", "ETH", Some(st(1, 1, 1)), 0, post);
        // 取得失敗は遷移にしない
        let o = tr.observe("kucoin", "ETH", None, 60, post);
        assert!(!o.in_window && o.status_event.is_empty());
        // 失敗を挟んでも直前既知と比較して停止を検出する
        let o = tr.observe("kucoin", "ETH", Some(st(0, 0, 1)), 120, post);
        assert_eq!(o.status_event, "suspend_start");
        // 長い空白（>STALE_SEC）後の復旧は時刻特定不能として窓を即閉じる
        let o = tr.observe("kucoin", "ETH", Some(st(1, 1, 1)), 120 + STALE_SEC + 60, post);
        assert_eq!(o.status_event, "recover_stale");
        assert!(!o.in_window);
        // 長い空白後の停止は窓を開かない（水増し防止）
        let o = tr.observe("kucoin", "ETH", Some(st(0, 0, 1)), 120 + 2 * STALE_SEC + 120, post);
        assert_eq!(o.status_event, "event_stale");
        assert!(!o.in_window);
    }

    #[test]
    fn qualified_event_counted_once_per_event() {
        let mut tr = EventTracker::default();
        assert!(tr.mark_qualified(1));
        assert!(!tr.mark_qualified(1)); // 同一イベントの複数行は1件
        assert!(tr.mark_qualified(2));
        assert_eq!(tr.qualified_events.len(), 2);
    }

    #[test]
    fn parse_statuses_from_measured_fixtures() {
        // 2026-12-20 実測: Bitget BTC は BTC/BEP20 可・LIGHTNING 不可
        let body: Value = serde_json::json!({"code":"00000","data":[{"coin":"BTC","chains":[
            {"chain":"BTC","rechargeable":"true","withdrawable":"true"},
            {"chain":"BEP20","rechargeable":"true","withdrawable":"true"},
            {"chain":"LIGHTNING","rechargeable":"false","withdrawable":"false"}]}]});
        let s = parse_bitget_status(&body).unwrap();
        assert_eq!((s.deposit_chains, s.withdraw_chains, s.chains_total), (2, 2, 3));
        assert!(s.deposit_any && s.partially_suspended());
        // 2026-12-20 実測: Gate SUI は SUI 停止・SUINEW 可
        let body: Value = serde_json::json!({"currency":"SUI","chains":[
            {"name":"SUI","deposit_disabled":true,"withdraw_disabled":true},
            {"name":"SUINEW","deposit_disabled":false,"withdraw_disabled":false}]});
        let s = parse_gate_status(&body).unwrap();
        assert_eq!((s.deposit_chains, s.chains_total), (1, 2));
        // KuCoin 通貨単位
        let body: Value = serde_json::json!({"code":"200000","data":
            {"isDepositEnabled":true,"isWithdrawEnabled":false}});
        let s = parse_kucoin_status(&body).unwrap();
        assert_eq!((s.deposit_chains, s.withdraw_chains, s.chains_total), (1, 0, 1));
        // KuCoin エラーコードは Err（ゼロ偽装しない）
        let body: Value = serde_json::json!({"code":"400302","msg":"restricted"});
        assert!(parse_kucoin_status(&body).is_err());
    }

    #[test]
    fn parse_tickers_from_measured_fixtures() {
        // Bitget Perp SOL（2026-12-20 実測値）
        let body: Value = serde_json::json!({"code":"00000","data":[
            {"symbol":"SOLUSDT","bidPr":"59.47","askPr":"59.471","fundingRate":"0.0001"}]});
        let m = parse_perp_tickers("bitget", &body);
        let b = m["SOL"];
        assert!((b.bid - 59.47).abs() < 1e-9 && (b.funding_rate.unwrap() - 0.0001).abs() < 1e-12);
        // Gate Perp SOL（同実測値）
        let body: Value = serde_json::json!([
            {"contract":"SOL_USDT","highest_bid":"59.46","lowest_ask":"59.47","funding_rate":"0.0001"}]);
        let m = parse_perp_tickers("gate", &body);
        assert!((m["SOL"].ask - 59.47).abs() < 1e-9);
        // KuCoin Perp は BTC=XBTUSDTM、funding 無し
        let body: Value = serde_json::json!({"code":"200000","data":[
            {"symbol":"XBTUSDTM","bestBidPrice":"46628.7","bestAskPrice":"46628.8"},
            {"symbol":"SOLUSDTM","bestBidPrice":"59.488","bestAskPrice":"59.489"}]});
        let m = parse_perp_tickers("kucoin", &body);
        assert!(m.contains_key("BTC") && m["BTC"].funding_rate.is_none());
        assert!((m["SOL"].bid - 59.488).abs() < 1e-9);
        // KuCoin 現物 buy/sell
        let body: Value = serde_json::json!({"code":"200000","data":{"ticker":[
            {"symbol":"SOL-USDT","buy":"59.30","sell":"59.31"}]}});
        let m = parse_spot_tickers("kucoin", &body);
        assert!((m["SOL"].bid - 59.30).abs() < 1e-9);
    }

    #[test]
    fn header_and_targets_shape() {
        assert_eq!(CSV_HEADER.split(',').count(), 30);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
            "source_type",
            "in_event_window",
            "event_id",
            "direction_feasible",
            "candidate",
            "qualified",
            "is_qualified_event_first",
            "error",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
        assert_eq!(SYMBOLS.len(), 12);
        assert_eq!(EXCHANGES.len(), 3);
        assert_eq!(SOURCE_TYPE, "market_ref");
    }
}
