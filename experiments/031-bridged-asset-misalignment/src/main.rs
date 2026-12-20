// 実験031: ブリッジ資産ずれ拡張（型④、exp-009 / exp-022 のターゲット拡張）
//
// 同一チェーン内に並ぶ native USDC と bridged 版（USDC.e / USDbC 等）、
// および Unichain USDT0 vs bridged USDT のペッグずれを、入口 quote だけで
// なく出口込みで測る。exp-009 の教訓（割安の正体が非正規トークンの
// 出口摩擦で、出口込み net が全てマイナスだった）を設計に焼き込む:
//   buy_bridged: native $65 -> bridged（Paraswap 入口）
//                出口は (a) 同チェーンで native へ戻す Paraswap quote と
//                       (b) Relay でハブチェーンの native へ出す quote の良い方
//   buy_native : bridged $65 -> native（Paraswap 入口）
//                出口は同チェーンで bridged へ戻す Paraswap quote
// 判定値 roundtrip_net_pct は出口込み・ガス控除後。raw_spread_pct は
// 入口 quote の額面比乖離（ガス控除前）を併記する（panel 改善ルール）。
// 合格の形: roundtrip_net_pct >= +0.20% のエピソードが7日で5件以上。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 10080回 x 60秒 = 7日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const RELAY_QUOTE: &str = "https://api.relay.link/quote";
// 見積もりのみで署名・残高は不要（exp-010/012/022 で実測確認済み）
const DUMMY_USER: &str = "0x000000000000000000000000000000000000dEaD";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DECIMALS: u32 = 6; // 全対象 6桁（2026-12-20 coins 実測で確認、DESIGN 参照）
const DEFAULT_THRESHOLD_PCT: f64 = 0.20; // 合格水準
const DEFAULT_CANDIDATE_PCT: f64 = 0.10; // 候補帯
const EPISODE_GAP_SEC: u64 = 3600; // qualified の空白がこれを超えたら別エピソード

const CSV_HEADER: &str = "timestamp,target,network,chain_id,direction,source_type,\
entry_out_usd,raw_spread_pct,exit_same_out_usd,net_same_pct,exit_bridge_out_usd,\
net_bridge_pct,exit_via,roundtrip_net_pct,gas_usd,candidate,qualified,is_episode,\
episode_id,error,warn";

struct Target {
    id: &'static str,
    network: &'static str,
    chain_id: u64,
    native: &'static str,  // 正規版（Unichain は USDT0）
    bridged: &'static str, // bridged 版（USDC.e / USDbC / bridged USDT）
    // 出口 (b) Relay の宛先ハブ（native が置いてある成熟チェーン）
    hub_chain_id: u64,
    hub_native: &'static str,
    control: bool, // exp-009 で出口込みマイナス確定済みの対照対象
}

// 2026-12-20 実測で Paraswap 両方向 quote + Relay 出口 quote が取れた対象のみ。
// Avalanche USDC/USDC.e は Paraswap が HTTP 400 のため対象外（DESIGN 参照）。
const TARGETS: &[Target] = &[
    Target {
        id: "arb-usdc-usdce",
        network: "arbitrum",
        chain_id: 42161,
        native: "0xaf88d065e77c8cc2239327c5edb3a432268e5831",
        bridged: "0xff970a61a04b1ca14834a43f5de4533ebddb5cc8",
        hub_chain_id: 8453,
        hub_native: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
        control: false,
    },
    Target {
        id: "op-usdc-usdce",
        network: "optimism",
        chain_id: 10,
        native: "0x0b2c639c533813f4aa9d7837caf62653d097ff85",
        bridged: "0x7f5c764cbc14f9669b88837ca1490cca17c31607",
        hub_chain_id: 8453,
        hub_native: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
        control: false,
    },
    Target {
        id: "polygon-usdc-usdce",
        network: "polygon",
        chain_id: 137,
        native: "0x3c499c542cef5e3811e1192ce70d8cc03d5c3359",
        bridged: "0x2791bca1f2de4661ed88a30c99a7a9449aa84174",
        hub_chain_id: 8453,
        hub_native: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
        control: false,
    },
    Target {
        id: "base-usdc-usdbc",
        network: "base",
        chain_id: 8453,
        native: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
        bridged: "0xd9aaec86b65d86f6a7b5b1b0c42ffa531710b6ca",
        hub_chain_id: 42161,
        hub_native: "0xaf88d065e77c8cc2239327c5edb3a432268e5831",
        control: false,
    },
    Target {
        // 対照: exp-009 で入口 +0.664% / 出口込み最大 -0.064% と確定済み。
        // 同じ出口込み定義で再測し、定義が「取れない乖離」を弾くことの検算に使う
        id: "unichain-usdt0-usdt-control",
        network: "unichain",
        chain_id: 130,
        native: "0x9151434b16b9763660705744891fa906f660ecc5",
        bridged: "0x588ce4f028d8e7b53b687865d6a67b3a54c75518",
        hub_chain_id: 8453,
        hub_native: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
        control: true,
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

/// 出口込み net%: 最終受取額（USD換算）の開始額比からガス%を引く。
/// 判定はこれで行う（入口の片道乖離では数えない。exp-009 教訓）。
fn net_pct(final_usd: f64, gas_usd: f64) -> f64 {
    (final_usd / TRADE_USD - 1.0) * 100.0 - gas_usd / TRADE_USD * 100.0
}

/// ステーブル同士で入口受取が額面の 0.5〜2.0 倍を外れたら異常値
/// （桁数違い・別トークン・stale）として合格に数えない。
fn sanity_ok(entry_out_usd: f64) -> bool {
    (TRADE_USD * 0.5..=TRADE_USD * 2.0).contains(&entry_out_usd)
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
    // 403/429 と未対応（400/404）は再試行せず即記録する（exp-010/022 と同じ）。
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
    gas_usd: f64,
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
        gas_usd: parse_f64(&route["gasCostUSD"]).unwrap_or(0.0),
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
        gas_usd: parse_f64(&body["fees"]["gas"]["amountUsd"]).unwrap_or(0.0),
    })
}

async fn fetch_relay_exit(
    client: &reqwest::Client,
    t: &Target,
    amount_raw: u64,
) -> Result<Quote, String> {
    let payload = serde_json::json!({
        "user": DUMMY_USER,
        "originChainId": t.chain_id,
        "destinationChainId": t.hub_chain_id,
        "originCurrency": t.bridged,
        "destinationCurrency": t.hub_native,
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

struct Row {
    direction: &'static str,
    entry_out: Option<f64>,
    raw_spread: Option<f64>,
    exit_same_out: Option<f64>,
    net_same: Option<f64>,
    exit_bridge_out: Option<f64>,
    net_bridge: Option<f64>,
    exit_via: String,
    net_best: Option<f64>,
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
            exit_same_out: None,
            net_same: None,
            exit_bridge_out: None,
            net_bridge: None,
            exit_via: String::new(),
            net_best: None,
            gas_usd: None,
            error,
            warn: String::new(),
        }
    }
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 10080); // 7日 x 1440回/日
    let interval_sec = env_u64("INTERVAL_SEC", 60);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let paraswap_interval_ms = env_u64("PARASWAP_INTERVAL_MS", 700);
    let relay_interval_ms = env_u64("RELAY_INTERVAL_MS", 1500);
    // Relay 429 サーキット: 連続429でその対象の Relay 出口を止めるラウンド数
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
        "exp-031 bridged-asset-misalignment: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% candidate={candidate_pct}% trade=${TRADE_USD} -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("bridged-asset-misalignment/0.1")
        .build()
        .expect("client");

    let start_raw = (TRADE_USD * 10f64.powi(DECIMALS as i32)) as u64;
    let mut tracker = EpisodeTracker::default();
    // target id -> Relay 出口を再開するラウンド（429 対策、exp-010 と同じ考え方）
    let mut relay_cooldown_until: HashMap<&'static str, u64> = HashMap::new();
    let mut relay_429_streak: HashMap<&'static str, u64> = HashMap::new();

    for round in 1..=rounds {
        let ts = now_unix();
        let mut errors = 0usize;
        let mut skipped = 0usize;
        let mut best_line = String::new();
        let mut best_net = f64::MIN;

        for t in TARGETS {
            // ---- buy_bridged: native -> bridged、出口は同チェーン/Relay の良い方
            let row = measure_buy_bridged(
                &client,
                t,
                start_raw,
                paraswap_interval_ms,
                relay_interval_ms,
                round,
                &mut relay_cooldown_until,
                &mut relay_429_streak,
                relay_cooldown_rounds,
            )
            .await;
            write_row(
                &mut file,
                ts,
                t,
                row,
                threshold,
                candidate_pct,
                &mut tracker,
                &mut errors,
                &mut skipped,
                &mut best_net,
                &mut best_line,
            );

            // ---- buy_native: bridged -> native、出口は同チェーンで戻す
            let row = measure_buy_native(&client, t, start_raw, paraswap_interval_ms).await;
            write_row(
                &mut file,
                ts,
                t,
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

        println!(
            "[{round}/{rounds}] ts={ts} errors={errors} skipped={skipped} \
             episodes={} | {}",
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
async fn measure_buy_bridged(
    client: &reqwest::Client,
    t: &Target,
    start_raw: u64,
    paraswap_interval_ms: u64,
    relay_interval_ms: u64,
    round: u64,
    relay_cooldown_until: &mut HashMap<&'static str, u64>,
    relay_429_streak: &mut HashMap<&'static str, u64>,
    relay_cooldown_rounds: u64,
) -> Row {
    tokio::time::sleep(Duration::from_millis(paraswap_interval_ms)).await;
    let entry = match fetch_paraswap(client, t.chain_id, t.native, t.bridged, start_raw).await {
        Ok(q) => q,
        Err(e) => return Row::error("buy_bridged", format!("entry: {e}")),
    };
    let raw_spread = (entry.out_usd / TRADE_USD - 1.0) * 100.0;
    let mut warn = String::new();
    if !sanity_ok(entry.out_usd) {
        warn = "sanity_ng: entry_out outside 0.5-2.0x par".to_string();
    }

    // 出口 (a) 同チェーンで native へ戻す
    tokio::time::sleep(Duration::from_millis(paraswap_interval_ms)).await;
    let exit_same = fetch_paraswap(client, t.chain_id, t.bridged, t.native, entry.out_raw).await;
    // 出口 (b) Relay でハブの native へ出す（429 冷却中は skipped として分離記録）
    let cooling = relay_cooldown_until
        .get(t.id)
        .map(|&u| round < u)
        .unwrap_or(false);
    let exit_bridge = if cooling {
        Err(format!(
            "skipped: relay circuit open until round {}",
            relay_cooldown_until[t.id]
        ))
    } else {
        tokio::time::sleep(Duration::from_millis(relay_interval_ms)).await;
        match fetch_relay_exit(client, t, entry.out_raw).await {
            Ok(q) => {
                relay_429_streak.insert(t.id, 0);
                Ok(q)
            }
            Err(e) => {
                if e.contains("429") {
                    let streak = relay_429_streak.entry(t.id).or_insert(0);
                    *streak += 1;
                    if *streak >= 3 {
                        relay_cooldown_until.insert(t.id, round + relay_cooldown_rounds);
                        *streak = 0;
                    }
                }
                Err(e)
            }
        }
    };

    let (exit_same_out, net_same, gas_same) = match &exit_same {
        Ok(q) => (
            Some(q.out_usd),
            Some(net_pct(q.out_usd, entry.gas_usd + q.gas_usd)),
            Some(entry.gas_usd + q.gas_usd),
        ),
        Err(_) => (None, None, None),
    };
    let (exit_bridge_out, net_bridge, gas_bridge) = match &exit_bridge {
        Ok(q) => (
            Some(q.out_usd),
            Some(net_pct(q.out_usd, entry.gas_usd + q.gas_usd)),
            Some(entry.gas_usd + q.gas_usd),
        ),
        Err(_) => (None, None, None),
    };

    // 出口の片方が取れなければ warn に残す（取れた方だけで判定し、欠測を隠さない）
    let mut notes: Vec<String> = Vec::new();
    if let Err(e) = &exit_same {
        notes.push(format!("exit_same: {e}"));
    }
    if let Err(e) = &exit_bridge {
        notes.push(format!("exit_bridge: {e}"));
    }
    if !notes.is_empty() {
        if !warn.is_empty() {
            warn.push_str("; ");
        }
        warn.push_str(&notes.join("; "));
    }

    let (exit_via, net_best, gas_usd) = match (net_same, net_bridge) {
        (Some(a), Some(b)) if b > a => ("bridge".to_string(), Some(b), gas_bridge),
        (Some(a), _) => ("same_chain".to_string(), Some(a), gas_same),
        (None, Some(b)) => ("bridge".to_string(), Some(b), gas_bridge),
        (None, None) => (String::new(), None, None),
    };
    let error = if net_best.is_none() {
        "exit: both exits failed".to_string()
    } else {
        String::new()
    };

    Row {
        direction: "buy_bridged",
        entry_out: Some(entry.out_usd),
        raw_spread: Some(raw_spread),
        exit_same_out,
        net_same,
        exit_bridge_out,
        net_bridge,
        exit_via,
        net_best,
        gas_usd,
        error,
        warn,
    }
}

async fn measure_buy_native(
    client: &reqwest::Client,
    t: &Target,
    start_raw: u64,
    paraswap_interval_ms: u64,
) -> Row {
    tokio::time::sleep(Duration::from_millis(paraswap_interval_ms)).await;
    let entry = match fetch_paraswap(client, t.chain_id, t.bridged, t.native, start_raw).await {
        Ok(q) => q,
        Err(e) => return Row::error("buy_native", format!("entry: {e}")),
    };
    let raw_spread = (entry.out_usd / TRADE_USD - 1.0) * 100.0;
    let mut warn = String::new();
    if !sanity_ok(entry.out_usd) {
        warn = "sanity_ng: entry_out outside 0.5-2.0x par".to_string();
    }
    tokio::time::sleep(Duration::from_millis(paraswap_interval_ms)).await;
    match fetch_paraswap(client, t.chain_id, t.native, t.bridged, entry.out_raw).await {
        Ok(exit) => {
            let gas = entry.gas_usd + exit.gas_usd;
            let net = net_pct(exit.out_usd, gas);
            Row {
                direction: "buy_native",
                entry_out: Some(entry.out_usd),
                raw_spread: Some(raw_spread),
                exit_same_out: Some(exit.out_usd),
                net_same: Some(net),
                exit_bridge_out: None,
                net_bridge: None,
                exit_via: "same_chain".to_string(),
                net_best: Some(net),
                gas_usd: Some(gas),
                error: String::new(),
                warn,
            }
        }
        Err(e) => Row {
            direction: "buy_native",
            entry_out: Some(entry.out_usd),
            raw_spread: Some(raw_spread),
            exit_same_out: None,
            net_same: None,
            exit_bridge_out: None,
            net_bridge: None,
            exit_via: String::new(),
            net_best: None,
            gas_usd: None,
            error: format!("exit: {e}"),
            warn,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn write_row(
    file: &mut std::fs::File,
    ts: u64,
    t: &Target,
    row: Row,
    threshold: f64,
    candidate_pct: f64,
    tracker: &mut EpisodeTracker,
    errors: &mut usize,
    skipped: &mut usize,
    best_net: &mut f64,
    best_line: &mut String,
) {
    let sanity = row.entry_out.map(sanity_ok).unwrap_or(false);
    let candidate = sanity && row.net_best.map(|n| n >= candidate_pct).unwrap_or(false);
    let qualified = sanity && row.net_best.map(|n| n >= threshold).unwrap_or(false);
    let key = format!("{}|{}", t.id, row.direction);
    let (is_episode, episode_id) = tracker.record(&key, ts, qualified);
    if !row.error.is_empty() {
        *errors += 1;
    }
    if row.warn.contains("skipped:") {
        *skipped += 1;
    }
    if let Some(n) = row.net_best {
        if n > *best_net {
            *best_net = n;
            *best_line = format!(
                "top {} {} net {:+.3}% via {}{}",
                t.id,
                row.direction,
                n,
                row.exit_via,
                if t.control { " (control)" } else { "" }
            );
        }
    }
    let _ = writeln!(
        file,
        "{ts},{},{},{},{},exec_quote,{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
        t.id,
        t.network,
        t.chain_id,
        row.direction,
        fmt(row.entry_out, 6),
        fmt(row.raw_spread, 4),
        fmt(row.exit_same_out, 6),
        fmt(row.net_same, 4),
        fmt(row.exit_bridge_out, 6),
        fmt(row.net_bridge, 4),
        row.exit_via,
        fmt(row.net_best, 4),
        fmt(row.gas_usd, 4),
        if candidate { 1 } else { 0 },
        if qualified { 1 } else { 0 },
        if is_episode { 1 } else { 0 },
        if episode_id > 0 {
            episode_id.to_string()
        } else {
            String::new()
        },
        clean(&row.error),
        clean(&row.warn),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_pct_is_exit_included_after_gas() {
        // 入口で +0.664% でも出口込みで目減りすれば net はマイナス（exp-009 型）
        assert!((net_pct(64.959, 0.0) - (-0.0631)).abs() < 0.001);
        assert!((net_pct(65.13, 0.065) - 0.10).abs() < 0.001);
        assert!((net_pct(65.0, 0.0)).abs() < 1e-9);
    }

    #[test]
    fn sanity_rejects_off_par_entry() {
        assert!(sanity_ok(65.0));
        assert!(sanity_ok(64.5));
        assert!(!sanity_ok(20.0));
        assert!(!sanity_ok(200.0));
    }

    #[test]
    fn episode_counts_starts_not_rows() {
        let mut tr = EpisodeTracker::default();
        assert_eq!(tr.record("a", 0, true), (true, 1));
        assert_eq!(tr.record("a", 60, true), (false, 1)); // 連続は同一
        assert_eq!(tr.record("a", 120, false), (false, 0)); // 途切れた
        assert_eq!(tr.record("a", 180, true), (true, 2));
        // 空白が EPISODE_GAP_SEC 超なら別エピソード
        assert_eq!(tr.record("a", 180 + EPISODE_GAP_SEC + 60, true), (true, 3));
        assert_eq!(tr.total, 3);
    }

    #[test]
    fn parse_paraswap_sample() {
        // 2026-12-20 実測: Arbitrum native->USDC.e $65 -> 65.000296
        let body: Value = serde_json::json!({
            "priceRoute": {"destAmount": "65000296", "gasCostUSD": "0.005346"}
        });
        let q = parse_paraswap(&body).unwrap();
        assert!((q.out_usd - 65.000296).abs() < 1e-9);
        assert_eq!(q.out_raw, 65000296);
    }

    #[test]
    fn parse_relay_sample() {
        // 2026-12-20 実測: Arbitrum USDC.e -> Base USDC $65 -> 64.96656
        let body: Value = serde_json::json!({
            "details": {"currencyOut": {"amountFormatted": "64.96656"}},
            "fees": {"gas": {"amountUsd": "0.01"}}
        });
        let q = parse_relay(&body).unwrap();
        assert!((q.out_usd - 64.96656).abs() < 1e-9);
    }

    #[test]
    fn header_shape() {
        assert_eq!(CSV_HEADER.split(',').count(), 21);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
            "candidate",
            "qualified",
            "is_episode",
            "exit_via",
            "source_type",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
    }

    #[test]
    fn targets_include_control_and_no_avax() {
        assert_eq!(TARGETS.len(), 5);
        assert_eq!(TARGETS.iter().filter(|t| t.control).count(), 1);
        assert!(TARGETS.iter().all(|t| t.chain_id != 43114));
    }
}
