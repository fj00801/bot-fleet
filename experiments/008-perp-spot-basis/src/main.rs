// 実験008: Perp vs 現物乖離（ベーシス）＋ Funding Rate モニター
// Hyperliquid 公開API（鍵なし）metaAndAssetCtxs 1コールで全 Perp 銘柄の
// markPx / oraclePx（現物指数）/ funding（1時間ごと）を取得し、
//   basis_pct = (mark / oracle - 1) * 100
//   net_est_pct = |basis_pct| + 方向に合った funding 8時間分 - 往復手数料前提
// を計算して、候補（net_est 上位・閾値超え）を CSV に記録する。
// 読み取り専用・dry-run。鍵・発注コードなし。
// 使い方: cargo run --release（ROUNDS / INTERVAL_SEC は環境変数で変更可。
//         既定 2016回 × 300秒 = 7日分。動作確認は ROUNDS=3 INTERVAL_SEC=5）
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HL_INFO_URL: &str = "https://api.hyperliquid.xyz/info";

// ---- コスト前提（panel 判定の往復手数料。実測でなく前提値。env で上書き可）----
// DEX Swap（現物側の入出合計前提）/ Perp Taker（入出で2回）/ ガス（$65想定に対する%）
const DEFAULT_DEX_SWAP_PCT: f64 = 0.30;
const DEFAULT_PERP_TAKER_PCT: f64 = 0.045; // Hyperliquid 基礎ティア想定、未確認
const DEFAULT_GAS_PCT: f64 = 0.15;
const DEFAULT_THRESHOLD_PCT: f64 = 0.50; // 合格の形: net +0.50%以上
const DEFAULT_MIN_VOL_USD: f64 = 50_000.0; // 流動性フィルター（24h出来高）
const TOP_N: usize = 10; // 閾値未満でも毎ラウンド上位N件は記録（分布把握用）

const CSV_HEADER: &str = "timestamp,symbol,mark_px,oracle_px,basis_pct,\
funding_pct_h,funding_8h_pct,day_vol_usd,open_interest,direction,\
net_est_pct,above_threshold,error";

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

#[derive(Clone)]
struct Candidate {
    symbol: String,
    mark: f64,
    oracle: f64,
    basis_pct: f64,
    funding_pct_h: f64,
    day_vol_usd: f64,
    open_interest: f64,
    direction: &'static str,
    net_est_pct: f64,
}

async fn fetch_candidates(
    client: &reqwest::Client,
    roundtrip_cost_pct: f64,
    min_vol_usd: f64,
) -> Result<Vec<Candidate>, String> {
    let resp = client
        .post(HL_INFO_URL)
        .header("Content-Type", "application/json")
        .body(json!({"type": "metaAndAssetCtxs"}).to_string())
        .send()
        .await
        .map_err(|e| format!("request: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("http {}", resp.status()));
    }
    let text = resp.text().await.map_err(|e| format!("body: {e}"))?;
    let body: Value = serde_json::from_str(&text).map_err(|e| format!("json: {e}"))?;
    let universe = body[0]["universe"].as_array().ok_or("universe missing")?;
    let ctxs = body[1].as_array().ok_or("ctxs missing")?;

    let mut out = Vec::new();
    for (u, c) in universe.iter().zip(ctxs.iter()) {
        if u["isDelisted"].as_bool().unwrap_or(false) {
            continue;
        }
        let symbol = match u["name"].as_str() {
            Some(s) => s.to_string(),
            None => continue,
        };
        let (mark, oracle, funding) = match (
            parse_f64(&c["markPx"]),
            parse_f64(&c["oraclePx"]),
            parse_f64(&c["funding"]),
        ) {
            (Some(m), Some(o), Some(f)) if m > 0.0 && o > 0.0 => (m, o, f),
            _ => continue,
        };
        let day_vol_usd = parse_f64(&c["dayNtlVlm"]).unwrap_or(0.0);
        if day_vol_usd < min_vol_usd {
            continue;
        }
        let basis_pct = (mark / oracle - 1.0) * 100.0;
        let funding_pct_h = funding * 100.0;
        // 方向: Perp が割高(basis>0)なら Perpショート+現物ロング、funding>0 で受取。
        //       Perp が割安(basis<0)なら Perpロング+現物ショート、funding<0 で受取。
        // net_est は「乖離が全て収束し、funding を8時間分受け取る」楽観前提の上限値。
        let (direction, funding_gain_8h) = if basis_pct >= 0.0 {
            ("short_perp_long_spot", funding_pct_h * 8.0)
        } else {
            ("long_perp_short_spot", -funding_pct_h * 8.0)
        };
        let net_est_pct = basis_pct.abs() + funding_gain_8h - roundtrip_cost_pct;
        out.push(Candidate {
            symbol,
            mark,
            oracle,
            basis_pct,
            funding_pct_h,
            day_vol_usd,
            open_interest: parse_f64(&c["openInterest"]).unwrap_or(0.0),
            direction,
            net_est_pct,
        });
    }
    out.sort_by(|a, b| b.net_est_pct.partial_cmp(&a.net_est_pct).unwrap_or(std::cmp::Ordering::Equal));
    Ok(out)
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 2016); // 7日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let min_vol = env_f64("MIN_VOL_USD", DEFAULT_MIN_VOL_USD);
    let roundtrip_cost = env_f64("DEX_SWAP_PCT", DEFAULT_DEX_SWAP_PCT)
        + 2.0 * env_f64("PERP_TAKER_PCT", DEFAULT_PERP_TAKER_PCT)
        + env_f64("GAS_PCT", DEFAULT_GAS_PCT);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new().create(true).append(true).open(&path).expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!("exp-008 perp-spot-basis: rounds={rounds} interval={interval_sec}s threshold={threshold}% cost前提={roundtrip_cost:.3}% -> {path}");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("perp-spot-basis/0.1")
        .build()
        .expect("client");

    // 持続時間の追跡: symbol -> 閾値超えが続いている開始時刻
    let mut above_since: HashMap<String, u64> = HashMap::new();

    for round in 1..=rounds {
        let ts = now_unix();
        match fetch_candidates(&client, roundtrip_cost, min_vol).await {
            Ok(cands) => {
                let above: Vec<&Candidate> =
                    cands.iter().filter(|c| c.net_est_pct >= threshold).collect();
                // 記録対象: 閾値超え全件 + 上位TOP_N（重複なし）
                let mut seen = std::collections::HashSet::new();
                for c in above.iter().copied().chain(cands.iter().take(TOP_N)) {
                    if !seen.insert(c.symbol.clone()) {
                        continue;
                    }
                    let _ = writeln!(
                        file,
                        "{ts},{},{},{},{:.4},{:.5},{:.4},{:.0},{:.2},{},{:.4},{},",
                        c.symbol, c.mark, c.oracle, c.basis_pct, c.funding_pct_h,
                        c.funding_pct_h * 8.0, c.day_vol_usd, c.open_interest,
                        c.direction, c.net_est_pct,
                        if c.net_est_pct >= threshold { 1 } else { 0 }
                    );
                }
                // 持続追跡の更新
                let above_names: std::collections::HashSet<&str> =
                    above.iter().map(|c| c.symbol.as_str()).collect();
                above_since.retain(|k, _| above_names.contains(k.as_str()));
                for c in &above {
                    above_since.entry(c.symbol.clone()).or_insert(ts);
                }
                let sustained: Vec<String> = above_since
                    .iter()
                    .filter(|(_, &since)| ts.saturating_sub(since) >= 1800)
                    .map(|(k, since)| format!("{k}({}分)", (ts - since) / 60))
                    .collect();
                let top = cands.first().map(|c| {
                    format!("top {} net_est {:+.3}% basis {:+.3}% funding {:+.4}%/h",
                        c.symbol, c.net_est_pct, c.basis_pct, c.funding_pct_h)
                }).unwrap_or_else(|| "no candidates".into());
                println!("[{round}/{rounds}] ts={ts} 銘柄{} 閾値超え{}件 30分持続{:?} | {top}",
                    cands.len(), above.len(), sustained);
            }
            Err(e) => {
                // 失敗を空欄でなく error 列に残す（「緑なのにデータなし」防止）
                let err = e.replace(',', ";");
                let _ = writeln!(file, "{ts},,,,,,,,,,,,{err}");
                println!("[{round}/{rounds}] ts={ts} ERROR {e}");
            }
        }
        let _ = file.flush();
        if round < rounds {
            tokio::time::sleep(Duration::from_secs(interval_sec)).await;
        }
    }
    println!("done -> {path}");
}
