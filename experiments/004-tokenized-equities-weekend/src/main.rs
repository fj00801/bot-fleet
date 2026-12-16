// 実験004: トークン化株式の週末乖離観測（NVDAx vs Backpack NVDA）
// 米株市場が閉まっている週末に、同じ原株・別発行者の2トークンの Jupiter quote 実効価格と、
// 金曜終値（FRIDAY_CLOSE_USD で渡す）からの乖離を定期記録する。観測のみ・dry-run。
// 使い方: FRIDAY_CLOSE_USD=123.45 cargo run --release（既定 48回 × 3600秒 = 週末2日分）
// テスト: ROUNDS=2 INTERVAL_SEC=5 cargo run --release
use serde::Deserialize;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const QUOTE_URL: &str = "https://lite-api.jup.ag/swap/v1/quote";
const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
// mint は DESIGN.md で確認済みのものだけを使う（ティッカー検索しない）
const NVDAX_MINT: &str = "Xsc9qvGR1efVDFGLrVsmkzv3qi45LTBjeUKSPmx9qEh"; // xStocks, 8桁
const NVDA_BP_MINT: &str = "NVDAVuiB7hwd3m5Wa1JuHNovPaPG6BH1QNztbKFxNjv"; // Backpack, 6桁
const CSV_HEADER: &str = "timestamp,nvdax_sell_usd,nvdax_buy_usd,nvdax_route,\
bp_sell_usd,bp_buy_usd,bp_route,issuer_gap_pct,friday_close_usd,\
nvdax_vs_close_pct,bp_vs_close_pct,nvdax_spread_pct,bp_spread_pct,\
nvdax_rt65_net_pct,bp_rt65_net_pct,error";

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}
fn env_f64(key: &str) -> Option<f64> {
    std::env::var(key).ok().and_then(|v| v.parse().ok())
}
fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Deserialize)]
struct Quote {
    #[serde(rename = "outAmount")]
    out_amount: String,
    #[serde(rename = "routePlan")]
    route_plan: Option<Vec<RouteStep>>,
}
#[derive(Deserialize)]
struct RouteStep {
    #[serde(rename = "swapInfo")]
    swap_info: SwapInfo,
}
#[derive(Deserialize)]
struct SwapInfo {
    label: Option<String>,
}

struct Leg {
    out_raw: u64,
    route: String,
}

async fn fetch_leg(client: &reqwest::Client, input: &str, output: &str, amount: u64) -> Result<Leg, String> {
    let amount_s = amount.to_string();
    let resp = client
        .get(QUOTE_URL)
        .query(&[
            ("inputMint", input),
            ("outputMint", output),
            ("amount", amount_s.as_str()),
            ("slippageBps", "50"),
        ])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let q: Quote = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let route = q
        .route_plan
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s.swap_info.label.clone())
        .collect::<Vec<_>>()
        .join(">");
    Ok(Leg {
        out_raw: q.out_amount.parse().map_err(|_| "outAmount parse".to_string())?,
        route,
    })
}

// 1株分の実効価格: sell = 1株→USDC、buy = 100 USDC→株 から逆算
// あわせて $65（約1万円）往復 net: 65 USDC→株→USDC の quote 連鎖で戻り率を測る
// （panel 2026-12-16 の設計補強。mid 乖離が大きくても往復で消えるかを同時に記録する）
async fn prices(client: &reqwest::Client, mint: &str, decimals: u32) -> Result<(f64, f64, String, f64), String> {
    let one_share = 10u64.pow(decimals);
    let sell = fetch_leg(client, mint, USDC_MINT, one_share).await?;
    let sell_usd = sell.out_raw as f64 / 1_000_000.0;
    let buy = fetch_leg(client, USDC_MINT, mint, 100_000_000).await?; // 100 USDC
    let shares = buy.out_raw as f64 / one_share as f64;
    let buy_usd = if shares > 0.0 { 100.0 / shares } else { f64::NAN };
    let rt_buy = fetch_leg(client, USDC_MINT, mint, 65_000_000).await?; // 65 USDC
    let rt_sell = fetch_leg(client, mint, USDC_MINT, rt_buy.out_raw).await?;
    let rt65_net_pct = (rt_sell.out_raw as f64 / 1_000_000.0 - 65.0) / 65.0 * 100.0;
    Ok((sell_usd, buy_usd, sell.route, rt65_net_pct))
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 48);
    let interval = env_u64("INTERVAL_SEC", 3600);
    let close = env_f64("FRIDAY_CLOSE_USD");
    if close.is_none() {
        eprintln!("注意: FRIDAY_CLOSE_USD 未指定。終値乖離列は空欄になる");
    }
    fs::create_dir_all("data").ok();
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new().create(true).append(true).open(&path).expect("csv open");
    writeln!(file, "{}", CSV_HEADER).ok();
    println!("exp-004 開始: {}回 × {}秒 → {}", rounds, interval, path);

    let client = reqwest::Client::builder()
        .user_agent("tokenized-equities-weekend/0.1")
        .timeout(Duration::from_secs(20))
        .build()
        .expect("client");

    for i in 0..rounds {
        let ts = now_unix();
        let x = prices(&client, NVDAX_MINT, 8).await;
        let b = prices(&client, NVDA_BP_MINT, 6).await;
        let (row, msg) = match (x, b) {
            (Ok((xs, xb, xr, xrt)), Ok((bs, bb, br, brt))) => {
                let gap = (xs - bs) / bs * 100.0;
                let x_spread = (xb - xs) / xs * 100.0;
                let b_spread = (bb - bs) / bs * 100.0;
                let (c, xc, bc) = match close {
                    Some(c) => (
                        format!("{:.4}", c),
                        format!("{:.4}", (xs - c) / c * 100.0),
                        format!("{:.4}", (bs - c) / c * 100.0),
                    ),
                    None => (String::new(), String::new(), String::new()),
                };
                (
                    format!(
                        "{},{:.4},{:.4},{},{:.4},{:.4},{},{:.4},{},{},{},{:.4},{:.4},{:.4},{:.4},",
                        ts, xs, xb, xr, bs, bb, br, gap, c, xc, bc, x_spread, b_spread, xrt, brt
                    ),
                    format!(
                        "NVDAx ${:.2} (rt65 {:+.3}%) / BP ${:.2} (rt65 {:+.3}%) / 発行者間差 {:+.3}%",
                        xs, xrt, bs, brt, gap
                    ),
                )
            }
            (Err(e), _) | (_, Err(e)) => (
                format!("{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}", ts, "", "", "", "", "", "", "", "", "", "", "", "", "", "", e.replace(',', ";")),
                format!("エラー: {}", e),
            ),
        };
        writeln!(file, "{}", row).ok();
        file.flush().ok();
        println!("[{}/{}] {}", i + 1, rounds, msg);
        if i + 1 < rounds {
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    }
    println!("完了: {}", path);
}
