// bot-fleet 実験001「全レジ比べ」: venue を1つずつ指定して SOL→USDC の売り quote を比べる
// 使い方: cargo run（約30分: 30秒おきに60ラウンド。1ラウンド = 3 venue を順に quote）
//   回数と間隔は環境変数で上書きできる: ROUNDS（既定60）/ INTERVAL_SEC（既定30）
//   Actions 用（1ラウンドだけ測って即終了）: ROUNDS=1 INTERVAL_SEC=0 cargo run
// できるもの:
//   data/quotes.csv  : timestamp,venue,sol_amount,out_usdc,quote_price_usd,impact_pct
//   data/summary.csv : timestamp,best_venue,worst_venue,spread_pct
// 発注なし・読み取り専用・dry-run。秘密鍵・wallet・swap は一切なし。
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---------- 定数（Solana 固有の値はここに集約） ----------
const DEFAULT_ROUNDS: u64 = 60; // ラウンド数の既定値（環境変数 ROUNDS で上書き）
const DEFAULT_INTERVAL_SECS: u64 = 30; // ラウンドの間隔（秒）の既定値（環境変数 INTERVAL_SEC で上書き）
const YEN_AMOUNT: f64 = 10000.0; // 見積もり金額（円）
const YEN_PER_USD: f64 = 155.0; // 1ドル = 何円か
const VENUES: [&str; 3] = ["Orca V2", "Raydium", "Meteora DLMM"]; // Jupiter の dexes に渡す名前
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const QUOTE_URL: &str = "https://lite-api.jup.ag/swap/v1/quote";
const DEXSCREENER_URL: &str =
    "https://api.dexscreener.com/token-pairs/v1/solana/So11111111111111111111111111111111111111112";
// 出力ファイルは実行ごとに分ける（data/run-<起動時刻>-quotes.csv / -summary.csv）。
// GitHub Actions で複数 run が同じファイルへ追記すると git の競合で失敗するため。

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// 環境変数 name を数値として読む。未設定なら default。読めない値は警告を1行出して default。
fn env_u64(name: &str, default: u64) -> u64 {
    match std::env::var(name) {
        Err(_) => default, // 未設定（または読めない文字列）は既定値
        Ok(v) => v.trim().parse().unwrap_or_else(|_| {
            eprintln!("警告: 環境変数 {}=\"{}\" は数値として読めないため、既定値 {} を使います", name, v, default);
            default
        }),
    }
}

// 応答本文の先頭100文字だけ取る（エラー表示用。日本語でも文字の途中で切れない）
fn head(body: &str) -> String {
    body.chars().take(100).collect::<String>().replace('\n', " ")
}

// ================= 取得層 =================

// Dexscreener の SOL/USDC プールのうち、流動性1位の板価格（USD）を返す。
// 数量の逆算にだけ使う（quote の比較には使わない）。
async fn fetch_sol_price_usd(client: &reqwest::Client) -> Result<f64, String> {
    let body = client
        .get(DEXSCREENER_URL)
        .send()
        .await
        .map_err(|e| format!("Dexscreener HTTP取得に失敗: {}", e))?
        .text()
        .await
        .map_err(|e| format!("Dexscreener 本文の取得に失敗: {}", e))?;
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("Dexscreener JSONの解釈に失敗: {}", e))?;
    let pairs = json.as_array().ok_or("Dexscreener: 想定と違う形式でした")?;

    // SOL/USDC だけ抜き出して (流動性, 価格) の最大を探す
    let mut best: Option<(f64, f64)> = None;
    for p in pairs {
        if p["baseToken"]["symbol"].as_str() != Some("SOL")
            || p["quoteToken"]["symbol"].as_str() != Some("USDC")
        {
            continue;
        }
        let price: f64 = p["priceUsd"].as_str().unwrap_or("0").parse().unwrap_or(0.0);
        let liq: f64 = p["liquidity"]["usd"].as_f64().unwrap_or(0.0);
        if price <= 0.0 {
            continue;
        }
        if best.map_or(true, |(l, _)| liq > l) {
            best = Some((liq, price));
        }
    }
    best.map(|(_, price)| price)
        .ok_or_else(|| "SOL/USDC プールが見つかりませんでした".to_string())
}

// venue を1つ指定して「いま売ったらいくら受け取れるか」を Jupiter に聞く（発注はしない）。
// 成功: (受け取る USDC, priceImpactPct)。400 など失敗は Err にして呼び出し元で記録する。
async fn fetch_venue_quote(
    client: &reqwest::Client,
    venue: &str,
    lamports: u64,
) -> Result<(f64, String), String> {
    let amount = lamports.to_string();
    // .query() が空白を "+" にエンコードしてくれる（Orca V2 → dexes=Orca+V2）
    let resp = client
        .get(QUOTE_URL)
        .query(&[
            ("inputMint", SOL_MINT),
            ("outputMint", USDC_MINT),
            ("amount", amount.as_str()),
            ("slippageBps", "50"),
            ("dexes", venue),
            ("onlyDirectRoutes", "true"),
        ])
        .send()
        .await
        .map_err(|e| format!("HTTP取得に失敗: {}", e))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("本文の取得に失敗: {}", e))?;
    if !status.is_success() {
        return Err(format!("HTTP {}: {}", status.as_u16(), head(&body)));
    }
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("JSONの解釈に失敗: {}", e))?;
    let out_raw: f64 = json["outAmount"].as_str().unwrap_or("0").parse().unwrap_or(0.0);
    if out_raw <= 0.0 {
        return Err(format!("outAmount が取れませんでした: {}", head(&body)));
    }
    let impact = json["priceImpactPct"].as_str().unwrap_or("?").to_string();
    Ok((out_raw / 1_000_000.0, impact)) // USDC は6桁
}

// ================= 計算層 =================

// 「1万円」分の SOL を lamports（SOL の最小単位。1 SOL = 10億）にする
fn lamports_for_yen(sol_price_usd: f64) -> u64 {
    let sol_amount = YEN_AMOUNT / YEN_PER_USD / sol_price_usd;
    (sol_amount * 1_000_000_000.0) as u64 // `as u64` ＝ 小数を整数に変換
}

// 取れた venue の (名前, quote価格) から (best, worst, spread%) を作る。2未満なら None。
fn summarize<'a>(ok: &[(&'a str, f64)]) -> Option<(&'a str, &'a str, f64)> {
    if ok.len() < 2 {
        return None;
    }
    let best = ok.iter().max_by(|a, b| a.1.partial_cmp(&b.1).unwrap())?;
    let worst = ok.iter().min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())?;
    Some((best.0, worst.0, (best.1 - worst.1) / worst.1 * 100.0))
}

// ================= 記録層 =================

// 追記で開く。空ファイルのときだけ見出し行を書く。
fn open_csv(path: &str, header: &str) -> Result<File, String> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("{} を開けませんでした: {}", path, e))?;
    if file.metadata().map(|m| m.len() == 0).unwrap_or(false) {
        let _ = writeln!(file, "{}", header);
    }
    Ok(file)
}

#[tokio::main]
async fn main() {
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
    let run_id = now_unix();
    let quotes_path = format!("data/run-{}-quotes.csv", run_id);
    let summary_path = format!("data/run-{}-summary.csv", run_id);
    let mut quotes = open_csv(&quotes_path, "timestamp,venue,sol_amount,out_usdc,quote_price_usd,impact_pct")
        .unwrap_or_else(|e| {
            eprintln!("{}", e);
            std::process::exit(1);
        });
    let mut summary = open_csv(&summary_path, "timestamp,best_venue,worst_venue,spread_pct")
        .unwrap_or_else(|e| {
            eprintln!("{}", e);
            std::process::exit(1);
        });

    // 回数と間隔は起動時に1回だけ決める（環境変数 → なければ既定値）
    let rounds = env_u64("ROUNDS", DEFAULT_ROUNDS) as usize;
    let interval_secs = env_u64("INTERVAL_SEC", DEFAULT_INTERVAL_SECS);

    println!(
        "開始: {}ラウンド × {}秒おき × {} venue。data/ に記録します。",
        rounds,
        interval_secs,
        VENUES.len()
    );

    for round in 0..rounds {
        let ts = now_unix();

        // ラウンド冒頭で1回だけ数量を決め、3 venue で同じ数量を使う
        match fetch_sol_price_usd(&client).await {
            Err(msg) => {
                // 数量が決められないラウンドは行を書かずに次へ進む
                eprintln!("[{}回目] 価格取得に失敗: {}（このラウンドはスキップ）", round + 1, msg);
            }
            Ok(sol_price) => {
                let lamports = lamports_for_yen(sol_price);
                let sol_amount = lamports as f64 / 1_000_000_000.0;
                let mut ok: Vec<(&str, f64)> = Vec::new();

                for venue in VENUES {
                    match fetch_venue_quote(&client, venue, lamports).await {
                        Ok((out_usdc, impact)) => {
                            let price = out_usdc / sol_amount; // 実効価格 USD/SOL
                            println!(
                                "[{}回目] {:<12} out {:.2} USDC / price ${:.4} / impact {}",
                                round + 1, venue, out_usdc, price, impact
                            );
                            let _ = writeln!(
                                quotes,
                                "{},{},{:.9},{:.6},{:.4},{}",
                                ts, venue, sol_amount, out_usdc, price, impact
                            );
                            ok.push((venue, price));
                        }
                        Err(msg) => {
                            // 失敗しても止めない。out/price/impact は空欄で行を残す
                            eprintln!("[{}回目] {} quote 失敗: {}", round + 1, venue, msg);
                            let _ = writeln!(quotes, "{},{},{:.9},,,", ts, venue, sol_amount);
                        }
                    }
                }

                match summarize(&ok) {
                    Some((best, worst, spread)) => {
                        println!("[{}回目] best {} / worst {} / spread {:.4}%", round + 1, best, worst, spread);
                        let _ = writeln!(summary, "{},{},{},{:.4}", ts, best, worst, spread);
                    }
                    None => {
                        // 取れた venue が2つ未満 → 空欄
                        let _ = writeln!(summary, "{},,,", ts);
                    }
                }
            }
        }

        // 最後のラウンドが終わったら待たずに終了
        if round + 1 < rounds {
            tokio::time::sleep(Duration::from_secs(interval_secs)).await;
        }
    }

    println!("完了。cat {} / {} で記録を見てみよう。", quotes_path, summary_path);
}
