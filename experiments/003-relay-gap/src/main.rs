// 実験003: 複数銘柄リレー乖離（SOL→USDC→USDT→SOL）
// ¥10,000 相当の SOL を出発点に、3段リレー quote を連鎖させる（各段の out を次の段の in に）。
// 比較基準として同じ回の直接往復（SOL→USDC→SOL）も取り、リレーが直接往復より
// 安くなる場面（relay_advantage_pct > 0）があるかを測る。
// Jupiter は内部で最良ルートを探すため、事前予想は「手動リレーは勝てないはず」。
// 測るのは、その予想が破れる場面があるかどうか。
// quote のみ・読み取り専用・dry-run。段が失敗した回は下流を取らず、空欄で記録して次へ進む。
// 使い方: cargo run（ROUNDS / INTERVAL_SEC は環境変数で変更可。既定 60回 × 30秒）
use serde::Deserialize;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---- 定数（Solana 固有の値はここと取得層に閉じ込める）----
const QUOTE_URL: &str = "https://lite-api.jup.ag/swap/v1/quote";
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const USDT_MINT: &str = "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB";
const SOL_DECIMALS: f64 = 1_000_000_000.0; // SOL は小数9桁
const STABLE_DECIMALS: f64 = 1_000_000.0; // USDC / USDT は小数6桁
const YEN_AMOUNT: f64 = 10000.0; // 出発金額（円）
const YEN_PER_USD: f64 = 155.0; // 1ドル = 何円か
// 出力ファイルは実行ごとに分ける（data/run-<起動時刻>.csv）。
// GitHub Actions で複数 run が同じファイルへ追記すると git の競合で失敗するため、パスは main で組み立てる。
const CSV_HEADER: &str = "timestamp,start_sol,leg1_out_usdc,leg1_impact_pct,leg1_route,\
leg2_out_usdt,leg2_impact_pct,leg2_route,leg3_out_sol,leg3_impact_pct,leg3_route,\
relay_loss_pct,direct_out_sol,direct_route,roundtrip_loss_pct,relay_advantage_pct";

// 環境変数を数値で読む。無い・読めないときは既定値。
fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

// quote の応答のうち使う項目だけ。outAmount は文字列で返ってくる。
#[derive(Deserialize)]
struct Quote {
    #[serde(rename = "outAmount")]
    out_amount: String,
    #[serde(rename = "priceImpactPct")]
    price_impact_pct: Option<String>,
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

// 1段分の結果: 受け取り量（最小単位）、impact%、route（venue 名を > で連結）
struct Leg {
    out_raw: u64,
    impact_pct: Option<f64>,
    route: String,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---- 取得層：Jupiter に「交換したらいくら？」と聞く（発注はしない、venue 指定なし=最良ルート）----
async fn fetch_leg(
    client: &reqwest::Client,
    input_mint: &str,
    output_mint: &str,
    amount: u64,
) -> Result<Leg, String> {
    let amount_s = amount.to_string();
    let resp = client
        .get(QUOTE_URL)
        .query(&[
            ("inputMint", input_mint),
            ("outputMint", output_mint),
            ("amount", amount_s.as_str()),
            ("slippageBps", "50"),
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
    let q: Quote = serde_json::from_str(&body)
        .map_err(|e| format!("JSONの解釈に失敗: {} / {}", e, head))?;
    let out: u64 = q
        .out_amount
        .parse()
        .map_err(|_| format!("outAmount が数値でない: {}", head))?;
    if out == 0 {
        return Err(format!("outAmount が0: {}", head));
    }
    // priceImpactPct は割合（0.0001 = 0.01%）で返るので % に直す
    let impact_pct = q
        .price_impact_pct
        .and_then(|s| s.parse::<f64>().ok())
        .map(|v| v * 100.0);
    let route = q
        .route_plan
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s.swap_info.label.clone())
        .collect::<Vec<_>>()
        .join(">");
    Ok(Leg {
        out_raw: out,
        impact_pct,
        route,
    })
}

// 失敗は stderr に残し、None（空欄）にして先へ進む。
fn ok_or_log(label: &str, r: Result<Leg, String>) -> Option<Leg> {
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            eprintln!("  {} 失敗: {}", label, e);
            None
        }
    }
}

// ---- 記録層：None は空欄の文字列にする ----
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

    // 出発量: ¥10,000 ÷ 155 = 64.516129 USDC 相当の SOL。
    // 毎回 leg0（USDC→SOL quote）で「今の ¥10,000 分の SOL 量」を決めてからリレーを始める。
    let start_usdc_raw = (YEN_AMOUNT / YEN_PER_USD * STABLE_DECIMALS) as u64;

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
        "開始: {}回 × {}秒おき / SOL→USDC→USDT→SOL vs 直接往復 SOL→USDC→SOL",
        rounds, interval
    );

    for round in 1..=rounds {
        let ts = now_unix();

        // leg0: 出発 SOL 量を決める（¥10,000 相当）
        let leg0 = ok_or_log(
            "leg0",
            fetch_leg(&client, USDC_MINT, SOL_MINT, start_usdc_raw).await,
        );
        let start_sol = leg0.as_ref().map(|l| l.out_raw as f64 / SOL_DECIMALS);

        // leg1: SOL→USDC（リレーと直接往復で共通）
        let leg1 = match &leg0 {
            Some(l0) => ok_or_log(
                "leg1",
                fetch_leg(&client, SOL_MINT, USDC_MINT, l0.out_raw).await,
            ),
            None => None,
        };
        // leg2: USDC→USDT
        let leg2 = match &leg1 {
            Some(l1) => ok_or_log(
                "leg2",
                fetch_leg(&client, USDC_MINT, USDT_MINT, l1.out_raw).await,
            ),
            None => None,
        };
        // leg3: USDT→SOL
        let leg3 = match &leg2 {
            Some(l2) => ok_or_log(
                "leg3",
                fetch_leg(&client, USDT_MINT, SOL_MINT, l2.out_raw).await,
            ),
            None => None,
        };
        // 直接往復: leg1 の USDC をそのまま SOL に戻す
        let direct = match &leg1 {
            Some(l1) => ok_or_log(
                "direct",
                fetch_leg(&client, USDC_MINT, SOL_MINT, l1.out_raw).await,
            ),
            None => None,
        };

        let relay_end_sol = leg3.as_ref().map(|l| l.out_raw as f64 / SOL_DECIMALS);
        let direct_end_sol = direct.as_ref().map(|l| l.out_raw as f64 / SOL_DECIMALS);
        // loss_pct = (1 - 終了量/出発量) * 100。プラス=減った、マイナス=増えた
        let relay_loss = match (start_sol, relay_end_sol) {
            (Some(s), Some(e)) => Some((1.0 - e / s) * 100.0),
            _ => None,
        };
        let roundtrip_loss = match (start_sol, direct_end_sol) {
            (Some(s), Some(e)) => Some((1.0 - e / s) * 100.0),
            _ => None,
        };
        // advantage = 直接往復ロス − リレーロス。プラスならリレーの方が安い
        let advantage = match (roundtrip_loss, relay_loss) {
            (Some(rt), Some(rl)) => Some(rt - rl),
            _ => None,
        };

        let row = format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            ts,
            cell(start_sol, 9),
            cell(leg1.as_ref().map(|l| l.out_raw as f64 / STABLE_DECIMALS), 6),
            cell(leg1.as_ref().and_then(|l| l.impact_pct), 6),
            leg1.as_ref().map(|l| l.route.clone()).unwrap_or_default(),
            cell(leg2.as_ref().map(|l| l.out_raw as f64 / STABLE_DECIMALS), 6),
            cell(leg2.as_ref().and_then(|l| l.impact_pct), 6),
            leg2.as_ref().map(|l| l.route.clone()).unwrap_or_default(),
            cell(relay_end_sol, 9),
            cell(leg3.as_ref().and_then(|l| l.impact_pct), 6),
            leg3.as_ref().map(|l| l.route.clone()).unwrap_or_default(),
            cell(relay_loss, 4),
            cell(direct_end_sol, 9),
            direct.as_ref().map(|l| l.route.clone()).unwrap_or_default(),
            cell(roundtrip_loss, 4),
            cell(advantage, 4),
        );
        if let Err(e) = writeln!(file, "{}", row) {
            eprintln!("CSV 書き込み失敗: {}", e);
        }
        let _ = file.flush();

        println!(
            "[{}/{}] relay_loss {}% / roundtrip_loss {}% / advantage {}%",
            round,
            rounds,
            cell(relay_loss, 4),
            cell(roundtrip_loss, 4),
            cell(advantage, 4)
        );

        if round < rounds && interval > 0 {
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    }

    println!("完了。cat {} で記録を見てみよう。", csv_path);
}
