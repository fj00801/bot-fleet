// 実験033: Canonicalブリッジ出金キュー混雑時のラップド資産ペグ乖離（型④）
//
// 公式（canonical）ブリッジの L2->L1 出金が混雑・遅延する局面では、
// bridged 資産（USDC.e / USDbC）の償還出口が細り、同チェーン内で
// native 比割安になるのではないか、という仮説を測る。
//
// exp-026（LST 償還キュー割引）・exp-031（ブリッジ資産ずれ、常時測定）
// との差別化は「キュー混雑トリガーの必須化」:
//   - 公式ブリッジのキュー長そのものは無料・鍵なし API で直接取れる
//     経路を確認できていない（未確認。DESIGN 参照）。そのため代理指標
//     （Relay: bridged -> L1 USDC quote の割引率と fill 時間見込み、
//       Across: native USDC L2->L1 quote の割引率と fill 時間見込み）
//     を事前に固定した閾値で判定し、queue_congested=1 の行だけを
//     candidate / qualified（合格集計）に入れる。
//   - 通常時（queue_congested=0）・判定不能（空欄）の行は、net が
//     閾値を超えても合格集計に入れない。net_above_threshold 列に
//     ゲート前の事実だけ残し、後から再集計できるようにする。
//   - 代理指標が両方とも取れない行は queue_congested を空欄にし
//     queue_status=unknown と ⚠️ warn を残す（0 で偽装しない）。
//
// 判定値 roundtrip_net_pct は同チェーン出口込み・両方向スワップ
// （入口＋出口）・ガス控除後。raw_spread_pct は入口の額面比乖離を
// 全行併記する。|raw_spread_pct| > 5% は EXIT_CHECK_REQUIRED として
// qualified に数えない（出口確認必須）。
// 合格の形: queue_congested=1 かつ buy_bridged 方向で
// roundtrip_net_pct >= +0.25% のエピソードが14日で5件以上。
// source_type は pool_quote 想定（Paraswap 経由 quote。DESIGN の留保参照）。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 4032回 x 300秒 = 14日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const RELAY_QUOTE: &str = "https://api.relay.link/quote";
const ACROSS_BASE: &str = "https://app.across.to/api/suggested-fees";
// 見積もりのみで署名・残高は不要（exp-010/014/031 で実測確認済み）
const DUMMY_USER: &str = "0x000000000000000000000000000000000000dEaD";
// Ethereum L1 USDC（exp-014 で使用。canonical 出金の着地点）
const L1_USDC: &str = "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DECIMALS: u32 = 6; // 全対象 6桁（exp-031 で確認済み対象のみ）
const DEFAULT_THRESHOLD_PCT: f64 = 0.25; // 合格水準（出口込み往復 net）
const DEFAULT_CANDIDATE_PCT: f64 = 0.10; // 候補帯（混雑時のみ）
const EPISODE_GAP_SEC: u64 = 3600; // qualified の空白がこれを超えたら別エピソード
const RAW_SPREAD_EXIT_CHECK_PCT: f64 = 5.0; // |raw_spread| > これで出口確認必須

// キュー混雑の代理指標の閾値（判定前に固定。変更は判定を無効にする）。
// 根拠は既存実測の平常水準との対比であり、公式キュー長との対応は未確認:
//   Relay bridged 出口の平常割引は exp-031 で約 0.05〜0.20%
//   Across L2->L1 の平常割引は exp-014 で約 0.027%、fill は 1〜7秒
const DEFAULT_QUEUE_RELAY_DISCOUNT_PCT: f64 = 0.35;
const DEFAULT_QUEUE_ACROSS_DISCOUNT_PCT: f64 = 0.20;
const DEFAULT_QUEUE_FILL_SEC: f64 = 300.0;

const CSV_HEADER: &str = "timestamp,target,network,chain_id,direction,source_type,\
amount_in_usd,entry_out_usd,raw_spread_pct,exit_out_usd,roundtrip_net_pct,gas_usd,\
queue_proxy_relay_discount_pct,queue_proxy_relay_fill_sec,\
queue_proxy_across_discount_pct,queue_proxy_across_fill_sec,\
queue_congested,queue_status,candidate,qualified,net_above_threshold,\
is_episode,episode_id,exit_check_required,error,warn";

struct Target {
    id: &'static str,
    network: &'static str,
    chain_id: u64,
    native: &'static str,  // 正規版 USDC
    bridged: &'static str, // canonical ブリッジ経由の bridged 版
}

// exp-031 で Paraswap 両方向 quote が取れた対象のうち、公式ブリッジ
// 出金（約7日のチャレンジ期間）に償還が紐づく Optimistic rollup の
// 3チェーンだけに絞る（Polygon は PoS ブリッジで出金構造が違うため
// 本機の対象外。アドレスは exp-031 の実測確認済みのものを流用）。
const TARGETS: &[Target] = &[
    Target {
        id: "arb-usdc-usdce",
        network: "arbitrum",
        chain_id: 42161,
        native: "0xaf88d065e77c8cc2239327c5edb3a432268e5831",
        bridged: "0xff970a61a04b1ca14834a43f5de4533ebddb5cc8",
    },
    Target {
        id: "op-usdc-usdce",
        network: "optimism",
        chain_id: 10,
        native: "0x0b2c639c533813f4aa9d7837caf62653d097ff85",
        bridged: "0x7f5c764cbc14f9669b88837ca1490cca17c31607",
    },
    Target {
        id: "base-usdc-usdbc",
        network: "base",
        chain_id: 8453,
        native: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
        bridged: "0xd9aaec86b65d86f6a7b5b1b0c42ffa531710b6ca",
    },
];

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
fn clean(s: &str) -> String {
    s.replace(',', ";").replace('\n', " ")
}
fn fmt(v: Option<f64>, prec: usize) -> String {
    match v {
        Some(x) => format!("{x:.prec$}"),
        None => String::new(),
    }
}

/// 出口込み往復 net%: 最終受取額（USD換算）の開始額比から両スワップの
/// ガス%を引く。判定はこれで行う（入口の片道乖離では数えない）。
fn net_pct(final_usd: f64, gas_usd: f64) -> f64 {
    (final_usd / TRADE_USD - 1.0) * 100.0 - gas_usd / TRADE_USD * 100.0
}

/// ステーブル同士で入口受取が額面の 0.5〜2.0 倍を外れたら異常値
/// （桁数違い・別トークン・stale）として合格に数えない。
fn sanity_ok(entry_out_usd: f64) -> bool {
    (TRADE_USD * 0.5..=TRADE_USD * 2.0).contains(&entry_out_usd)
}

/// |raw_spread| > 5% は出口未確認の異常値（EXIT_CHECK_REQUIRED）。
/// 出口確認が済むまで qualified / 昇格候補に数えない。
fn exit_check_required(raw_spread_pct: f64) -> bool {
    raw_spread_pct.abs() > RAW_SPREAD_EXIT_CHECK_PCT
}

#[derive(Clone, Copy, Default)]
struct QueueProxy {
    relay_discount_pct: Option<f64>,
    relay_fill_sec: Option<f64>,
    across_discount_pct: Option<f64>,
    across_fill_sec: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum QueueStatus {
    Congested,       // 代理指標のいずれかが閾値を超えた（混雑トリガー成立）
    Normal,          // 両代理指標とも取得でき、どちらも閾値以下
    PartialUnknown,  // 片方だけ取得でき閾値以下（もう片方は不明）
    Unknown,         // 両方とも取得できない（判定不能）
}

impl QueueStatus {
    fn as_str(&self) -> &'static str {
        match self {
            QueueStatus::Congested => "congested",
            QueueStatus::Normal => "normal",
            QueueStatus::PartialUnknown => "partial_unknown",
            QueueStatus::Unknown => "unknown",
        }
    }
    /// CSV の queue_congested 列。1=混雑確定 / 0=混雑未確定（通常 or
    /// 片方不明）/ 空欄=判定不能。空欄を 0 と読んではいけない。
    fn congested_cell(&self) -> &'static str {
        match self {
            QueueStatus::Congested => "1",
            QueueStatus::Normal | QueueStatus::PartialUnknown => "0",
            QueueStatus::Unknown => "",
        }
    }
}

/// キュー混雑トリガー判定（事前固定の閾値）。
/// 代理指標のいずれか1つでも閾値を超えれば混雑。割引率は正 =
/// L2->L1 出口で額面より目減りする割合。
fn queue_status(
    p: &QueueProxy,
    relay_discount_thr: f64,
    across_discount_thr: f64,
    fill_thr_sec: f64,
) -> QueueStatus {
    let relay_measured = p.relay_discount_pct.is_some() || p.relay_fill_sec.is_some();
    let across_measured = p.across_discount_pct.is_some() || p.across_fill_sec.is_some();
    let breached = p
        .relay_discount_pct
        .map(|d| d >= relay_discount_thr)
        .unwrap_or(false)
        || p.across_discount_pct
            .map(|d| d >= across_discount_thr)
            .unwrap_or(false)
        || p.relay_fill_sec.map(|s| s >= fill_thr_sec).unwrap_or(false)
        || p.across_fill_sec
            .map(|s| s >= fill_thr_sec)
            .unwrap_or(false);
    if breached {
        QueueStatus::Congested
    } else if relay_measured && across_measured {
        QueueStatus::Normal
    } else if relay_measured || across_measured {
        QueueStatus::PartialUnknown
    } else {
        QueueStatus::Unknown
    }
}

struct Judgement {
    candidate: bool,
    qualified: bool,
    net_above_threshold: bool, // ゲート前（通常時含む）の事実
    exit_check: bool,
}

/// 判定ロジック（本実験の核）:
/// - qualified は「混雑トリガー成立」かつ「buy_bridged 方向」かつ
///   「出口込み往復 net >= 閾値」かつ sanity 通過かつ
///   EXIT_CHECK_REQUIRED でない行だけ。
/// - 通常時・判定不能・buy_native（対照方向）の乖離は合格集計に入れない。
fn judge(
    direction: &str,
    net: Option<f64>,
    raw_spread: Option<f64>,
    entry_out: Option<f64>,
    status: QueueStatus,
    threshold_pct: f64,
    candidate_pct: f64,
) -> Judgement {
    let exit_check = raw_spread.map(exit_check_required).unwrap_or(false);
    let net_above_threshold = net.map(|n| n >= threshold_pct).unwrap_or(false);
    let eligible = status == QueueStatus::Congested
        && direction == "buy_bridged"
        && entry_out.map(sanity_ok).unwrap_or(false)
        && !exit_check;
    Judgement {
        candidate: eligible && net.map(|n| n >= candidate_pct).unwrap_or(false),
        qualified: eligible && net_above_threshold,
        net_above_threshold,
        exit_check,
    }
}

/// 中央値（終了条件の判定用。空なら None = 未定義。0 で偽装しない）。
fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut v: Vec<f64> = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = v.len() / 2;
    if v.len() % 2 == 1 {
        Some(v[mid])
    } else {
        Some((v[mid - 1] + v[mid]) / 2.0)
    }
}

/// window_coverage%: 想定行数に対する有効行（error なし・キュー指標
/// 判定可能）の割合。想定 0 なら None。
fn window_coverage_pct(valid_rows: u64, expected_rows: u64) -> Option<f64> {
    if expected_rows == 0 {
        return None;
    }
    Some(valid_rows as f64 / expected_rows as f64 * 100.0)
}

/// 終了条件（DESIGN）: window_coverage < 50%、または日次中央値
/// （混雑行の往復 net）が <= 0 の日（混雑行ゼロで中央値未定義の日を
/// 含む）が7日継続したら終了判定。daily_medians は古い順。
fn should_terminate(coverage_pct: Option<f64>, daily_medians: &[Option<f64>]) -> bool {
    if coverage_pct.map(|c| c < 50.0).unwrap_or(false) {
        return true;
    }
    if daily_medians.len() < 7 {
        return false;
    }
    daily_medians[daily_medians.len() - 7..]
        .iter()
        .all(|m| m.map(|v| v <= 0.0).unwrap_or(true))
}

#[derive(Default)]
struct EpisodeTracker {
    // key -> (episode_id, last_qualified_ts, active)
    state: HashMap<String, (u64, u64, bool)>,
    total: u64,
}

impl EpisodeTracker {
    /// qualified 行を記録し (is_episode_first, episode_id) を返す。
    /// 非 qualified 行、または qualified の空白 > EPISODE_GAP_SEC で区間は切れる。
    fn record(&mut self, key: &str, ts: u64, qualified: bool) -> (bool, u64) {
        if !qualified {
            if let Some(s) = self.state.get_mut(key) {
                s.2 = false;
            }
            return (false, 0);
        }
        let entry = self.state.entry(key.to_string()).or_insert((0, 0, false));
        if entry.2 && ts.saturating_sub(entry.1) <= EPISODE_GAP_SEC {
            entry.1 = ts;
            return (false, entry.0);
        }
        self.total += 1;
        *entry = (self.total, ts, true);
        (true, self.total)
    }
}

async fn send_json(req: reqwest::RequestBuilder) -> Result<Value, String> {
    // 403/429 と未対応（400/404）は再試行せず即記録する（exp-010/031 と同じ）。
    // それ以外は最大3回まで再試行し、間欠失敗を「候補なし」と誤認しない。
    let req = req.try_clone().ok_or("request clone failed")?;
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
        }
        let attempt_req = match req.try_clone() {
            Some(r) => r,
            None => return Err("request clone failed".into()),
        };
        match attempt_req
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

struct Quote {
    out_usd: f64, // 受取数量（6桁ステーブルなので USD 換算と同値）
    out_raw: u64, // 受取数量の最小単位（出口 quote の投入量に使う）
    gas_usd: Option<f64>, // 表示値が無ければ None（0 で偽装しない）
    fill_sec: Option<f64>,
}

fn parse_paraswap(body: &Value) -> Result<Quote, String> {
    let route = &body["priceRoute"];
    let dest_raw = parse_f64(&route["destAmount"]).ok_or_else(|| {
        body["error"]
            .as_str()
            .unwrap_or("destAmount missing")
            .to_string()
    })?;
    Ok(Quote {
        out_usd: dest_raw / 10f64.powi(DECIMALS as i32),
        out_raw: dest_raw as u64,
        gas_usd: parse_f64(&route["gasCostUSD"]),
        fill_sec: None,
    })
}

async fn fetch_paraswap(
    client: &reqwest::Client,
    chain_id: u64,
    src: &str,
    dst: &str,
    amount_raw: u64,
) -> Result<Quote, String> {
    // maxImpact=100: 乖離そのものが測定対象のため、大きい乖離でも quote を返す
    // （exp-021 実測。既定では ESTIMATED_LOSS_GREATER_THAN_MAX_IMPACT で返らない）
    let url = format!(
        "{PARASWAP_BASE}?srcToken={src}&destToken={dst}&amount={amount_raw}\
         &srcDecimals={DECIMALS}&destDecimals={DECIMALS}&side=SELL\
         &network={chain_id}&maxImpact=100"
    );
    parse_paraswap(&send_json(client.get(&url)).await?)
}

fn parse_relay(body: &Value) -> Result<Quote, String> {
    let out = parse_f64(&body["details"]["currencyOut"]["amountFormatted"]).ok_or_else(|| {
        body["message"]
            .as_str()
            .unwrap_or("currencyOut missing")
            .to_string()
    })?;
    Ok(Quote {
        out_usd: out,
        out_raw: (out * 10f64.powi(DECIMALS as i32)) as u64,
        gas_usd: parse_f64(&body["fees"]["gas"]["amountUsd"]),
        fill_sec: parse_f64(&body["details"]["timeEstimate"]),
    })
}

/// キュー代理指標1: Relay で bridged 資産 $65 を L1 USDC へ出す quote。
/// 割引率と fill 時間見込みが、canonical 出金出口の混雑・LP 在庫逼迫の
/// 代理になるという仮定（公式キュー長との対応は未確認）。
/// ※ bridged -> L1 の経路対応自体も未確認。失敗は warn に ⚠️ で残す。
async fn fetch_relay_queue_proxy(
    client: &reqwest::Client,
    t: &Target,
    amount_raw: u64,
) -> Result<Quote, String> {
    let payload = serde_json::json!({
        "user": DUMMY_USER,
        "originChainId": t.chain_id,
        "destinationChainId": 1,
        "originCurrency": t.bridged,
        "destinationCurrency": L1_USDC,
        "amount": amount_raw.to_string(),
        "tradeType": "EXACT_INPUT",
    })
    .to_string();
    let body = send_json(
        client
            .post(RELAY_QUOTE)
            .header("Content-Type", "application/json")
            .body(payload),
    )
    .await?;
    parse_relay(&body)
}

fn parse_across(body: &Value) -> Result<Quote, String> {
    let out_raw = parse_f64(&body["outputAmount"]).ok_or_else(|| {
        body["message"]
            .as_str()
            .unwrap_or("outputAmount missing")
            .to_string()
    })?;
    Ok(Quote {
        out_usd: out_raw / 10f64.powi(DECIMALS as i32),
        out_raw: out_raw as u64,
        gas_usd: None, // Across は起点ガスを見積もりに含めない（exp-014）
        fill_sec: parse_f64(&body["estimatedFillTimeSec"]),
    })
}

/// キュー代理指標2: Across で native USDC $65 を L2->L1 へ出す quote
/// （exp-014 で取得確認済みの経路）。LP 出金プレミアムと fill 時間が
/// 出金需要の混雑の代理になるという仮定（対応は未確認）。
async fn fetch_across_queue_proxy(
    client: &reqwest::Client,
    t: &Target,
    amount_raw: u64,
) -> Result<Quote, String> {
    let url = format!(
        "{ACROSS_BASE}?inputToken={}&outputToken={L1_USDC}\
         &originChainId={}&destinationChainId=1&amount={amount_raw}",
        t.native, t.chain_id
    );
    parse_across(&send_json(client.get(&url)).await?)
}

/// 出口割引率%: 正 = 額面より目減り（混雑・出口摩擦が重い側）。
fn discount_pct(out_usd: f64) -> f64 {
    (1.0 - out_usd / TRADE_USD) * 100.0
}

struct Row {
    direction: &'static str,
    entry_out: Option<f64>,
    raw_spread: Option<f64>,
    exit_out: Option<f64>,
    net: Option<f64>,
    gas_usd: Option<f64>,
    error: String,
    warn: String,
}

impl Row {
    fn error(direction: &'static str, error: String) -> Self {
        Row {
            direction,
            entry_out: None,
            raw_spread: None,
            exit_out: None,
            net: None,
            gas_usd: None,
            error,
            warn: String::new(),
        }
    }
}

/// 同チェーン往復（入口スワップ -> 出口スワップ）を測る。
/// buy_bridged: native -> bridged -> native（仮説方向）
/// buy_native : bridged -> native -> bridged（対照方向、合格集計外）
async fn measure_roundtrip(
    client: &reqwest::Client,
    t: &Target,
    direction: &'static str,
    start_raw: u64,
    paraswap_interval_ms: u64,
) -> Row {
    let (src, dst) = if direction == "buy_bridged" {
        (t.native, t.bridged)
    } else {
        (t.bridged, t.native)
    };
    tokio::time::sleep(Duration::from_millis(paraswap_interval_ms)).await;
    let entry = match fetch_paraswap(client, t.chain_id, src, dst, start_raw).await {
        Ok(q) => q,
        Err(e) => return Row::error(direction, format!("⚠️ entry: {e}")),
    };
    let raw_spread = (entry.out_usd / TRADE_USD - 1.0) * 100.0;
    let mut warn = String::new();
    if !sanity_ok(entry.out_usd) {
        warn = "⚠️ sanity_ng: entry_out outside 0.5-2.0x par".to_string();
    }
    if exit_check_required(raw_spread) {
        if !warn.is_empty() {
            warn.push_str("; ");
        }
        warn.push_str("⚠️ EXIT_CHECK_REQUIRED: |raw_spread_pct|>5% exit must be verified");
    }

    tokio::time::sleep(Duration::from_millis(paraswap_interval_ms)).await;
    match fetch_paraswap(client, t.chain_id, dst, src, entry.out_raw).await {
        Ok(exit) => {
            // ガス表示がどちらか欠けたら net は出さない（0 で偽装しない）
            let (gas_usd, net) = match (entry.gas_usd, exit.gas_usd) {
                (Some(g1), Some(g2)) => {
                    let gas = g1 + g2;
                    (Some(gas), Some(net_pct(exit.out_usd, gas)))
                }
                _ => {
                    if !warn.is_empty() {
                        warn.push_str("; ");
                    }
                    warn.push_str("⚠️ gas_unknown: gasCostUSD missing; net not computed");
                    (None, None)
                }
            };
            Row {
                direction,
                entry_out: Some(entry.out_usd),
                raw_spread: Some(raw_spread),
                exit_out: Some(exit.out_usd),
                net,
                gas_usd,
                error: String::new(),
                warn,
            }
        }
        Err(e) => Row {
            direction,
            entry_out: Some(entry.out_usd),
            raw_spread: Some(raw_spread),
            exit_out: None,
            net: None,
            gas_usd: None,
            error: format!("⚠️ exit: {e}"),
            warn,
        },
    }
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 4032); // 14日 x 288回/日（300秒間隔）
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let queue_relay_thr = env_f64("QUEUE_RELAY_DISCOUNT_PCT", DEFAULT_QUEUE_RELAY_DISCOUNT_PCT);
    let queue_across_thr = env_f64(
        "QUEUE_ACROSS_DISCOUNT_PCT",
        DEFAULT_QUEUE_ACROSS_DISCOUNT_PCT,
    );
    let queue_fill_thr = env_f64("QUEUE_FILL_SEC", DEFAULT_QUEUE_FILL_SEC);
    let paraswap_interval_ms = env_u64("PARASWAP_INTERVAL_MS", 700);
    let relay_interval_ms = env_u64("RELAY_INTERVAL_MS", 1500);
    // Relay 429 サーキット: 連続429でその対象の Relay 代理指標を止めるラウンド数
    let relay_cooldown_rounds = env_u64("RELAY_COOLDOWN_ROUNDS", 30);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-033 canonical-bridge-queue-peg-gap: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% candidate={candidate_pct}% trade=${TRADE_USD} \
         queue_thr relay_discount>={queue_relay_thr}% across_discount>={queue_across_thr}% \
         fill>={queue_fill_thr}s -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("canonical-bridge-queue-peg-gap/0.1")
        .build()
        .expect("client");

    let start_raw = (TRADE_USD * 10f64.powi(DECIMALS as i32)) as u64;
    let mut tracker = EpisodeTracker::default();
    // target id -> Relay 代理指標を再開するラウンド（429 対策、exp-031 と同じ）
    let mut relay_cooldown_until: HashMap<&'static str, u64> = HashMap::new();
    let mut relay_429_streak: HashMap<&'static str, u64> = HashMap::new();

    for round in 1..=rounds {
        let ts = now_unix();
        let mut errors = 0usize;
        let mut skipped = 0usize;
        let mut congested_targets = 0usize;
        let mut best_line = String::new();
        let mut best_net = f64::MIN;

        for t in TARGETS {
            // ---- キュー代理指標（対象ごとに1回、両方向の行で共有）
            let mut proxy = QueueProxy::default();
            let mut proxy_warn: Vec<String> = Vec::new();

            let cooling = relay_cooldown_until
                .get(t.id)
                .map(|&u| round < u)
                .unwrap_or(false);
            if cooling {
                proxy_warn.push(format!(
                    "skipped: relay queue proxy circuit open until round {}",
                    relay_cooldown_until[t.id]
                ));
            } else {
                tokio::time::sleep(Duration::from_millis(relay_interval_ms)).await;
                match fetch_relay_queue_proxy(&client, t, start_raw).await {
                    Ok(q) => {
                        relay_429_streak.insert(t.id, 0);
                        proxy.relay_discount_pct = Some(discount_pct(q.out_usd));
                        proxy.relay_fill_sec = q.fill_sec;
                    }
                    Err(e) => {
                        if e.contains("429") {
                            let streak = relay_429_streak.entry(t.id).or_insert(0);
                            *streak += 1;
                            if *streak >= 3 {
                                relay_cooldown_until
                                    .insert(t.id, round + relay_cooldown_rounds);
                                *streak = 0;
                            }
                        }
                        proxy_warn.push(format!("⚠️ queue_proxy_relay: {e}"));
                    }
                }
            }

            tokio::time::sleep(Duration::from_millis(300)).await;
            match fetch_across_queue_proxy(&client, t, start_raw).await {
                Ok(q) => {
                    proxy.across_discount_pct = Some(discount_pct(q.out_usd));
                    proxy.across_fill_sec = q.fill_sec;
                }
                Err(e) => proxy_warn.push(format!("⚠️ queue_proxy_across: {e}")),
            }

            let status = queue_status(&proxy, queue_relay_thr, queue_across_thr, queue_fill_thr);
            if status == QueueStatus::Congested {
                congested_targets += 1;
            }
            if status == QueueStatus::Unknown {
                proxy_warn
                    .push("⚠️ queue_unknown: both proxies failed; not counted".to_string());
            } else if status == QueueStatus::PartialUnknown {
                proxy_warn
                    .push("⚠️ queue_partial_unknown: one proxy failed".to_string());
            }
            let proxy_warn_str = proxy_warn.join("; ");

            for direction in ["buy_bridged", "buy_native"] {
                let mut row =
                    measure_roundtrip(&client, t, direction, start_raw, paraswap_interval_ms)
                        .await;
                if !proxy_warn_str.is_empty() {
                    if !row.warn.is_empty() {
                        row.warn.push_str("; ");
                    }
                    row.warn.push_str(&proxy_warn_str);
                }
                write_row(
                    &mut file,
                    ts,
                    t,
                    &proxy,
                    status,
                    row,
                    threshold,
                    candidate_pct,
                    &mut tracker,
                    &mut errors,
                    &mut skipped,
                    &mut best_net,
                    &mut best_line,
                );
            }
        }

        println!(
            "[{round}/{rounds}] ts={ts} errors={errors} skipped={skipped} \
             congested_targets={congested_targets}/{} episodes={} | {}",
            TARGETS.len(),
            tracker.total,
            if best_line.is_empty() {
                "no quote".into()
            } else {
                best_line
            }
        );
        let _ = file.flush();
        if round < rounds {
            tokio::time::sleep(Duration::from_secs(interval_sec)).await;
        }
    }
    println!("done episodes={} -> {path}", tracker.total);
}

#[allow(clippy::too_many_arguments)]
fn write_row(
    file: &mut std::fs::File,
    ts: u64,
    t: &Target,
    proxy: &QueueProxy,
    status: QueueStatus,
    row: Row,
    threshold: f64,
    candidate_pct: f64,
    tracker: &mut EpisodeTracker,
    errors: &mut usize,
    skipped: &mut usize,
    best_net: &mut f64,
    best_line: &mut String,
) {
    let j = judge(
        row.direction,
        row.net,
        row.raw_spread,
        row.entry_out,
        status,
        threshold,
        candidate_pct,
    );
    let key = format!("{}|{}", t.id, row.direction);
    let (is_episode, episode_id) = tracker.record(&key, ts, j.qualified);
    if !row.error.is_empty() {
        *errors += 1;
    }
    if row.warn.contains("skipped:") {
        *skipped += 1;
    }
    if let Some(n) = row.net {
        if n > *best_net {
            *best_net = n;
            *best_line = format!(
                "top {} {} net {:+.3}% queue={}{}",
                t.id,
                row.direction,
                n,
                status.as_str(),
                if j.qualified { " QUALIFIED" } else { "" }
            );
        }
    }
    let _ = writeln!(
        file,
        "{ts},{},{},{},{},pool_quote,{:.2},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
        t.id,
        t.network,
        t.chain_id,
        row.direction,
        TRADE_USD,
        fmt(row.entry_out, 6),
        fmt(row.raw_spread, 4),
        fmt(row.exit_out, 6),
        fmt(row.net, 4),
        fmt(row.gas_usd, 4),
        fmt(proxy.relay_discount_pct, 4),
        fmt(proxy.relay_fill_sec, 0),
        fmt(proxy.across_discount_pct, 4),
        fmt(proxy.across_fill_sec, 0),
        status.congested_cell(),
        status.as_str(),
        if j.candidate { 1 } else { 0 },
        if j.qualified { 1 } else { 0 },
        if j.net_above_threshold { 1 } else { 0 },
        if is_episode { 1 } else { 0 },
        if episode_id > 0 {
            episode_id.to_string()
        } else {
            String::new()
        },
        if j.exit_check { 1 } else { 0 },
        clean(&row.error),
        clean(&row.warn),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy(
        relay_discount: Option<f64>,
        relay_fill: Option<f64>,
        across_discount: Option<f64>,
        across_fill: Option<f64>,
    ) -> QueueProxy {
        QueueProxy {
            relay_discount_pct: relay_discount,
            relay_fill_sec: relay_fill,
            across_discount_pct: across_discount,
            across_fill_sec: across_fill,
        }
    }

    #[test]
    fn net_pct_is_exit_included_after_both_gases() {
        // 入口で割安でも出口込みで目減りすれば net はマイナス（exp-009 型）
        assert!((net_pct(64.959, 0.0) - (-0.0631)).abs() < 0.001);
        // 最終受取 +0.35% でもガス $0.065（0.10%）を引いて +0.25%
        assert!((net_pct(65.2275, 0.065) - 0.25).abs() < 0.001);
    }

    #[test]
    fn queue_trigger_requires_proxy_breach() {
        let thr = (
            DEFAULT_QUEUE_RELAY_DISCOUNT_PCT,
            DEFAULT_QUEUE_ACROSS_DISCOUNT_PCT,
            DEFAULT_QUEUE_FILL_SEC,
        );
        // 平常水準（exp-031/014 実測域）では混雑にならない
        assert_eq!(
            queue_status(&proxy(Some(0.15), Some(6.0), Some(0.03), Some(7.0)), thr.0, thr.1, thr.2),
            QueueStatus::Normal
        );
        // いずれか1つの閾値超えで混雑トリガー成立
        assert_eq!(
            queue_status(&proxy(Some(0.35), Some(6.0), Some(0.03), Some(7.0)), thr.0, thr.1, thr.2),
            QueueStatus::Congested
        );
        assert_eq!(
            queue_status(&proxy(Some(0.10), Some(6.0), Some(0.03), Some(300.0)), thr.0, thr.1, thr.2),
            QueueStatus::Congested
        );
        // 片方不明・両方不明は混雑にしない（ゼロ偽装しない）
        assert_eq!(
            queue_status(&proxy(None, None, Some(0.03), Some(7.0)), thr.0, thr.1, thr.2),
            QueueStatus::PartialUnknown
        );
        assert_eq!(
            queue_status(&proxy(None, None, None, None), thr.0, thr.1, thr.2),
            QueueStatus::Unknown
        );
        assert_eq!(QueueStatus::Unknown.congested_cell(), "");
        assert_eq!(QueueStatus::Normal.congested_cell(), "0");
        assert_eq!(QueueStatus::Congested.congested_cell(), "1");
    }

    #[test]
    fn qualified_only_when_congested_buy_bridged() {
        // 混雑時 + buy_bridged + net>=+0.25% だけが合格
        let j = judge(
            "buy_bridged",
            Some(0.30),
            Some(0.40),
            Some(65.26),
            QueueStatus::Congested,
            0.25,
            0.10,
        );
        assert!(j.qualified && j.candidate && j.net_above_threshold);
        // 通常時は同じ net でも合格集計に入れない（事実は列に残る）
        let j = judge(
            "buy_bridged",
            Some(0.30),
            Some(0.40),
            Some(65.26),
            QueueStatus::Normal,
            0.25,
            0.10,
        );
        assert!(!j.qualified && !j.candidate && j.net_above_threshold);
        // 判定不能も同様
        let j = judge(
            "buy_bridged",
            Some(0.30),
            Some(0.40),
            Some(65.26),
            QueueStatus::Unknown,
            0.25,
            0.10,
        );
        assert!(!j.qualified && !j.candidate);
        // 対照方向 buy_native は混雑時でも合格集計外
        let j = judge(
            "buy_native",
            Some(0.30),
            Some(0.40),
            Some(65.26),
            QueueStatus::Congested,
            0.25,
            0.10,
        );
        assert!(!j.qualified && !j.candidate && j.net_above_threshold);
        // 候補帯: 混雑時 net +0.10〜+0.25% は candidate のみ
        let j = judge(
            "buy_bridged",
            Some(0.15),
            Some(0.20),
            Some(65.13),
            QueueStatus::Congested,
            0.25,
            0.10,
        );
        assert!(j.candidate && !j.qualified);
    }

    #[test]
    fn raw_spread_over_5pct_is_exit_check_required() {
        assert!(exit_check_required(5.01));
        assert!(exit_check_required(-6.0));
        assert!(!exit_check_required(5.0));
        // 異常値行は混雑時・閾値超えでも qualified に数えない
        let j = judge(
            "buy_bridged",
            Some(1.00),
            Some(6.00),
            Some(68.90),
            QueueStatus::Congested,
            0.25,
            0.10,
        );
        assert!(j.exit_check && !j.qualified && !j.candidate);
    }

    #[test]
    fn sanity_rejects_off_par_entry() {
        assert!(sanity_ok(65.0));
        assert!(!sanity_ok(20.0));
        assert!(!sanity_ok(200.0));
        let j = judge(
            "buy_bridged",
            Some(0.30),
            Some(0.40),
            Some(200.0),
            QueueStatus::Congested,
            0.25,
            0.10,
        );
        assert!(!j.qualified);
    }

    #[test]
    fn episode_counts_starts_not_rows() {
        let mut tr = EpisodeTracker::default();
        assert_eq!(tr.record("a", 0, true), (true, 1));
        assert_eq!(tr.record("a", 300, true), (false, 1)); // 連続は同一
        assert_eq!(tr.record("a", 600, false), (false, 0)); // 途切れた
        assert_eq!(tr.record("a", 900, true), (true, 2));
        assert_eq!(
            tr.record("a", 900 + EPISODE_GAP_SEC + 300, true),
            (true, 3)
        );
        assert_eq!(tr.total, 3);
    }

    #[test]
    fn termination_rules() {
        // window_coverage < 50% で終了判定
        assert_eq!(window_coverage_pct(40, 100), Some(40.0));
        assert!(should_terminate(Some(49.9), &[]));
        assert!(!should_terminate(Some(50.0), &[]));
        assert_eq!(window_coverage_pct(0, 0), None);
        // 中央値 <= 0 が7日継続で終了（未定義日を含む）
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[-0.1, 0.0, 0.3]), Some(0.0));
        assert_eq!(median(&[-0.2, 0.2]), Some(0.0));
        let seven_bad = vec![Some(-0.01); 7];
        assert!(should_terminate(Some(90.0), &seven_bad));
        let mut mixed = vec![Some(-0.01); 6];
        mixed.push(Some(0.10));
        assert!(!should_terminate(Some(90.0), &mixed));
        let with_undefined = vec![None, Some(-0.01), None, Some(0.0), None, None, Some(-0.02)];
        assert!(should_terminate(Some(90.0), &with_undefined));
        // 6日ではまだ終了しない
        assert!(!should_terminate(Some(90.0), &vec![Some(-0.01); 6]));
    }

    #[test]
    fn parse_samples() {
        // Paraswap: exp-031 実測形（$65 -> 65.000296、ガス表示あり）
        let body: Value = serde_json::json!({
            "priceRoute": {"destAmount": "65000296", "gasCostUSD": "0.005346"}
        });
        let q = parse_paraswap(&body).unwrap();
        assert!((q.out_usd - 65.000296).abs() < 1e-9);
        assert_eq!(q.gas_usd, Some(0.005346));
        // ガス表示が無ければ None（0 で偽装しない）
        let body: Value = serde_json::json!({
            "priceRoute": {"destAmount": "65000000"}
        });
        assert_eq!(parse_paraswap(&body).unwrap().gas_usd, None);
        // Relay: exp-014 実測形
        let body: Value = serde_json::json!({
            "details": {
                "currencyOut": {"amountFormatted": "64.965054"},
                "timeEstimate": 6
            },
            "fees": {"gas": {"amountUsd": "0.002624"}}
        });
        let q = parse_relay(&body).unwrap();
        assert!((discount_pct(q.out_usd) - 0.0538).abs() < 0.001);
        assert_eq!(q.fill_sec, Some(6.0));
        // Across: exp-014 実測形
        let body: Value = serde_json::json!({
            "outputAmount": "64983000",
            "estimatedFillTimeSec": 7
        });
        let q = parse_across(&body).unwrap();
        assert!((q.out_usd - 64.983).abs() < 1e-9);
        assert_eq!(q.fill_sec, Some(7.0));
    }

    #[test]
    fn header_shape() {
        assert_eq!(CSV_HEADER.split(',').count(), 26);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
            "source_type",
            "queue_proxy_relay_discount_pct",
            "queue_proxy_across_fill_sec",
            "queue_congested",
            "queue_status",
            "candidate",
            "qualified",
            "is_episode",
            "exit_check_required",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
    }

    #[test]
    fn targets_are_canonical_l2_only() {
        assert_eq!(TARGETS.len(), 3);
        // Polygon（137）は PoS ブリッジで出金構造が違うため対象外
        assert!(TARGETS.iter().all(|t| t.chain_id != 137));
    }
}
