// 実験005: venue ペア往復（USDC→SOL→USDC を4通り測る）
//   A: Orca V2 で買い → Meteora DLMM で売り
//   B: Meteora DLMM で買い → Orca V2 で売り
//   ベンチ1: Orca V2 で買い → Orca V2 で売り
//   ベンチ2: Meteora DLMM で買い → Meteora DLMM で売り
// 買い quote の outAmount をそのまま売り quote の入力にする（Week 3 A と同じ連鎖）。
// quote のみ・読み取り専用・dry-run。どれかが失敗しても止まらず、空欄で記録して次へ進む。
// 使い方: cargo run（ROUNDS / INTERVAL_SEC は環境変数で変更可。既定 60回 × 30秒）
use serde::Deserialize;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---- 定数（Solana 固有の値はここと取得層に閉じ込める）----
const QUOTE_URL: &str = "https://lite-api.jup.ag/swap/v1/quote";
const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
const USDC_DECIMALS: f64 = 1_000_000.0; // USDC は小数6桁
const YEN_AMOUNT: f64 = 10000.0; // 出発金額（円）
const YEN_PER_USD: f64 = 155.0; // 1ドル = 何円か
const DEX_ORCA: &str = "Orca V2";
const DEX_DLMM: &str = "Meteora DLMM";
// 出力ファイルは実行ごとに分ける（data/run-<起動時刻>.csv）。
// GitHub Actions で複数 run が同じファイルへ追記すると git の競合で失敗するため、CSV_PATH は main で組み立てる。
const CSV_HEADER: &str =
    "timestamp,start_usdc,a_end_usdc,a_pnl_pct,b_end_usdc,b_pnl_pct,bench_orca_pnl_pct,bench_dlmm_pnl_pct";

// 環境変数を数値で読む。無い・読めないときは既定値。
fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

// quote の応答のうち使う項目だけ。outAmount は文字列で返ってくる。
// #[derive(Deserialize)] = JSON から自動でこの形に読み込めるようにする印。
#[derive(Deserialize)]
struct Quote {
    #[serde(rename = "outAmount")]
    out_amount: String,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---- 取得層：Jupiter に「この venue だけで交換したらいくら？」と聞く（発注はしない）----
// 成功: 受け取り量（最小単位）。.await は「通信の返事を待つ」印（async 関数の中でだけ使える）。
async fn fetch_quote(
    client: &reqwest::Client,
    input_mint: &str,
    output_mint: &str,
    amount: u64,
    dex: &str,
) -> Result<u64, String> {
    let amount_s = amount.to_string();
    // .query() が空白などを URL 用に自動変換してくれる（"Orca V2" → Orca%20V2）
    let resp = client
        .get(QUOTE_URL)
        .query(&[
            ("inputMint", input_mint),
            ("outputMint", output_mint),
            ("amount", amount_s.as_str()),
            ("slippageBps", "50"),
            ("onlyDirectRoutes", "true"),
            ("dexes", dex),
        ])
        .send()
        .await
        .map_err(|e| format!("HTTP取得に失敗: {}", e))?;

    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("本文の取得に失敗: {}", e))?;
    // 先頭100文字だけ（日本語でも文字の途中で切れない）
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
    Ok(out)
}

// ---- 計算層：USDC→SOL（buy_dex）→USDC（sell_dex）の往復。戻り値は終了時の USDC ----
async fn roundtrip(
    client: &reqwest::Client,
    buy_dex: &str,
    sell_dex: &str,
    start_raw: u64,
) -> Result<f64, String> {
    // 買い: 受け取った SOL（lamports）をそのまま売りの入力にする
    let sol_raw = fetch_quote(client, USDC_MINT, SOL_MINT, start_raw, buy_dex)
        .await
        .map_err(|e| format!("買い[{}]: {}", buy_dex, e))?;
    let usdc_raw = fetch_quote(client, SOL_MINT, USDC_MINT, sol_raw, sell_dex)
        .await
        .map_err(|e| format!("売り[{}]: {}", sell_dex, e))?;
    Ok(usdc_raw as f64 / USDC_DECIMALS)
}

// 失敗は stderr に残し、None（空欄）にして先へ進む。
// Option<f64> = 「値がある(Some)か、無い(None)か」を表す型。
fn ok_or_log(label: &str, r: Result<f64, String>) -> Option<f64> {
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            eprintln!("  {} 失敗: {}", label, e);
            None
        }
    }
}

// pnl_pct = (end - start) / start * 100
fn pnl_pct(start: f64, end: Option<f64>) -> Option<f64> {
    end.map(|e| (e - start) / start * 100.0)
}

// ---- 記録層：None は空欄の文字列にする ----
fn cell(v: Option<f64>, decimals: usize) -> String {
    match v {
        Some(x) => format!("{:.*}", decimals, x),
        None => String::new(),
    }
}

// #[tokio::main] = main を async で動かすための印
#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 60);
    let interval = env_u64("INTERVAL_SEC", 30);

    // 出発量: 10000円 ÷ 155 = 64.516129 USDC。整数（最小単位）に切って、その値を start_usdc として記録
    let start_raw = (YEN_AMOUNT / YEN_PER_USD * USDC_DECIMALS) as u64;
    let start_usdc = start_raw as f64 / USDC_DECIMALS;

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

    // data/ を作り、CSV を追記モードで開く（あれば後ろに足す）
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
    // 空ファイルのときだけヘッダを書く
    if file.metadata().map(|m| m.len() == 0).unwrap_or(false) {
        let _ = writeln!(file, "{}", CSV_HEADER);
    }

    println!(
        "開始: {}回 × {}秒おき / 出発 {:.6} USDC / {} ⇄ {} / onlyDirectRoutes=true",
        rounds, interval, start_usdc, DEX_ORCA, DEX_DLMM
    );

    for round in 0..rounds {
        let ts = now_unix();
        println!("[{}回目]", round + 1);

        // 4往復を順番に実行（並列にしない＝無料APIへの負荷を抑える）
        let a = ok_or_log("A(Orca→DLMM)", roundtrip(&client, DEX_ORCA, DEX_DLMM, start_raw).await);
        let b = ok_or_log("B(DLMM→Orca)", roundtrip(&client, DEX_DLMM, DEX_ORCA, start_raw).await);
        let bo = ok_or_log("bench Orca", roundtrip(&client, DEX_ORCA, DEX_ORCA, start_raw).await);
        let bd = ok_or_log("bench DLMM", roundtrip(&client, DEX_DLMM, DEX_DLMM, start_raw).await);

        let (a_p, b_p, bo_p, bd_p) = (
            pnl_pct(start_usdc, a),
            pnl_pct(start_usdc, b),
            pnl_pct(start_usdc, bo),
            pnl_pct(start_usdc, bd),
        );

        println!(
            "  A {} / B {} / bench Orca {} / bench DLMM {}  (pnl %)",
            cell(a_p, 4).if_empty("-"),
            cell(b_p, 4).if_empty("-"),
            cell(bo_p, 4).if_empty("-"),
            cell(bd_p, 4).if_empty("-"),
        );

        let _ = writeln!(
            file,
            "{},{:.6},{},{},{},{},{},{}",
            ts,
            start_usdc,
            cell(a, 6),
            cell(a_p, 4),
            cell(b, 6),
            cell(b_p, 4),
            cell(bo_p, 4),
            cell(bd_p, 4),
        );

        // 最後の回は待たずに終了
        if round + 1 < rounds {
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    }

    println!("完了。cat {} で記録を見てみよう。", csv_path);
}

// 画面表示用: 空文字を "-" に置き換える小さな道具（trait = 既存の型に後から足す機能）
trait IfEmpty {
    fn if_empty(self, alt: &str) -> String;
}
impl IfEmpty for String {
    fn if_empty(self, alt: &str) -> String {
        if self.is_empty() { alt.to_string() } else { self }
    }
}
