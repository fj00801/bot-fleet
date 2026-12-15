// 実験006: EVMクロスチェーン ETH 実効価格（Base × Arbitrum）
// 同じ量の ETH（0.044 ETH ≒ ¥10,000 相当）を両チェーンで USDC に売る quote を
// Paraswap (Velora) API（鍵なし）で取り、チェーン間の実効価格差 gap_pct と、
// 各チェーンの往復ロス（売り→買い戻し）を測る。
// 当初 KyberSwap だったが、GitHub Actions の IP が Cloudflare に 403 で弾かれたため
// 2026-12-15 に Paraswap へ差し替え（VM の datacenter IP から両チェーン quote 成功を確認）。
// quote のみ・読み取り専用・dry-run。チェーンが失敗した回は空欄で記録して次へ進む。
// 使い方: cargo run（ROUNDS / INTERVAL_SEC は環境変数で変更可。既定 60回 × 30秒）
use serde::Deserialize;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---- 定数（チェーン固有の値はここと取得層に閉じ込める）----
const API_BASE: &str = "https://api.paraswap.io";
const ETH_NATIVE: &str = "0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE";
const ETH_DECIMALS: f64 = 1_000_000_000_000_000_000.0; // ETH は小数18桁
const USDC_DECIMALS: f64 = 1_000_000.0; // USDC は小数6桁
const AMOUNT_ETH_WEI: u64 = 44_000_000_000_000_000; // 0.044 ETH ≒ ¥10,000 相当

struct Chain {
    name: &'static str, // 表示名（base / arbitrum）
    network: u64,       // Paraswap の network パラメータ（chainId）
    usdc: &'static str, // そのチェーンの USDC アドレス
}
const CHAINS: [Chain; 2] = [
    Chain {
        name: "base",
        network: 8453,
        usdc: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
    },
    Chain {
        name: "arbitrum",
        network: 42161,
        usdc: "0xaf88d065e77c8cC2239327C5EDb3A432268e5831",
    },
];

// 出力ファイルは実行ごとに分ける（data/run-<起動時刻>.csv）。
// GitHub Actions で複数 run が同じファイルへ追記すると git の競合で失敗するため、パスは main で組み立てる。
const CSV_HEADER: &str = "timestamp,base_price_usd,base_roundtrip_loss_pct,base_route,base_gas_usd,\
arb_price_usd,arb_roundtrip_loss_pct,arb_route,arb_gas_usd,gap_pct,higher_chain";

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

// Paraswap の応答のうち使う項目だけ。
#[derive(Deserialize)]
struct ApiResponse {
    #[serde(rename = "priceRoute")]
    price_route: Option<PriceRoute>,
}

#[derive(Deserialize)]
struct PriceRoute {
    #[serde(rename = "destAmount")]
    dest_amount: String,
    #[serde(rename = "gasCostUSD")]
    gas_cost_usd: Option<String>,
    #[serde(rename = "bestRoute")]
    best_route: Option<Vec<BestRoute>>,
}

#[derive(Deserialize)]
struct BestRoute {
    swaps: Option<Vec<Swap>>,
}

#[derive(Deserialize)]
struct Swap {
    #[serde(rename = "swapExchanges")]
    swap_exchanges: Option<Vec<SwapExchange>>,
}

#[derive(Deserialize)]
struct SwapExchange {
    exchange: Option<String>,
}

// 1回の quote 結果: 受け取り量（最小単位）、gas（USD）、route（exchange 名を > で連結）
struct QuoteResult {
    out_raw: u128,
    gas_usd: Option<f64>,
    route: String,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn decimals_of(token: &str) -> &'static str {
    if token == ETH_NATIVE {
        "18"
    } else {
        "6" // USDC
    }
}

// ---- 取得層：Paraswap に「交換したらいくら？」と聞く（発注はしない）----
async fn fetch_quote(
    client: &reqwest::Client,
    chain: &Chain,
    token_in: &str,
    token_out: &str,
    amount_in: u128,
) -> Result<QuoteResult, String> {
    let url = format!("{}/prices/", API_BASE);
    let amount_s = amount_in.to_string();
    let network_s = chain.network.to_string();
    let resp = client
        .get(&url)
        .query(&[
            ("srcToken", token_in),
            ("destToken", token_out),
            ("amount", amount_s.as_str()),
            ("srcDecimals", decimals_of(token_in)),
            ("destDecimals", decimals_of(token_out)),
            ("side", "SELL"),
            ("network", network_s.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("HTTP取得に失敗: {}", e))?;

    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("本文の取得に失敗: {}", e))?;
    let head: String = body.chars().take(100).collect::<String>().replace('\n', " ");
    if !status.is_success() {
        return Err(format!("HTTP {}: {}", status.as_u16(), head));
    }
    let parsed: ApiResponse = serde_json::from_str(&body)
        .map_err(|e| format!("JSONの解釈に失敗: {} / {}", e, head))?;
    let route = parsed
        .price_route
        .ok_or_else(|| format!("priceRoute が無い: {}", head))?;
    let out: u128 = route
        .dest_amount
        .parse()
        .map_err(|_| format!("destAmount が数値でない: {}", head))?;
    if out == 0 {
        return Err(format!("destAmount が0: {}", head));
    }
    let gas_usd = route.gas_cost_usd.and_then(|s| s.parse::<f64>().ok());
    let exchanges = route
        .best_route
        .unwrap_or_default()
        .iter()
        .filter_map(|b| b.swaps.as_ref())
        .flatten()
        .filter_map(|s| s.swap_exchanges.as_ref())
        .flatten()
        .filter_map(|e| e.exchange.clone())
        .collect::<Vec<_>>()
        .join(">");
    Ok(QuoteResult {
        out_raw: out,
        gas_usd,
        route: exchanges,
    })
}

// 1チェーン分の測定結果
struct ChainResult {
    price_usd: f64, // 実効価格（USDC / ETH）
    roundtrip_loss_pct: Option<f64>,
    route: String,
    gas_usd: Option<f64>,
}

// 売り quote → その out で買い戻し quote。売りが失敗したら None。
async fn measure_chain(client: &reqwest::Client, chain: &Chain) -> Option<ChainResult> {
    let sell = match fetch_quote(client, chain, ETH_NATIVE, chain.usdc, AMOUNT_ETH_WEI as u128).await
    {
        Ok(v) => v,
        Err(e) => {
            eprintln!("  {} 売り失敗: {}", chain.name, e);
            return None;
        }
    };
    let eth_amount = AMOUNT_ETH_WEI as f64 / ETH_DECIMALS;
    let price_usd = (sell.out_raw as f64 / USDC_DECIMALS) / eth_amount;

    let buyback = fetch_quote(client, chain, chain.usdc, ETH_NATIVE, sell.out_raw).await;
    let roundtrip_loss_pct = match buyback {
        Ok(b) => {
            let eth_back = b.out_raw as f64 / ETH_DECIMALS;
            Some((1.0 - eth_back / eth_amount) * 100.0)
        }
        Err(e) => {
            eprintln!("  {} 買い戻し失敗: {}", chain.name, e);
            None
        }
    };

    Some(ChainResult {
        price_usd,
        roundtrip_loss_pct,
        route: sell.route,
        gas_usd: sell.gas_usd,
    })
}

fn cell(v: Option<f64>, decimals: usize) -> String {
    match v {
        Some(x) => format!("{:.*}", decimals, x),
        None => String::new(),
    }
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 60);
    let interval = env_u64("INTERVAL_SEC", 30);

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("HTTP クライアントを作れませんでした: {}", e);
            std::process::exit(1);
        }
    };

    if let Err(e) = fs::create_dir_all("data") {
        eprintln!("data/ を作れませんでした: {}", e);
        std::process::exit(1);
    }
    let csv_path = format!("data/run-{}.csv", now_unix());
    let mut file = match OpenOptions::new().create(true).append(true).open(&csv_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{} を開けませんでした: {}", csv_path, e);
            std::process::exit(1);
        }
    };
    if file.metadata().map(|m| m.len() == 0).unwrap_or(false) {
        let _ = writeln!(file, "{}", CSV_HEADER);
    }

    println!(
        "開始: {}回 × {}秒おき / Base × Arbitrum ETH 実効価格（0.044 ETH）",
        rounds, interval
    );

    for round in 1..=rounds {
        let ts = now_unix();
        let base = measure_chain(&client, &CHAINS[0]).await;
        let arb = measure_chain(&client, &CHAINS[1]).await;

        // gap_pct = (高い方 − 安い方) / 安い方 * 100
        let (gap_pct, higher) = match (&base, &arb) {
            (Some(b), Some(a)) => {
                let (hi, lo, name) = if b.price_usd >= a.price_usd {
                    (b.price_usd, a.price_usd, "base")
                } else {
                    (a.price_usd, b.price_usd, "arbitrum")
                };
                (Some((hi - lo) / lo * 100.0), name.to_string())
            }
            _ => (None, String::new()),
        };

        let row = format!(
            "{},{},{},{},{},{},{},{},{},{},{}",
            ts,
            cell(base.as_ref().map(|r| r.price_usd), 4),
            cell(base.as_ref().and_then(|r| r.roundtrip_loss_pct), 4),
            base.as_ref().map(|r| r.route.clone()).unwrap_or_default(),
            cell(base.as_ref().and_then(|r| r.gas_usd), 6),
            cell(arb.as_ref().map(|r| r.price_usd), 4),
            cell(arb.as_ref().and_then(|r| r.roundtrip_loss_pct), 4),
            arb.as_ref().map(|r| r.route.clone()).unwrap_or_default(),
            cell(arb.as_ref().and_then(|r| r.gas_usd), 6),
            cell(gap_pct, 4),
            higher,
        );
        if let Err(e) = writeln!(file, "{}", row) {
            eprintln!("CSV 書き込み失敗: {}", e);
        }
        let _ = file.flush();

        println!(
            "[{}/{}] base ${} / arb ${} / gap {}% ({})",
            round,
            rounds,
            cell(base.as_ref().map(|r| r.price_usd), 2),
            cell(arb.as_ref().map(|r| r.price_usd), 2),
            cell(gap_pct, 4),
            higher
        );

        if round < rounds && interval > 0 {
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    }

    println!("完了。cat {} で記録を見てみよう。", csv_path);
}
