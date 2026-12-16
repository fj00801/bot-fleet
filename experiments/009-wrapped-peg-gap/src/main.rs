// 実験009: 同チェーン内ラップド資産ペッグ乖離モニター（型④の正攻法）
// Arbitrum / Base / Sonic / Unichain 上のペッグ資産ペア（公正比 1.0 の
// ステーブル同士）について、
//   signal_dev_pct = (プール価格比 - 1) * 100        … GeckoTerminal spot（シグナル）
//   net_exec_pct   = max(A->B, B->A の実行 quote 乖離) - ガス%  … Paraswap quote（実行可能側）
// を $65（約¥10,000）相当で測り、CSV に記録する。
// 教訓（exp-001/005、2026-12-16 実測）: 薄いプールの spot 乖離は実行 quote では
// 消えることがある（Base USDbC/USDC プール比 1.0046 に対し Paraswap はほぼ 1:1）。
// 判定は net_exec で行い、signal は「どこで何が起きたか」の記録に使う。
// 読み取り専用・dry-run。鍵・発注コードなし。
// 使い方: cargo run --release（ROUNDS / INTERVAL_SEC は環境変数で変更可。
//         既定 2016回 × 300秒 = 7日分。動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GT_BASE: &str = "https://api.geckoterminal.com/api/v2";
const PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DEFAULT_THRESHOLD_PCT: f64 = 0.30; // 合格の形: net_exec +0.30%以上

const CSV_HEADER: &str = "timestamp,target,network,pool_ratio,signal_dev_pct,\
reserve_usd,vol24_usd,pool_fee_pct,exec_dev_ab_pct,exec_dev_ba_pct,\
gas_usd_best,net_exec_pct,roundtrip_net_pct,above_threshold,error";

struct Target {
    id: &'static str,
    network: &'static str,        // GeckoTerminal network id
    pool: &'static str,           // GeckoTerminal pool address / v4 pool id
    token_a: &'static str,        // プールの base token
    token_b: &'static str,        // プールの quote token
    decimals: u32,                // 両トークン共通（全対象 6 桁前提、DESIGN 参照）
    paraswap_network: Option<u64>, // None = 実行 quote 取得不可（Sonic）
}

// 対象8ペア（2026-12-16 GeckoTerminal / Paraswap curl 実測で選定。詳細は DESIGN.md）
const TARGETS: &[Target] = &[
    Target { id: "arb-usdc-usdce", network: "arbitrum",
        pool: "0xc86eb7b85807020b4548ee05b54bfc956eebbfcd",
        token_a: "0xaf88d065e77c8cC2239327C5EDb3A432268e5831", // native USDC
        token_b: "0xFF970A61A04b1cA14834A43f5dE4533eBDDB5CC8", // USDC.e (bridged)
        decimals: 6, paraswap_network: Some(42161) },
    Target { id: "arb-usdc-usdt", network: "arbitrum",
        pool: "0xbe3ad6a5669dc0b8b12febc03608860c31e2eef6",
        token_a: "0xaf88d065e77c8cC2239327C5EDb3A432268e5831",
        token_b: "0xfd086bc7cd5c481dcc9c85ebe478a1c0b69fcbb9", // USDT
        decimals: 6, paraswap_network: Some(42161) },
    Target { id: "base-usdbc-usdc", network: "base",
        pool: "0x867dbb1b6417abcb3696d5a5d9cc38cbf9f0f6d17355515fe1c8303e791832c4",
        token_a: "0xd9aAEc86B65D86f6A7B5B1b0c42FFA531710b6CA", // USDbC (bridged)
        token_b: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913", // native USDC
        decimals: 6, paraswap_network: Some(8453) },
    Target { id: "base-axlusdc-usdc", network: "base",
        pool: "0xf6c5f01c7f3148891ad0e19df78743d31e390d1f",
        token_a: "0xeb466342c4d449bc9f53a865d5cb90586f405215", // axlUSDC (Axelar)
        token_b: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        decimals: 6, paraswap_network: Some(8453) },
    Target { id: "sonic-usdce-usdt", network: "sonic",
        pool: "0x9053fe060f412ad5677f934f89e07524343ee8e7",
        token_a: "0x29219dd400f2bf60e5a23d13be72b486d4038894", // USDC.e
        token_b: "0x6047828dc181963ba44974801ff68e538da5eaf9", // USDT
        decimals: 6, paraswap_network: None },
    Target { id: "sonic-usdce-scusd", network: "sonic",
        pool: "0x2c13383855377faf5a562f1aef47e4be7a0f12ac",
        token_a: "0x29219dd400f2bf60e5a23d13be72b486d4038894",
        token_b: "0xd3dce716f3ef535c5ff8d041c1a41c3bd89b97ae", // scUSD
        decimals: 6, paraswap_network: None },
    Target { id: "unichain-usdc-usd0", network: "unichain",
        pool: "0x77ea9d2be50eb3e82b62db928a1bcc573064dd2a14f5026847e755518c8659c9",
        token_a: "0x078d782b760474a361dda0af3839290b0ef57ad6", // USDC
        token_b: "0x9151434b16b9763660705744891fa906f660ecc5", // USD0
        decimals: 6, paraswap_network: Some(130) },
    Target { id: "unichain-usdc-usdt", network: "unichain",
        pool: "0x3d4d39a2ec28d80efa72679e47b8d4621caeecc15af8f21be97db234657d5fa7",
        token_a: "0x078d782b760474a361dda0af3839290b0ef57ad6",
        token_b: "0x588ce4f028d8e7b53b687865d6a67b3a54c75518", // USDT
        decimals: 6, paraswap_network: Some(130) },
];

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}
fn env_f64(key: &str, default: f64) -> f64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}
fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
fn parse_f64(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    // 取得失敗は最大3回再試行（間欠失敗を「0件」と誤認しない。weak-evm の教訓）
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
        }
        match client.get(url).header("Accept", "application/json").send().await {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.map_err(|e| format!("body: {e}"))?;
                return serde_json::from_str(&text).map_err(|e| format!("json: {e}"));
            }
            Ok(resp) => last_err = format!("http {}", resp.status()),
            Err(e) => last_err = format!("request: {e}"),
        }
    }
    Err(last_err)
}

struct PoolSignal {
    ratio: f64,
    reserve_usd: f64,
    vol24_usd: f64,
    fee_pct: Option<f64>,
}

async fn fetch_pool(client: &reqwest::Client, t: &Target) -> Result<PoolSignal, String> {
    let url = format!("{GT_BASE}/networks/{}/pools/{}", t.network, t.pool);
    let body = get_json(client, &url).await?;
    let a = &body["data"]["attributes"];
    let ratio = parse_f64(&a["base_token_price_quote_token"]).ok_or("ratio missing")?;
    Ok(PoolSignal {
        ratio,
        reserve_usd: parse_f64(&a["reserve_in_usd"]).unwrap_or(0.0),
        vol24_usd: parse_f64(&a["volume_usd"]["h24"]).unwrap_or(0.0),
        fee_pct: parse_f64(&a["pool_fee_percentage"]),
    })
}

// Paraswap 実行 quote: $65 相当を src->dest に替えたときの受取額(USD換算)とガスUSD
async fn fetch_quote(
    client: &reqwest::Client,
    network: u64,
    src: &str,
    dest: &str,
    decimals: u32,
) -> Result<(f64, f64), String> {
    let amount = (TRADE_USD * 10f64.powi(decimals as i32)) as u64;
    let url = format!(
        "{PARASWAP_BASE}?srcToken={src}&destToken={dest}&amount={amount}\
         &srcDecimals={decimals}&destDecimals={decimals}&side=SELL&network={network}"
    );
    let body = get_json(client, &url).await?;
    let route = &body["priceRoute"];
    let dest_amount = parse_f64(&route["destAmount"]).ok_or_else(|| {
        body["error"].as_str().unwrap_or("destAmount missing").to_string()
    })?;
    let dest_usd = dest_amount / 10f64.powi(decimals as i32);
    let gas_usd = parse_f64(&route["gasCostUSD"]).unwrap_or(0.0);
    Ok((dest_usd, gas_usd))
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 2016); // 7日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new().create(true).append(true).open(&path).expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!("exp-009 wrapped-peg-gap: rounds={rounds} interval={interval_sec}s threshold={threshold}% trade=${TRADE_USD} -> {path}");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("wrapped-peg-gap/0.1")
        .build()
        .expect("client");

    // 持続時間の追跡: target id -> 閾値超えが続いている開始時刻
    let mut above_since: HashMap<&'static str, u64> = HashMap::new();

    for round in 1..=rounds {
        let ts = now_unix();
        let mut above_now: Vec<&'static str> = Vec::new();
        let mut best_line = String::new();
        let mut best_net = f64::MIN;

        for t in TARGETS {
            // GeckoTerminal 無料枠（約30req/分）対策に間隔を空ける
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let signal = fetch_pool(&client, t).await;

            // 実行 quote 両方向（Paraswap 対応チェーンのみ）
            let (mut dev_ab, mut dev_ba, mut gas_best, mut net_exec, mut roundtrip) =
                (None, None, None, None, None);
            let mut quote_err = String::new();
            if let Some(net) = t.paraswap_network {
                let ab = fetch_quote(&client, net, t.token_a, t.token_b, t.decimals).await;
                let ba = fetch_quote(&client, net, t.token_b, t.token_a, t.decimals).await;
                match (ab, ba) {
                    (Ok((dest_ab, gas_ab)), Ok((dest_ba, gas_ba))) => {
                        let d_ab = (dest_ab / TRADE_USD - 1.0) * 100.0;
                        let d_ba = (dest_ba / TRADE_USD - 1.0) * 100.0;
                        // 良い方向の片道乖離から、その方向のガス%を引く
                        let (best_dev, best_gas) =
                            if d_ab >= d_ba { (d_ab, gas_ab) } else { (d_ba, gas_ba) };
                        dev_ab = Some(d_ab);
                        dev_ba = Some(d_ba);
                        gas_best = Some(best_gas);
                        net_exec = Some(best_dev - best_gas / TRADE_USD * 100.0);
                        roundtrip = Some(
                            ((dest_ab / TRADE_USD) * (dest_ba / TRADE_USD) - 1.0) * 100.0
                                - (gas_ab + gas_ba) / TRADE_USD * 100.0,
                        );
                    }
                    (Err(e), _) | (_, Err(e)) => quote_err = format!("quote: {e}"),
                }
            }

            let fmt = |v: Option<f64>, prec: usize| match v {
                Some(x) => format!("{x:.prec$}"),
                None => String::new(),
            };
            match signal {
                Ok(s) => {
                    let signal_dev = (s.ratio - 1.0) * 100.0;
                    let above = net_exec.map(|n| n >= threshold).unwrap_or(false);
                    if above {
                        above_now.push(t.id);
                    }
                    if let Some(n) = net_exec {
                        if n > best_net {
                            best_net = n;
                            best_line = format!(
                                "top {} net_exec {:+.3}% signal {:+.3}%",
                                t.id, n, signal_dev
                            );
                        }
                    }
                    let _ = writeln!(
                        file,
                        "{ts},{},{},{:.6},{:.4},{:.0},{:.0},{},{},{},{},{},{},{},{}",
                        t.id, t.network, s.ratio, signal_dev, s.reserve_usd, s.vol24_usd,
                        fmt(s.fee_pct, 3), fmt(dev_ab, 4), fmt(dev_ba, 4),
                        fmt(gas_best, 4), fmt(net_exec, 4), fmt(roundtrip, 4),
                        if above { 1 } else { 0 },
                        quote_err.replace(',', ";")
                    );
                }
                Err(e) => {
                    // 失敗を空欄でなく error 列に残す（「緑なのにデータなし」防止）
                    let err = format!("pool: {e} {quote_err}").replace(',', ";");
                    let _ = writeln!(
                        file,
                        "{ts},{},{},,,,,{},{},{},{},{},0,{err}",
                        t.id, t.network,
                        fmt(dev_ab, 4), fmt(dev_ba, 4), fmt(gas_best, 4),
                        fmt(net_exec, 4), fmt(roundtrip, 4)
                    );
                }
            }
        }

        // 持続追跡の更新（合格の形は10分持続）
        above_since.retain(|k, _| above_now.contains(k));
        for id in &above_now {
            above_since.entry(id).or_insert(ts);
        }
        let sustained: Vec<String> = above_since
            .iter()
            .filter(|(_, &since)| ts.saturating_sub(since) >= 600)
            .map(|(k, since)| format!("{k}({}分)", (ts - since) / 60))
            .collect();
        println!(
            "[{round}/{rounds}] ts={ts} 閾値超え{}件 10分持続{:?} | {}",
            above_now.len(),
            sustained,
            if best_line.is_empty() { "no quote".into() } else { best_line }
        );
        let _ = file.flush();
        if round < rounds {
            tokio::time::sleep(Duration::from_secs(interval_sec)).await;
        }
    }
    println!("done -> {path}");
}
