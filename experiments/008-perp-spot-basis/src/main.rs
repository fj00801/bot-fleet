// 実験008: Perp vs 現物乖離（ベーシス）＋ Funding Rate モニター
// Hyperliquid 公開API（鍵なし）metaAndAssetCtxs 1コールで全 Perp 銘柄の
// markPx / oraclePx（現物指数）/ funding（1時間ごと）を取得し、
//   basis_pct = (mark / oracle - 1) * 100
//   price_spread_net_pct = |basis_pct| - 往復手数料前提（funding 除外）
//   funding_est_pct      = 方向に合った funding 8時間分
//   net_est_pct          = price_spread_net_pct + funding_est_pct（比較用の楽観上限）
// を計算して、候補（price_spread_net 上位・閾値超え）を CSV に記録する。
// 2026-12-19 panel 結論: funding 分離が最優先。合格判定（above_threshold）は
// funding を含めず price_spread_net_pct >= +0.40% かつ
// short_perp_long_spot 方向のみ（現物ショートが要る方向は取れないため除外）。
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
const DEFAULT_THRESHOLD_PCT: f64 = 0.40; // 合格の形: funding除外 net +0.40%以上（2026-12-19 panel）
const DEFAULT_MIN_VOL_USD: f64 = 50_000.0; // 流動性フィルター（24h出来高）
const TOP_N: usize = 10; // 閾値未満でも毎ラウンド上位N件は記録（分布把握用）

// funding_8h_pct は生の funding×8（符号そのまま）、funding_est_pct は
// 方向に合わせた受取見込み（long_perp 方向では符号反転）。混同しないこと。
const CSV_HEADER: &str = "timestamp,symbol,mark_px,oracle_px,basis_pct,\
funding_pct_h,funding_8h_pct,day_vol_usd,open_interest,direction,\
price_spread_net_pct,funding_est_pct,net_est_pct,above_threshold,error";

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
    price_spread_net_pct: f64,
    funding_est_pct: f64,
    net_est_pct: f64,
}

/// (price_spread_net_pct, funding_est_pct, net_est_pct) を返す。
/// price_spread は funding を含めない価格乖離のみの手数料後 net。
fn net_components(basis_pct: f64, funding_pct_h: f64, roundtrip_cost_pct: f64) -> (f64, f64, f64) {
    let price_spread_net_pct = basis_pct.abs() - roundtrip_cost_pct;
    let funding_est_pct = if basis_pct >= 0.0 {
        funding_pct_h * 8.0
    } else {
        -funding_pct_h * 8.0
    };
    (
        price_spread_net_pct,
        funding_est_pct,
        price_spread_net_pct + funding_est_pct,
    )
}

/// 合格判定（2026-12-19 panel）: funding 除外 net が閾値以上、かつ
/// 現物ロングで取れる short_perp_long_spot 方向のみ。
fn is_above_threshold(direction: &str, price_spread_net_pct: f64, threshold: f64) -> bool {
    direction == "short_perp_long_spot" && price_spread_net_pct >= threshold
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
        // net_est は「乖離が全て収束し、funding を8時間分受け取る」楽観前提の上限値で、
        // 比較用に残す。判定は funding 除外の price_spread_net_pct で行う。
        let direction = if basis_pct >= 0.0 {
            "short_perp_long_spot"
        } else {
            "long_perp_short_spot"
        };
        let (price_spread_net_pct, funding_est_pct, net_est_pct) =
            net_components(basis_pct, funding_pct_h, roundtrip_cost_pct);
        out.push(Candidate {
            symbol,
            mark,
            oracle,
            basis_pct,
            funding_pct_h,
            day_vol_usd,
            open_interest: parse_f64(&c["openInterest"]).unwrap_or(0.0),
            direction,
            price_spread_net_pct,
            funding_est_pct,
            net_est_pct,
        });
    }
    // 上位記録も判定基準（funding 除外 net）に合わせる。funding 込みの
    // net_est 上位を拾うと、funding だけで膨らんだ銘柄が分布を歪めるため。
    out.sort_by(|a, b| {
        b.price_spread_net_pct
            .partial_cmp(&a.price_spread_net_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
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
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!("exp-008 perp-spot-basis: rounds={rounds} interval={interval_sec}s threshold(funding除外)={threshold}% cost前提={roundtrip_cost:.3}% -> {path}");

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
                let above: Vec<&Candidate> = cands
                    .iter()
                    .filter(|c| is_above_threshold(c.direction, c.price_spread_net_pct, threshold))
                    .collect();
                // 記録対象: 閾値超え全件 + 上位TOP_N（重複なし）
                let mut seen = std::collections::HashSet::new();
                for c in above.iter().copied().chain(cands.iter().take(TOP_N)) {
                    if !seen.insert(c.symbol.clone()) {
                        continue;
                    }
                    let _ = writeln!(
                        file,
                        "{ts},{},{},{},{:.4},{:.5},{:.4},{:.0},{:.2},{},{:.4},{:.4},{:.4},{},",
                        c.symbol,
                        c.mark,
                        c.oracle,
                        c.basis_pct,
                        c.funding_pct_h,
                        c.funding_pct_h * 8.0,
                        c.day_vol_usd,
                        c.open_interest,
                        c.direction,
                        c.price_spread_net_pct,
                        c.funding_est_pct,
                        c.net_est_pct,
                        if is_above_threshold(c.direction, c.price_spread_net_pct, threshold) {
                            1
                        } else {
                            0
                        }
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
                let top = cands
                    .first()
                    .map(|c| {
                        format!(
                            "top {} price_spread_net {:+.3}% funding_est {:+.3}% net_est {:+.3}% basis {:+.3}% funding {:+.4}%/h {}",
                            c.symbol,
                            c.price_spread_net_pct,
                            c.funding_est_pct,
                            c.net_est_pct,
                            c.basis_pct,
                            c.funding_pct_h,
                            c.direction
                        )
                    })
                    .unwrap_or_else(|| "no candidates".into());
                println!(
                    "[{round}/{rounds}] ts={ts} 銘柄{} 閾値超え{}件 30分持続{:?} | {top}",
                    cands.len(),
                    above.len(),
                    sustained
                );
            }
            Err(e) => {
                // 失敗を空欄でなく error 列に残す（「緑なのにデータなし」防止）
                let err = e.replace(',', ";");
                let _ = writeln!(file, "{ts},,,,,,,,,,,,,,{err}");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn funding_is_separated_from_price_spread() {
        // basis +0.95%・コスト前提 0.54%・funding -0.10%/h（支払い方向）:
        // price_spread は +0.41% で合格帯、funding_est は -0.80%、net_est は -0.39%
        let (price, funding, net) = net_components(0.95, -0.10, 0.54);
        assert!((price - 0.41).abs() < 1e-9, "price={price}");
        assert!((funding - (-0.80)).abs() < 1e-9, "funding={funding}");
        assert!((net - (-0.39)).abs() < 1e-9, "net={net}");
        assert!(is_above_threshold("short_perp_long_spot", price, 0.40));
    }

    #[test]
    fn funding_alone_does_not_pass() {
        // basis +0.80%・funding +0.20%/h: net_est は +1.86% でも
        // funding 除外では +0.26% で不合格（旧判定との違い）
        let (price, funding, net) = net_components(0.80, 0.20, 0.54);
        assert!((price - 0.26).abs() < 1e-9);
        assert!((funding - 1.60).abs() < 1e-9);
        assert!((net - 1.86).abs() < 1e-9);
        assert!(!is_above_threshold("short_perp_long_spot", price, 0.40));
    }

    #[test]
    fn long_perp_direction_never_passes() {
        // basis -2.00%・funding -0.10%/h: price_spread +1.46% でも
        // 現物ショートが要る方向は合格に数えない。funding_est は符号反転して +0.80%
        let (price, funding, _net) = net_components(-2.00, -0.10, 0.54);
        assert!((price - 1.46).abs() < 1e-9);
        assert!((funding - 0.80).abs() < 1e-9);
        assert!(!is_above_threshold("long_perp_short_spot", price, 0.40));
    }

    #[test]
    fn csv_header_has_15_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 15);
        assert!(CSV_HEADER.contains("price_spread_net_pct"));
        assert!(CSV_HEADER.contains("funding_est_pct"));
        // エラー行フォーマットの列数も15
        let row = format!("{},,,,,,,,,,,,,,{}", 123, "http 429");
        assert_eq!(row.split(',').count(), 15, "row={row}");
    }
}
