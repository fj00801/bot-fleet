// 実験019: Solana系メンテ・出金停止解除直後ラグ（型④専用、2026-12-20 実装）
// 取引所が Solana系銘柄の入出金を停止すると裁定の現物輸送脚が切れ、
// CEX 価格と Solana DEX 価格の乖離が開きうる。再開直後は表示更新・着金
// 確認・板の戻りの遅れで乖離が残る可能性があるため、再開イベント
// （false→true 遷移）直後60分窓だけを判定対象に測る。平常行も記録し、
// 「普通の日」の分布と比較できるようにする。
//
// 対象（2026-12-20 curl 実測で鍵なし取得可を確認。詳細と対象外理由は
// DESIGN.md）: Bitget/Gate（8銘柄）・KuCoin（6銘柄）・Coinbase（5銘柄）の
// 入出金ステータス＋板価格、Jupiter lite API の token⇔USDC 両方向 quote。
// Binance 451 / Bybit 403 / OKX ステータス要キーのため対象外。
//
//   raw_buy_cex_pct = (dex_sell_price / cex_ask - 1) * 100
//   raw_buy_dex_pct = (cex_bid / dex_buy_price - 1) * 100
//   net_pct         = 採用方向の raw_spread_pct - cost_pct（判定値）
// cost は CEX taker 前提 + 出金手数料（Bitget 実値/他は前提値）+ ガス前提。
// DEX swap 手数料は Jupiter quote の outAmount に控除済みのため引かない。
//
// 合格の形: 再開直後60分窓で net +0.40%以上が異なる再開イベントで3件以上
// （同一 event_id 内は複数行・複数銘柄でも1件。行数は数えない）。
// 終了条件: 14日で再開イベント0件なら終了（局面が来なかった記録）。
// source_type は全行 pool_quote+market_ref（DEX はプール quote、CEX 板は
// 参照価格で約定保証なし）。raw_spread_pct 全行併記（panel 改善）。
// 取得失敗は error 列に残し、不明ステータスは空欄（0で偽装しない）。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（ROUNDS / INTERVAL_SEC は環境変数で変更可。
//         既定 20160回 × 60秒 = 14日分。動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SOURCE_TYPE: &str = "pool_quote+market_ref";
const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const JUPITER_PRICE: &str = "https://lite-api.jup.ag/price/v3";
const JUPITER_QUOTE: &str = "https://lite-api.jup.ag/swap/v1/quote";
const SOLANA_STATUS: &str = "https://status.solana.com/api/v2/status.json";

const DEFAULT_TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DEFAULT_THRESHOLD_PCT: f64 = 0.40; // 合格の形: 窓内 net +0.40%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.20; // 候補帯（判定材料）
const DEFAULT_EVENT_WINDOW_MIN: u64 = 60; // 再開直後ラグ窓
const DEFAULT_CEX_TAKER_PCT: f64 = 0.10; // 前提値（取引所・ティアで異なる）
const DEFAULT_GAS_USD: f64 = 0.01; // Solana ガス前提（混雑時は増える）
                                   // 出金手数料が公開APIに無い取引所の前提値。Bitget 実測
                                   // USDC(SOL)=0.5 / JUP・BONK は約$1 が根拠の置き方。
const DEFAULT_ASSUMED_WITHDRAW_FEE_USD: f64 = 0.50;
const DEFAULT_CALL_INTERVAL_MS: u64 = 150; // API への配慮（直列取得）
const STALE_SEC: u64 = 600; // 直前既知状態からこれ超空いた再開は窓を開かない
const CLUSTER_SEC: u64 = 600; // 同一取引所でこの間隔内の再開は同一イベント

const CSV_HEADER: &str = "timestamp,exchange,symbol,source_type,withdraw_enabled,\
deposit_enabled,status_event,event_id,minutes_since_resume,in_event_window,\
cex_bid,cex_ask,cex_quote_ccy,dex_sell_price_usd,dex_buy_price_usd,dex_route,\
dex_price_impact_pct,raw_buy_cex_pct,raw_buy_dex_pct,raw_spread_pct,direction,\
cost_pct,withdraw_fee_usd,withdraw_fee_known,net_pct,above_candidate,qualified,\
is_qualified_event_first,solana_network_status,status_note,error";

struct Token {
    symbol: &'static str,
    mint: &'static str,
    decimals: u32,
}

// 価格乖離を測る銘柄（mint/decimals は 2026-12-20 実測確認）
const TOKENS: &[Token] = &[
    Token {
        symbol: "SOL",
        mint: "So11111111111111111111111111111111111111112",
        decimals: 9,
    },
    Token {
        symbol: "JUP",
        mint: "JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN",
        decimals: 6,
    },
    Token {
        symbol: "BONK",
        mint: "DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263",
        decimals: 5,
    },
    Token {
        symbol: "WIF",
        mint: "EKpQGSJtjMFqKZ9KQanSqYXRcF8fBopzLHYxdM65zcjm",
        decimals: 6,
    },
    Token {
        symbol: "RAY",
        mint: "4k3Dyjzvzp8eMZWUXbBCjEvwSkkk59S5iCNLY3QrkX6R",
        decimals: 6,
    },
    Token {
        symbol: "PYTH",
        mint: "HZ1JovNiVvGrGNiiYvEozEVgZ58xaU3RKwX8eACQBCt3",
        decimals: 6,
    },
    Token {
        symbol: "JTO",
        mint: "jtojtomepa8beP8AuQc6eXt5FriJwfFMwQx2v2f9mCL",
        decimals: 9,
    },
];

fn token_of(symbol: &str) -> Option<&'static Token> {
    TOKENS.iter().find(|t| t.symbol == symbol)
}

/// 取引所ごとの対象銘柄。USDC はステータス専用行（価格は測らない）。
/// 除外理由（KuCoin JUP=IP制限 / KuCoin USDC=チェーン不明 /
/// Coinbase JUP=delisted）は DESIGN.md 参照。
fn targets() -> Vec<(&'static str, &'static str)> {
    let mut v = Vec::new();
    for s in ["SOL", "JUP", "BONK", "WIF", "RAY", "PYTH", "JTO", "USDC"] {
        v.push(("bitget", s));
    }
    for s in ["SOL", "JUP", "BONK", "WIF", "RAY", "PYTH", "JTO", "USDC"] {
        v.push(("gate", s));
    }
    for s in ["SOL", "BONK", "WIF", "RAY", "PYTH", "JTO"] {
        v.push(("kucoin", s));
    }
    for s in ["SOL", "BONK", "WIF", "PYTH", "USDC"] {
        v.push(("coinbase", s));
    }
    v
}

fn exchange_symbols(exchange: &str) -> Vec<&'static str> {
    targets()
        .into_iter()
        .filter(|(e, _)| *e == exchange)
        .map(|(_, s)| s)
        .collect()
}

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
    s.replace(',', " ").replace('\n', " ")
}
fn fmt_opt(v: Option<f64>, prec: usize) -> String {
    v.map(|x| format!("{x:.prec$}")).unwrap_or_default()
}
fn fmt_bool(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "1",
        Some(false) => "0",
        None => "", // 不明は空欄。0（停止）と区別する
    }
}

#[derive(Clone, Default, Debug, PartialEq)]
struct Status {
    withdraw: Option<bool>,
    deposit: Option<bool>,
    withdraw_fee_token: Option<f64>, // Bitget のみ実値
    note: String,                    // congestion / withdraw_delayed 等の記録
}

/// Bitget: data[0].chains[] から chain=SOL を選ぶ。
/// withdrawable/rechargeable は文字列 "true"/"false"。
fn parse_bitget_status(body: &Value) -> Result<Status, String> {
    let chains = body["data"][0]["chains"]
        .as_array()
        .ok_or_else(|| format!("bitget chains missing code={}", body["code"]))?;
    let c = chains
        .iter()
        .find(|c| c["chain"].as_str() == Some("SOL"))
        .ok_or("bitget SOL chain missing")?;
    let b = |k: &str| match c[k].as_str() {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    };
    Ok(Status {
        withdraw: b("withdrawable"),
        deposit: b("rechargeable"),
        withdraw_fee_token: parse_f64(&c["withdrawFee"]),
        note: c["congestion"]
            .as_str()
            .map(|s| format!("congestion={s}"))
            .unwrap_or_default(),
    })
}

/// Gate: chains[] から name=SOL を選ぶ。withdraw_disabled 等は bool。
fn parse_gate_status(body: &Value) -> Result<Status, String> {
    let chains = body["chains"]
        .as_array()
        .ok_or_else(|| format!("gate chains missing label={}", body["label"]))?;
    let c = chains
        .iter()
        .find(|c| c["name"].as_str() == Some("SOL"))
        .ok_or("gate SOL chain missing")?;
    let inv = |k: &str| c[k].as_bool().map(|d| !d);
    Ok(Status {
        withdraw: inv("withdraw_disabled"),
        deposit: inv("deposit_disabled"),
        withdraw_fee_token: None,
        note: if c["withdraw_delayed"].as_bool() == Some(true) {
            "withdraw_delayed=1".to_string()
        } else {
            String::new()
        },
    })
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
    Ok(Status {
        withdraw: body["data"]["isWithdrawEnabled"].as_bool(),
        deposit: body["data"]["isDepositEnabled"].as_bool(),
        withdraw_fee_token: None,
        note: String::new(),
    })
}

/// Coinbase: supported_networks[] から id=solana を選ぶ。
/// status=online のみ入出金可とみなす（それ以外は停止扱い、原文を note に残す）。
fn parse_coinbase_status(body: &Value) -> Result<Status, String> {
    let nets = body["supported_networks"]
        .as_array()
        .ok_or("coinbase supported_networks missing")?;
    let n = nets
        .iter()
        .find(|n| n["id"].as_str() == Some("solana"))
        .ok_or("coinbase solana network missing")?;
    let st = n["status"].as_str().unwrap_or("");
    let ok = Some(st == "online");
    Ok(Status {
        withdraw: ok,
        deposit: ok,
        withdraw_fee_token: None,
        note: format!("network_status={st}"),
    })
}

fn parse_status(exchange: &str, body: &Value) -> Result<Status, String> {
    match exchange {
        "bitget" => parse_bitget_status(body),
        "gate" => parse_gate_status(body),
        "kucoin" => parse_kucoin_status(body),
        "coinbase" => parse_coinbase_status(body),
        _ => Err(format!("unknown exchange {exchange}")),
    }
}

fn status_url(exchange: &str, symbol: &str) -> String {
    match exchange {
        "bitget" => format!("https://api.bitget.com/api/v2/spot/public/coins?coin={symbol}"),
        "gate" => format!("https://api.gateio.ws/api/v4/spot/currencies/{symbol}"),
        "kucoin" => format!("https://api.kucoin.com/api/v1/currencies/{symbol}"),
        _ => format!("https://api.exchange.coinbase.com/currencies/{symbol}"),
    }
}

fn ticker_url(exchange: &str, symbol: &str) -> String {
    match exchange {
        "bitget" => {
            format!("https://api.bitget.com/api/v2/spot/market/tickers?symbol={symbol}USDT")
        }
        "gate" => {
            format!("https://api.gateio.ws/api/v4/spot/tickers?currency_pair={symbol}_USDT")
        }
        "kucoin" => {
            format!("https://api.kucoin.com/api/v1/market/orderbook/level1?symbol={symbol}-USDT")
        }
        _ => format!("https://api.exchange.coinbase.com/products/{symbol}-USD/ticker"),
    }
}

/// (bid, ask) を返す。フィールド名は取引所ごとに実測したもの。
fn parse_ticker(exchange: &str, body: &Value) -> Result<(f64, f64), String> {
    let (bid, ask) = match exchange {
        "bitget" => (
            parse_f64(&body["data"][0]["bidPr"]),
            parse_f64(&body["data"][0]["askPr"]),
        ),
        "gate" => (
            parse_f64(&body["highest_bid"]).or_else(|| parse_f64(&body[0]["highest_bid"])),
            parse_f64(&body["lowest_ask"]).or_else(|| parse_f64(&body[0]["lowest_ask"])),
        ),
        "kucoin" => (
            parse_f64(&body["data"]["bestBid"]),
            parse_f64(&body["data"]["bestAsk"]),
        ),
        _ => (parse_f64(&body["bid"]), parse_f64(&body["ask"])),
    };
    match (bid, ask) {
        (Some(b), Some(a)) if b > 0.0 && a > 0.0 => Ok((b, a)),
        _ => Err(format!("{exchange} ticker bid/ask missing")),
    }
}

#[derive(Clone, Debug)]
struct DexQuote {
    sell_price_usd: f64, // token -> USDC 実効価格
    buy_price_usd: f64,  // USDC -> token 実効価格
    route: String,
    price_impact_pct: Option<f64>,
}

/// Jupiter quote の outAmount と route ラベルを取り出す。
fn parse_jupiter_quote(body: &Value) -> Result<(f64, String, Option<f64>), String> {
    let out: f64 = body["outAmount"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| {
            body["error"]
                .as_str()
                .unwrap_or("jupiter outAmount missing")
                .to_string()
        })?;
    let route = body["routePlan"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| r["swapInfo"]["label"].as_str())
                .collect::<Vec<_>>()
                .join("+")
        })
        .unwrap_or_default();
    // priceImpactPct は割合（0.001 = 0.1%）で返るため % に直す
    let impact = parse_f64(&body["priceImpactPct"]).map(|x| x * 100.0);
    Ok((out, route, impact))
}

#[derive(Clone, Debug)]
struct Spread {
    raw_buy_cex_pct: f64,
    raw_buy_dex_pct: f64,
    raw_spread_pct: f64, // 採用方向の raw（net = raw - cost）
    direction: &'static str,
    cost_pct: f64,
    net_pct: f64,
    withdraw_fee_usd: f64,
    withdraw_fee_known: bool,
}

/// 両方向の gross とコストから net 最大の方向を選ぶ。
/// buy_cex_sell_dex: CEX ask で買い、出金して DEX で売る（出金手数料が乗る）
/// buy_dex_sell_cex: DEX で買い、入金して CEX bid で売る（入金手数料は0仮定）
#[allow(clippy::too_many_arguments)]
fn compute_spread(
    cex_bid: f64,
    cex_ask: f64,
    dex: &DexQuote,
    trade_usd: f64,
    cex_taker_pct: f64,
    gas_usd: f64,
    withdraw_fee_token: Option<f64>,
    assumed_withdraw_fee_usd: f64,
) -> Spread {
    let raw_buy_cex_pct = (dex.sell_price_usd / cex_ask - 1.0) * 100.0;
    let raw_buy_dex_pct = (cex_bid / dex.buy_price_usd - 1.0) * 100.0;
    let (withdraw_fee_usd, withdraw_fee_known) = match withdraw_fee_token {
        Some(f) => (f * dex.sell_price_usd, true),
        None => (assumed_withdraw_fee_usd, false),
    };
    let cost_buy_cex = cex_taker_pct + (withdraw_fee_usd + gas_usd) / trade_usd * 100.0;
    let cost_buy_dex = cex_taker_pct + gas_usd / trade_usd * 100.0;
    let net_buy_cex = raw_buy_cex_pct - cost_buy_cex;
    let net_buy_dex = raw_buy_dex_pct - cost_buy_dex;
    if net_buy_cex >= net_buy_dex {
        Spread {
            raw_buy_cex_pct,
            raw_buy_dex_pct,
            raw_spread_pct: raw_buy_cex_pct,
            direction: "buy_cex_sell_dex",
            cost_pct: cost_buy_cex,
            net_pct: net_buy_cex,
            withdraw_fee_usd,
            withdraw_fee_known,
        }
    } else {
        Spread {
            raw_buy_cex_pct,
            raw_buy_dex_pct,
            raw_spread_pct: raw_buy_dex_pct,
            direction: "buy_dex_sell_cex",
            cost_pct: cost_buy_dex,
            net_pct: net_buy_dex,
            withdraw_fee_usd,
            withdraw_fee_known,
        }
    }
}

/// 方向が現在の入出金状態で実行可能か。不明（None）は不可として数えない。
fn direction_feasible(direction: &str, status: &Status) -> bool {
    match direction {
        "buy_cex_sell_dex" => status.withdraw == Some(true),
        "buy_dex_sell_cex" => status.deposit == Some(true),
        _ => false,
    }
}

fn is_qualified(in_window: bool, feasible: bool, net_pct: f64, threshold: f64) -> bool {
    in_window && feasible && net_pct >= threshold
}

#[derive(Clone, Debug)]
struct Window {
    event_id: u64,
    start_ts: u64,
}

#[derive(Default)]
struct PrevState {
    withdraw: Option<bool>,
    deposit: Option<bool>,
    last_known_ts: u64,
}

/// 再開イベント検出と窓管理。
/// - false→true 遷移で窓を開く。初回観測・unknown はイベントにしない
/// - 直前既知状態から STALE_SEC 超空いた再開は resume_stale（窓なし）
/// - SOL/USDC の再開は同一取引所の全銘柄へ波及（チェーン全体の解除）
/// - 同一取引所で CLUSTER_SEC 以内の再開は同一 event_id に束ねる
#[derive(Default)]
struct EventTracker {
    prev: HashMap<(String, String), PrevState>,
    windows: HashMap<(String, String), Window>,
    next_event_id: u64,
    total_resume_events: u64, // 窓を開いたイベント数（束ねた後の件数）
    total_stale: u64,
}

struct Observation {
    status_event: String, // 空 = イベントなし
    window: Option<Window>,
}

impl EventTracker {
    fn active_window(
        &self,
        exchange: &str,
        symbol: &str,
        now: u64,
        window_sec: u64,
    ) -> Option<Window> {
        self.windows
            .get(&(exchange.to_string(), symbol.to_string()))
            .filter(|w| now.saturating_sub(w.start_ts) <= window_sec)
            .cloned()
    }

    /// 同一取引所で CLUSTER_SEC 以内に始まった窓があればその event_id を再利用。
    fn cluster_event_id(&self, exchange: &str, now: u64) -> Option<u64> {
        self.windows
            .iter()
            .filter(|((e, _), w)| e == exchange && now.saturating_sub(w.start_ts) <= CLUSTER_SEC)
            .map(|(_, w)| w.event_id)
            .min()
    }

    fn observe(
        &mut self,
        exchange: &str,
        symbol: &str,
        status: &Status,
        now: u64,
        window_sec: u64,
    ) -> Observation {
        let key = (exchange.to_string(), symbol.to_string());
        let prev = self.prev.entry(key.clone()).or_default();
        let resume_withdraw = prev.withdraw == Some(false) && status.withdraw == Some(true);
        let resume_deposit = prev.deposit == Some(false) && status.deposit == Some(true);
        let stale = (resume_withdraw || resume_deposit)
            && prev.last_known_ts > 0
            && now.saturating_sub(prev.last_known_ts) > STALE_SEC;
        // 既知フィールドだけ前回状態を更新する（unknown で上書きしない）
        if status.withdraw.is_some() {
            prev.withdraw = status.withdraw;
        }
        if status.deposit.is_some() {
            prev.deposit = status.deposit;
        }
        if status.withdraw.is_some() || status.deposit.is_some() {
            prev.last_known_ts = now;
        }

        if stale {
            self.total_stale += 1;
            return Observation {
                status_event: "resume_stale".to_string(),
                window: self.active_window(exchange, symbol, now, window_sec),
            };
        }
        if !resume_withdraw && !resume_deposit {
            // 自銘柄の再開でなくても、チェーン波及で開いた窓があれば返す
            let w = self.active_window(exchange, symbol, now, window_sec);
            let ev = if w.is_some()
                && self
                    .windows
                    .get(&key)
                    .map(|x| x.start_ts == now)
                    .unwrap_or(false)
            {
                "chain_resume".to_string()
            } else {
                String::new()
            };
            return Observation {
                status_event: ev,
                window: w,
            };
        }

        let kind = match (resume_withdraw, resume_deposit) {
            (true, true) => "both_resume",
            (true, false) => "withdraw_resume",
            _ => "deposit_resume",
        };
        let event_id = match self.cluster_event_id(exchange, now) {
            Some(id) => id,
            None => {
                self.next_event_id += 1;
                self.total_resume_events += 1;
                self.next_event_id
            }
        };
        let window = Window {
            event_id,
            start_ts: now,
        };
        self.windows.insert(key, window.clone());
        // SOL / USDC の再開はチェーン全体の解除として全銘柄に波及させる
        if symbol == "SOL" || symbol == "USDC" {
            for s in exchange_symbols(exchange) {
                let k = (exchange.to_string(), s.to_string());
                // 既に窓が開いている銘柄は上書きしない（開始時刻を保つ）
                if self.active_window(exchange, s, now, window_sec).is_none() {
                    self.windows.insert(k, window.clone());
                }
            }
        }
        Observation {
            status_event: kind.to_string(),
            window: Some(window),
        }
    }
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    // 403/429 を含め再試行しない。失敗は error 列に残して次ラウンドで見る。
    let resp = client
        .get(url)
        .header("User-Agent", "bot-fleet-exp019/0.1 (dry-run monitor)")
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let code = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("body read failed: {e}"))?;
    if !code.is_success() {
        let head: String = text.chars().take(120).collect();
        return Err(format!("http {} {}", code.as_u16(), sanitize(&head)));
    }
    serde_json::from_str(&text).map_err(|e| format!("json parse failed: {e}"))
}

struct Config {
    rounds: u64,
    interval_sec: u64,
    trade_usd: f64,
    threshold_pct: f64,
    candidate_pct: f64,
    window_sec: u64,
    cex_taker_pct: f64,
    gas_usd: f64,
    assumed_withdraw_fee_usd: f64,
    call_interval_ms: u64,
}

impl Config {
    fn from_env() -> Self {
        Config {
            rounds: env_u64("ROUNDS", 20160),
            interval_sec: env_u64("INTERVAL_SEC", 60),
            trade_usd: env_f64("TRADE_USD", DEFAULT_TRADE_USD),
            threshold_pct: env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT),
            candidate_pct: env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT),
            window_sec: env_u64("EVENT_WINDOW_MIN", DEFAULT_EVENT_WINDOW_MIN) * 60,
            cex_taker_pct: env_f64("CEX_TAKER_PCT", DEFAULT_CEX_TAKER_PCT),
            gas_usd: env_f64("GAS_USD", DEFAULT_GAS_USD),
            assumed_withdraw_fee_usd: env_f64(
                "ASSUMED_WITHDRAW_FEE_USD",
                DEFAULT_ASSUMED_WITHDRAW_FEE_USD,
            ),
            call_interval_ms: env_u64("CALL_INTERVAL_MS", DEFAULT_CALL_INTERVAL_MS),
        }
    }
}

/// Jupiter price で数量を決め、両方向 quote から実効価格を作る。
async fn fetch_dex_quotes(
    client: &reqwest::Client,
    cfg: &Config,
) -> (HashMap<String, DexQuote>, HashMap<String, String>) {
    let mut quotes = HashMap::new();
    let mut errors = HashMap::new();
    let ids = TOKENS.iter().map(|t| t.mint).collect::<Vec<_>>().join(",");
    let prices = match get_json(client, &format!("{JUPITER_PRICE}?ids={ids}")).await {
        Ok(v) => v,
        Err(e) => {
            for t in TOKENS {
                errors.insert(t.symbol.to_string(), format!("jupiter price: {e}"));
            }
            return (quotes, errors);
        }
    };
    for t in TOKENS {
        tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
        let price = parse_f64(&prices[t.mint]["usdPrice"]);
        let price = match price {
            Some(p) if p > 0.0 => p,
            _ => {
                errors.insert(t.symbol.to_string(), "jupiter price missing".into());
                continue;
            }
        };
        // 売り: $65 相当の token -> USDC
        let token_amount = cfg.trade_usd / price;
        let raw_in = (token_amount * 10f64.powi(t.decimals as i32)) as u128;
        let sell_url = format!(
            "{JUPITER_QUOTE}?inputMint={}&outputMint={USDC_MINT}&amount={raw_in}&slippageBps=50",
            t.mint
        );
        let sell = get_json(client, &sell_url)
            .await
            .and_then(|v| parse_jupiter_quote(&v));
        tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
        // 買い: USDC $65 -> token
        let usdc_raw = (cfg.trade_usd * 1_000_000.0) as u128;
        let buy_url = format!(
            "{JUPITER_QUOTE}?inputMint={USDC_MINT}&outputMint={}&amount={usdc_raw}&slippageBps=50",
            t.mint
        );
        let buy = get_json(client, &buy_url)
            .await
            .and_then(|v| parse_jupiter_quote(&v));
        match (sell, buy) {
            (Ok((out_usdc_raw, route, impact)), Ok((out_token_raw, _, _))) => {
                let sell_price = (out_usdc_raw / 1_000_000.0) / token_amount;
                let token_out = out_token_raw / 10f64.powi(t.decimals as i32);
                if sell_price > 0.0 && token_out > 0.0 {
                    quotes.insert(
                        t.symbol.to_string(),
                        DexQuote {
                            sell_price_usd: sell_price,
                            buy_price_usd: cfg.trade_usd / token_out,
                            route,
                            price_impact_pct: impact,
                        },
                    );
                } else {
                    errors.insert(t.symbol.to_string(), "jupiter quote zero".into());
                }
            }
            (Err(e), _) => {
                errors.insert(t.symbol.to_string(), format!("jupiter sell quote: {e}"));
            }
            (_, Err(e)) => {
                errors.insert(t.symbol.to_string(), format!("jupiter buy quote: {e}"));
            }
        }
    }
    (quotes, errors)
}

#[tokio::main]
async fn main() {
    let cfg = Config::from_env();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("reqwest client");
    fs::create_dir_all("data").expect("create data dir");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("open csv");
    writeln!(file, "{CSV_HEADER}").expect("write header");
    println!(
        "exp-019 Solana resume-lag monitor: rounds={} interval={}s trade=${} \
         threshold=+{}% window={}min targets={} -> {path}",
        cfg.rounds,
        cfg.interval_sec,
        cfg.trade_usd,
        cfg.threshold_pct,
        cfg.window_sec / 60,
        targets().len()
    );

    let mut tracker = EventTracker::default();
    let mut qualified_events: HashSet<u64> = HashSet::new();

    for round in 1..=cfg.rounds {
        let ts = now_unix();
        // Solana 全体ステータス（取得失敗は unknown として可視化）
        let solana_status = match get_json(&client, SOLANA_STATUS).await {
            Ok(v) => v["status"]["indicator"]
                .as_str()
                .unwrap_or("unknown")
                .to_string(),
            Err(e) => format!("unknown({})", sanitize(&e)),
        };
        let (dex_quotes, dex_errors) = fetch_dex_quotes(&client, &cfg).await;

        // 1) 全対象のステータス取得 → イベント検出（チェーン波及を
        //    行生成前に反映するため、価格取得より先に全件そろえる）
        let mut rows_status: Vec<(&str, &str, Status, Vec<String>)> = Vec::new();
        for (exchange, symbol) in targets() {
            tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
            let mut errs = Vec::new();
            let status = match get_json(&client, &status_url(exchange, symbol)).await {
                Ok(v) => match parse_status(exchange, &v) {
                    Ok(s) => s,
                    Err(e) => {
                        errs.push(format!("status: {e}"));
                        Status::default()
                    }
                },
                Err(e) => {
                    errs.push(format!("status: {e}"));
                    Status::default()
                }
            };
            rows_status.push((exchange, symbol, status, errs));
        }
        let mut observations: HashMap<(String, String), Observation> = HashMap::new();
        for (exchange, symbol, status, _) in &rows_status {
            let obs = tracker.observe(exchange, symbol, status, ts, cfg.window_sec);
            observations.insert((exchange.to_string(), symbol.to_string()), obs);
        }

        // 2) 価格取得と行生成
        let mut error_rows = 0u64;
        let mut suspended = 0u64;
        let mut best_window_net: Option<(String, f64)> = None;
        let mut new_qualified: Vec<String> = Vec::new();
        for (exchange, symbol, status, mut errs) in rows_status {
            if status.withdraw == Some(false) || status.deposit == Some(false) {
                suspended += 1;
            }
            let obs = observations
                .get(&(exchange.to_string(), symbol.to_string()))
                .expect("observation");
            // チェーン波及で後から開いた窓も拾う
            let window = tracker
                .active_window(exchange, symbol, ts, cfg.window_sec)
                .or_else(|| obs.window.clone());
            let in_window = window.is_some();
            let mut status_event = obs.status_event.clone();
            if status_event.is_empty() && window.as_ref().map(|w| w.start_ts == ts).unwrap_or(false)
            {
                status_event = "chain_resume".to_string();
            }

            let mut bid_ask: Option<(f64, f64)> = None;
            if symbol != "USDC" {
                tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
                match get_json(&client, &ticker_url(exchange, symbol)).await {
                    Ok(v) => match parse_ticker(exchange, &v) {
                        Ok(ba) => bid_ask = Some(ba),
                        Err(e) => errs.push(format!("ticker: {e}")),
                    },
                    Err(e) => errs.push(format!("ticker: {e}")),
                }
                if let Some(e) = dex_errors.get(symbol) {
                    errs.push(e.clone());
                }
            }

            let dex = dex_quotes.get(symbol);
            let spread = match (bid_ask, dex, token_of(symbol)) {
                (Some((bid, ask)), Some(d), Some(_)) => Some(compute_spread(
                    bid,
                    ask,
                    d,
                    cfg.trade_usd,
                    cfg.cex_taker_pct,
                    cfg.gas_usd,
                    status.withdraw_fee_token,
                    cfg.assumed_withdraw_fee_usd,
                )),
                _ => None,
            };

            let (mut above_candidate, mut qualified, mut is_first) = (0, 0, 0);
            if let (Some(sp), Some(w)) = (&spread, &window) {
                let feasible = direction_feasible(sp.direction, &status);
                if in_window && feasible && sp.net_pct >= cfg.candidate_pct {
                    above_candidate = 1;
                }
                if is_qualified(in_window, feasible, sp.net_pct, cfg.threshold_pct) {
                    qualified = 1;
                    if qualified_events.insert(w.event_id) {
                        is_first = 1;
                        new_qualified.push(format!(
                            "{exchange}/{symbol} event#{} net {:+.3}%",
                            w.event_id, sp.net_pct
                        ));
                    }
                }
                if in_window
                    && best_window_net
                        .as_ref()
                        .map(|(_, n)| sp.net_pct > *n)
                        .unwrap_or(true)
                {
                    best_window_net = Some((format!("{exchange}/{symbol}"), sp.net_pct));
                }
            }

            if !errs.is_empty() {
                error_rows += 1;
            }
            let error = sanitize(&errs.join("; "));
            let row = format!(
                "{ts},{exchange},{symbol},{SOURCE_TYPE},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                fmt_bool(status.withdraw),
                fmt_bool(status.deposit),
                status_event,
                window.as_ref().map(|w| w.event_id.to_string()).unwrap_or_default(),
                window
                    .as_ref()
                    .map(|w| format!("{:.1}", ts.saturating_sub(w.start_ts) as f64 / 60.0))
                    .unwrap_or_default(),
                if in_window { 1 } else { 0 },
                fmt_opt(bid_ask.map(|x| x.0), 10),
                fmt_opt(bid_ask.map(|x| x.1), 10),
                if symbol == "USDC" {
                    ""
                } else if exchange == "coinbase" {
                    "USD"
                } else {
                    "USDT"
                },
                fmt_opt(dex.map(|d| d.sell_price_usd), 10),
                fmt_opt(dex.map(|d| d.buy_price_usd), 10),
                dex.map(|d| sanitize(&d.route)).unwrap_or_default(),
                fmt_opt(dex.and_then(|d| d.price_impact_pct), 6),
                fmt_opt(spread.as_ref().map(|s| s.raw_buy_cex_pct), 4),
                fmt_opt(spread.as_ref().map(|s| s.raw_buy_dex_pct), 4),
                fmt_opt(spread.as_ref().map(|s| s.raw_spread_pct), 4),
                spread.as_ref().map(|s| s.direction).unwrap_or(""),
                fmt_opt(spread.as_ref().map(|s| s.cost_pct), 4),
                fmt_opt(spread.as_ref().map(|s| s.withdraw_fee_usd), 4),
                spread
                    .as_ref()
                    .map(|s| if s.withdraw_fee_known { "1" } else { "0" })
                    .unwrap_or(""),
                fmt_opt(spread.as_ref().map(|s| s.net_pct), 4),
                above_candidate,
                qualified,
                is_first,
                sanitize(&solana_status),
                sanitize(&status.note),
                error,
            );
            writeln!(file, "{row}").expect("write row");
        }
        let _ = file.flush();

        let best = best_window_net
            .map(|(n, v)| format!("窓内best {n} net {v:+.3}%"))
            .unwrap_or_else(|| "窓なし".to_string());
        println!(
            "[{round}/{}] ts={ts} solana={} 停止中:{}組 ⚠️error行:{} 再開イベント累積:{}件 \
             (stale:{}) qualifiedイベント:{}/3件 | {best}",
            cfg.rounds,
            solana_status,
            suspended,
            error_rows,
            tracker.total_resume_events,
            tracker.total_stale,
            qualified_events.len(),
        );
        for q in &new_qualified {
            println!("  QUALIFIED EVENT: {q}（合格の形は3件）");
        }
        if round < cfg.rounds {
            tokio::time::sleep(Duration::from_secs(cfg.interval_sec)).await;
        }
    }
    println!(
        "done resume_events={} stale={} qualified_events={} -> {path}",
        tracker.total_resume_events,
        tracker.total_stale,
        qualified_events.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn st(withdraw: Option<bool>, deposit: Option<bool>) -> Status {
        Status {
            withdraw,
            deposit,
            withdraw_fee_token: None,
            note: String::new(),
        }
    }

    #[test]
    fn parse_statuses_from_measured_fixtures() {
        // Bitget USDC: 複数チェーンから SOL を選ぶ（2026-12-20 実測形）
        let v = json!({"code":"00000","data":[{"coin":"USDC","chains":[
            {"chain":"ERC20","withdrawable":"true","rechargeable":"true","withdrawFee":"0.999381","congestion":"normal"},
            {"chain":"SOL","withdrawable":"false","rechargeable":"true","withdrawFee":"0.5","congestion":"congested"}
        ]}]});
        let s = parse_bitget_status(&v).unwrap();
        assert_eq!(s.withdraw, Some(false));
        assert_eq!(s.deposit, Some(true));
        assert_eq!(s.withdraw_fee_token, Some(0.5));
        assert_eq!(s.note, "congestion=congested");

        // Gate: disabled の反転。withdraw_delayed は note のみ
        let v = json!({"currency":"SOL","chains":[
            {"name":"SOL","withdraw_disabled":true,"withdraw_delayed":true,"deposit_disabled":false}
        ]});
        let s = parse_gate_status(&v).unwrap();
        assert_eq!(s.withdraw, Some(false));
        assert_eq!(s.deposit, Some(true));
        assert_eq!(s.note, "withdraw_delayed=1");

        // KuCoin: 制限コードはエラー（停止と誤読しない）
        let v = json!({"code":"400302","msg":"Sorry! Your IP is from restricted area"});
        assert!(parse_kucoin_status(&v).is_err());
        let v = json!({"code":"200000","data":{"isWithdrawEnabled":true,"isDepositEnabled":false}});
        let s = parse_kucoin_status(&v).unwrap();
        assert_eq!((s.withdraw, s.deposit), (Some(true), Some(false)));

        // Coinbase: solana ネットワークの status で判定
        let v = json!({"id":"SOL","status":"online","supported_networks":[
            {"id":"base","status":"online"},
            {"id":"solana","status":"offline"}
        ]});
        let s = parse_coinbase_status(&v).unwrap();
        assert_eq!((s.withdraw, s.deposit), (Some(false), Some(false)));
        assert_eq!(s.note, "network_status=offline");
    }

    #[test]
    fn resume_event_opens_window_and_counts_once_per_cluster() {
        let mut tr = EventTracker::default();
        let t0 = 1_797_000_000;
        // 初回観測（停止中）はイベントにしない
        let o = tr.observe("bitget", "JUP", &st(Some(false), Some(true)), t0, 3600);
        assert_eq!(o.status_event, "");
        assert!(o.window.is_none());
        // 出金再開で窓が開く
        let o = tr.observe("bitget", "JUP", &st(Some(true), Some(true)), t0 + 60, 3600);
        assert_eq!(o.status_event, "withdraw_resume");
        assert_eq!(o.window.as_ref().unwrap().event_id, 1);
        assert_eq!(tr.total_resume_events, 1);
        // 5分後に同一取引所の別銘柄が再開しても同一イベント（1件）
        tr.observe("bitget", "BONK", &st(Some(false), Some(false)), t0, 3600);
        let o = tr.observe(
            "bitget",
            "BONK",
            &st(Some(true), Some(true)),
            t0 + 360,
            3600,
        );
        assert_eq!(o.status_event, "both_resume");
        assert_eq!(o.window.unwrap().event_id, 1);
        assert_eq!(tr.total_resume_events, 1);
        // 窓は60分で閉じる
        assert!(tr
            .active_window("bitget", "JUP", t0 + 60 + 3600, 3600)
            .is_some());
        assert!(tr
            .active_window("bitget", "JUP", t0 + 60 + 3601, 3600)
            .is_none());
    }

    #[test]
    fn unknown_status_does_not_fake_resume_and_stale_opens_no_window() {
        let mut tr = EventTracker::default();
        let t0 = 1_797_000_000;
        tr.observe("gate", "SOL", &st(Some(false), Some(false)), t0, 3600);
        // 取得失敗（unknown）を挟んでも false→true 遷移は検出できる
        let o = tr.observe("gate", "SOL", &st(None, None), t0 + 60, 3600);
        assert_eq!(o.status_event, "");
        let o = tr.observe("gate", "SOL", &st(Some(true), Some(true)), t0 + 120, 3600);
        assert_eq!(o.status_event, "both_resume");

        // 直前既知から10分超空いた再開は stale（窓なし・件数に入れない）
        let mut tr = EventTracker::default();
        tr.observe("gate", "WIF", &st(Some(false), Some(true)), t0, 3600);
        let o = tr.observe("gate", "WIF", &st(Some(true), Some(true)), t0 + 3600, 3600);
        assert_eq!(o.status_event, "resume_stale");
        assert!(o.window.is_none());
        assert_eq!(tr.total_resume_events, 0);
        assert_eq!(tr.total_stale, 1);
    }

    #[test]
    fn sol_resume_propagates_window_to_exchange_symbols() {
        let mut tr = EventTracker::default();
        let t0 = 1_797_000_000;
        tr.observe("coinbase", "SOL", &st(Some(false), Some(false)), t0, 3600);
        let o = tr.observe(
            "coinbase",
            "SOL",
            &st(Some(true), Some(true)),
            t0 + 60,
            3600,
        );
        let id = o.window.unwrap().event_id;
        // 同一取引所の他銘柄にも同じ event_id で窓が開いている
        let w = tr.active_window("coinbase", "BONK", t0 + 60, 3600).unwrap();
        assert_eq!(w.event_id, id);
        // 他取引所には波及しない
        assert!(tr.active_window("bitget", "BONK", t0 + 60, 3600).is_none());
    }

    #[test]
    fn spread_net_identity_and_withdraw_fee_weight() {
        // CEX ask 100 / DEX sell 101: raw +1.00%。出金手数料実値 0.5token
        // （$50.5 相当）なら cost が支配的で net は大きくマイナスになる
        let dex = DexQuote {
            sell_price_usd: 101.0,
            buy_price_usd: 100.5,
            route: "Whirlpool".into(),
            price_impact_pct: Some(0.01),
        };
        let sp = compute_spread(99.9, 100.0, &dex, 65.0, 0.10, 0.01, Some(0.5), 0.50);
        assert!((sp.raw_buy_cex_pct - 1.0).abs() < 1e-9);
        assert!(sp.withdraw_fee_known);
        // net = raw - cost の恒等式（再集計可能性）
        assert!((sp.net_pct - (sp.raw_spread_pct - sp.cost_pct)).abs() < 1e-9);

        // 手数料前提 $0.50・raw +1.00% なら net = 1.00 - 0.10 - 0.51/65*100
        let sp = compute_spread(99.0, 100.0, &dex, 65.0, 0.10, 0.01, None, 0.50);
        assert_eq!(sp.direction, "buy_cex_sell_dex");
        assert!(!sp.withdraw_fee_known);
        assert!((sp.net_pct - (1.0 - 0.10 - 0.51 / 65.0 * 100.0)).abs() < 1e-9);

        // CEX premium 側: bid 102 / DEX buy 100.5 → buy_dex 方向が勝つ
        let sp = compute_spread(102.0, 102.1, &dex, 65.0, 0.10, 0.01, None, 0.50);
        assert_eq!(sp.direction, "buy_dex_sell_cex");
        assert!(sp.net_pct > 0.40);
    }

    #[test]
    fn qualified_requires_window_feasible_direction_and_threshold() {
        assert!(is_qualified(true, true, 0.40, 0.40));
        assert!(!is_qualified(false, true, 1.00, 0.40)); // 平常時は数えない
        assert!(!is_qualified(true, false, 1.00, 0.40)); // 送金不可方向は数えない
        assert!(!is_qualified(true, true, 0.3999, 0.40));
        // 実行可能性: 出金停止中は buy_cex 不可、入金可なら buy_dex 可
        let s = st(Some(false), Some(true));
        assert!(!direction_feasible("buy_cex_sell_dex", &s));
        assert!(direction_feasible("buy_dex_sell_cex", &s));
        // 不明は不可（⚠️を合格にしない）
        assert!(!direction_feasible("buy_dex_sell_cex", &st(None, None)));
    }

    #[test]
    fn jupiter_quote_parse_and_csv_columns() {
        let v = json!({"outAmount":"65301955","priceImpactPct":"0.0000971",
            "routePlan":[{"swapInfo":{"label":"Deriverse"}}]});
        let (out, route, impact) = parse_jupiter_quote(&v).unwrap();
        assert_eq!(out, 65_301_955.0);
        assert_eq!(route, "Deriverse");
        assert!((impact.unwrap() - 0.00971).abs() < 1e-9);

        assert_eq!(CSV_HEADER.split(',').count(), 31);
        assert!(CSV_HEADER.contains("raw_spread_pct"));
        assert!(CSV_HEADER.contains("source_type"));
        assert!(CSV_HEADER.contains("is_qualified_event_first"));
        assert_eq!(targets().len(), 27);
    }
}
