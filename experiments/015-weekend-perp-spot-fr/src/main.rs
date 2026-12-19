// 実験015: 週末 Perp vs 現物 FR 乖離モニター（型③時間外・週末ギャップ／型①派生）
// 2026-12-19 panel 進捗相談の新ネタ exp-015。
// 仮説: 週末は現物側の流動性・裁定参加者が薄くなり、Perp の価格乖離（ベーシス）と
// Funding Rate が平日より大きく歪む。歪みが60分以上持続するなら、
// Perpショート+現物ロングで乖離収束と funding 受取の両方を狙える可能性がある。
//
// Hyperliquid 公開API（鍵なし）metaAndAssetCtxs 1コールで全 Perp 銘柄の
// markPx / oraclePx（現物指数）/ funding（1時間ごと）を取得する。
// exp-008 との違い: (1) 週末窓（JST土00:00〜月00:00）だけを合格判定に数える
// (2) 流動性フィルターを 24h出来高 $500k 以上に引き上げ（薄い銘柄のノイズ除外）
// (3) 持続条件60分・エピソード数で数える (4) 平日行も記録し週末/平日の分布比較材料にする。
//
//   basis_pct            = (mark / oracle - 1) * 100（符号付き）
//   raw_spread_pct       = |basis_pct|（コスト・funding 控除前の乖離。併記義務）
//   price_spread_net_pct = raw_spread_pct - 往復コスト前提（funding 除外）
//   funding_est_pct      = 方向に合った funding 8時間分
//   roundtrip_net_pct    = price_spread_net_pct + funding_est_pct（判定値・往復net）
//   fr_excess_8h_pct     = funding_est_pct - 0.01（基準 funding 0.00125%/h×8 を超えた分）
//
// 合格（qualified）の定義: 週末 かつ short_perp_long_spot（現物ロングで取れる方向）
// かつ raw_spread_pct >= 0.25 かつ roundtrip_net_pct >= +0.40。
// raw 条件は「funding だけで膨らんだ候補」を合格にしないための歯止め
// （exp-008 funding 分離の教訓）。合格の形は qualified が60分以上持続する
// エピソードが2週末で2回以上。終了条件は乖離（raw_spread）>= +0.25% が
// 2週末で0回（解釈の留保は DESIGN.md。candidate_net 列で別解釈も集計可能）。
//
// source_type は全行 market_ref（oraclePx は現物指数であり執行可能な現物 quote
// ではない）。panel 改善（2026-12-19）により market_ref のみの候補は
// 「仮昇格（要再測）」であり、合格しても現物側の実価格確認なしに実弾判断へ進まない。
// 読み取り専用・dry-run。鍵・発注コードなし。
// 使い方: cargo run --release（ROUNDS / INTERVAL_SEC は環境変数で変更可。
//         既定 2016回 × 600秒 = 14日分で2週末を含む。動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HL_INFO_URL: &str = "https://api.hyperliquid.xyz/info";
const SOURCE_TYPE: &str = "market_ref";

// ---- 前提値（実測でなく前提。env で上書き可。exp-008 と比較可能に揃えた）----
// DEX Swap（現物側の入出合計前提）/ Perp Taker（入出で2回）/ ガス（$65想定に対する%）
const DEFAULT_DEX_SWAP_PCT: f64 = 0.30;
const DEFAULT_PERP_TAKER_PCT: f64 = 0.045; // Hyperliquid 基礎ティア想定、未確認
const DEFAULT_GAS_PCT: f64 = 0.15;
const DEFAULT_THRESHOLD_PCT: f64 = 0.40; // 合格の形: 往復net +0.40%以上
const DEFAULT_CANDIDATE_RAW_PCT: f64 = 0.25; // 候補・終了条件の乖離閾値
const DEFAULT_MIN_VOL_USD: f64 = 500_000.0; // 流動性フィルター（24h出来高、exp-008 の10倍）
const PERSIST_SEC: u64 = 3600; // 持続条件60分
const TOP_N: usize = 10; // 候補未満でも毎ラウンド上位N件は記録（平日/週末の分布比較用）
                         // Hyperliquid の基準 funding（interest component）。2026-12-19 実測で
                         // BTC/ETH/SOL 等メジャー全て +0.00125%/h だった。FR乖離はこれとの差で見る。
const FUNDING_BASELINE_PCT_H: f64 = 0.00125;

const CSV_HEADER: &str = "timestamp,dow_jst,hour_jst,is_weekend,symbol,mark_px,oracle_px,\
basis_pct,raw_spread_pct,funding_pct_h,funding_8h_pct,fr_excess_8h_pct,day_vol_usd,\
open_interest,direction,price_spread_net_pct,funding_est_pct,roundtrip_net_pct,\
candidate_raw,candidate_net,qualified,qualified_sustained_min,is_episode,source_type,error";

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

/// JST（UTC+9）の曜日（0=日曜..6=土曜）と時を返す。
/// 週末窓の定義は JST 土00:00〜月00:00。timestamp は unix のまま記録するので、
/// 集計側で UTC 週末など別の切り口にも再集計できる。
fn jst_dow_hour(ts: u64) -> (u64, u64) {
    let jst = ts + 9 * 3600;
    // 1970-01-01 は木曜。日曜=0 として木曜=4
    let dow = (jst / 86400 + 4) % 7;
    let hour = (jst % 86400) / 3600;
    (dow, hour)
}
fn is_weekend_jst(ts: u64) -> bool {
    matches!(jst_dow_hour(ts).0, 0 | 6)
}

#[derive(Clone)]
struct Candidate {
    symbol: String,
    mark: f64,
    oracle: f64,
    basis_pct: f64,
    raw_spread_pct: f64,
    funding_pct_h: f64,
    day_vol_usd: f64,
    open_interest: f64,
    direction: &'static str,
    price_spread_net_pct: f64,
    funding_est_pct: f64,
    roundtrip_net_pct: f64,
    fr_excess_8h_pct: f64,
}

/// (price_spread_net_pct, funding_est_pct, roundtrip_net_pct, fr_excess_8h_pct)
/// price_spread は funding を含めない。roundtrip は funding 8時間分込みの往復net。
fn net_components(
    basis_pct: f64,
    funding_pct_h: f64,
    roundtrip_cost_pct: f64,
) -> (f64, f64, f64, f64) {
    let price_spread_net_pct = basis_pct.abs() - roundtrip_cost_pct;
    let funding_est_pct = if basis_pct >= 0.0 {
        funding_pct_h * 8.0
    } else {
        -funding_pct_h * 8.0
    };
    let fr_excess_8h_pct = funding_est_pct - FUNDING_BASELINE_PCT_H * 8.0;
    (
        price_spread_net_pct,
        funding_est_pct,
        price_spread_net_pct + funding_est_pct,
        fr_excess_8h_pct,
    )
}

/// 合格判定: 週末 かつ 現物ロングで取れる方向 かつ 乖離そのものが候補水準以上
/// かつ 往復net（funding込み）が閾値以上。
fn is_qualified(
    is_weekend: bool,
    direction: &str,
    raw_spread_pct: f64,
    roundtrip_net_pct: f64,
    candidate_raw_pct: f64,
    threshold_pct: f64,
) -> bool {
    is_weekend
        && direction == "short_perp_long_spot"
        && raw_spread_pct >= candidate_raw_pct
        && roundtrip_net_pct >= threshold_pct
}

/// エピソード追跡: qualified が連続している銘柄の開始時刻を持ち、
/// PERSIST_SEC 以上続いた時点で1エピソードとして数える（行数でなくエピソード数）。
/// 取得失敗ラウンドや週末終了で qualified が途切れたら連続はリセットされる。
#[derive(Default)]
struct EpisodeTracker {
    since: HashMap<String, u64>,
    counted: HashSet<String>,
    total_episodes: u64,
}

impl EpisodeTracker {
    /// 今ラウンドの qualified 銘柄集合で更新し、このラウンドで新たに
    /// 60分持続を達成した銘柄名を返す。
    fn update(&mut self, ts: u64, qualified: &HashSet<String>) -> Vec<String> {
        self.since.retain(|k, _| qualified.contains(k));
        self.counted.retain(|k| qualified.contains(k));
        for name in qualified {
            self.since.entry(name.clone()).or_insert(ts);
        }
        let mut newly = Vec::new();
        for (name, &since) in &self.since {
            if ts.saturating_sub(since) >= PERSIST_SEC && !self.counted.contains(name) {
                newly.push(name.clone());
            }
        }
        for name in &newly {
            self.counted.insert(name.clone());
            self.total_episodes += 1;
        }
        newly.sort();
        newly
    }

    fn sustained_min(&self, ts: u64, symbol: &str) -> u64 {
        self.since
            .get(symbol)
            .map(|&since| ts.saturating_sub(since) / 60)
            .unwrap_or(0)
    }

    fn reset(&mut self) {
        self.since.clear();
        self.counted.clear();
    }
}

fn error_row(ts: u64, msg: &str) -> String {
    // ヘッダーと同じ列数にする（列ずれ防止）。error 以外は空欄。
    let cols = CSV_HEADER.split(',').count();
    let mut fields = vec![String::new(); cols];
    fields[0] = ts.to_string();
    fields[cols - 1] = msg.replace(',', ";");
    fields.join(",")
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
        //       Perp が割安(basis<0)なら Perpロング+現物ショート（個人には取れない方向。
        //       記録はするが qualified には数えない。方向別に数えること）
        let direction = if basis_pct >= 0.0 {
            "short_perp_long_spot"
        } else {
            "long_perp_short_spot"
        };
        let (price_spread_net_pct, funding_est_pct, roundtrip_net_pct, fr_excess_8h_pct) =
            net_components(basis_pct, funding_pct_h, roundtrip_cost_pct);
        out.push(Candidate {
            symbol,
            mark,
            oracle,
            basis_pct,
            raw_spread_pct: basis_pct.abs(),
            funding_pct_h,
            day_vol_usd,
            open_interest: parse_f64(&c["openInterest"]).unwrap_or(0.0),
            direction,
            price_spread_net_pct,
            funding_est_pct,
            roundtrip_net_pct,
            fr_excess_8h_pct,
        });
    }
    // 上位記録は判定値（往復net）順。候補行は別途全件記録する。
    out.sort_by(|a, b| {
        b.roundtrip_net_pct
            .partial_cmp(&a.roundtrip_net_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(out)
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 2016); // 14日 × 144回/日（600秒間隔）で2週末を含む
    let interval_sec = env_u64("INTERVAL_SEC", 600);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_raw = env_f64("CANDIDATE_RAW_PCT", DEFAULT_CANDIDATE_RAW_PCT);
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
    println!("exp-015 weekend-perp-spot-fr: rounds={rounds} interval={interval_sec}s threshold(往復net)={threshold}% candidate_raw={candidate_raw}% cost前提={roundtrip_cost:.3}% min_vol=${min_vol:.0} -> {path}");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("weekend-perp-spot-fr/0.1")
        .build()
        .expect("client");

    let mut tracker = EpisodeTracker::default();

    for round in 1..=rounds {
        let ts = now_unix();
        let (dow, hour) = jst_dow_hour(ts);
        let weekend = is_weekend_jst(ts);
        match fetch_candidates(&client, roundtrip_cost, min_vol).await {
            Ok(cands) => {
                let qualified_names: HashSet<String> = cands
                    .iter()
                    .filter(|c| {
                        is_qualified(
                            weekend,
                            c.direction,
                            c.raw_spread_pct,
                            c.roundtrip_net_pct,
                            candidate_raw,
                            threshold,
                        )
                    })
                    .map(|c| c.symbol.clone())
                    .collect();
                let newly_episodes = tracker.update(ts, &qualified_names);
                let episode_set: HashSet<&str> =
                    newly_episodes.iter().map(|s| s.as_str()).collect();

                // 記録対象: 候補（raw>=候補閾値、方向問わず）全件 + 上位TOP_N（重複なし）
                let mut seen = HashSet::new();
                let record = cands
                    .iter()
                    .filter(|c| c.raw_spread_pct >= candidate_raw)
                    .chain(cands.iter().take(TOP_N));
                for c in record {
                    if !seen.insert(c.symbol.clone()) {
                        continue;
                    }
                    let qualified = qualified_names.contains(&c.symbol);
                    let _ = writeln!(
                        file,
                        "{ts},{dow},{hour},{},{},{},{},{:.4},{:.4},{:.5},{:.4},{:.4},{:.0},{:.2},{},{:.4},{:.4},{:.4},{},{},{},{},{},{SOURCE_TYPE},",
                        if weekend { 1 } else { 0 },
                        c.symbol,
                        c.mark,
                        c.oracle,
                        c.basis_pct,
                        c.raw_spread_pct,
                        c.funding_pct_h,
                        c.funding_pct_h * 8.0,
                        c.fr_excess_8h_pct,
                        c.day_vol_usd,
                        c.open_interest,
                        c.direction,
                        c.price_spread_net_pct,
                        c.funding_est_pct,
                        c.roundtrip_net_pct,
                        if c.raw_spread_pct >= candidate_raw { 1 } else { 0 },
                        // candidate_net: 終了条件を「往復net>=0.25」と解釈した場合の集計用
                        if weekend
                            && c.direction == "short_perp_long_spot"
                            && c.roundtrip_net_pct >= candidate_raw
                        {
                            1
                        } else {
                            0
                        },
                        if qualified { 1 } else { 0 },
                        tracker.sustained_min(ts, &c.symbol),
                        if episode_set.contains(c.symbol.as_str()) { 1 } else { 0 },
                    );
                }
                let cand_count = cands
                    .iter()
                    .filter(|c| c.raw_spread_pct >= candidate_raw)
                    .count();
                let top = cands
                    .first()
                    .map(|c| {
                        format!(
                            "top {} roundtrip_net {:+.3}% raw {:.3}% basis {:+.3}% funding {:+.4}%/h {}",
                            c.symbol,
                            c.roundtrip_net_pct,
                            c.raw_spread_pct,
                            c.basis_pct,
                            c.funding_pct_h,
                            c.direction
                        )
                    })
                    .unwrap_or_else(|| "no candidates".into());
                println!(
                    "[{round}/{rounds}] ts={ts} dow_jst={dow} weekend={} 銘柄{} 候補raw>={}%:{}件 qualified:{}件 累積エピソード:{} | {top}",
                    if weekend { 1 } else { 0 },
                    cands.len(),
                    candidate_raw,
                    cand_count,
                    qualified_names.len(),
                    tracker.total_episodes
                );
                if !newly_episodes.is_empty() {
                    println!("  EPISODE 60分持続達成: {newly_episodes:?}（累積{}件、合格の形は2週末で2回以上）", tracker.total_episodes);
                }
            }
            Err(e) => {
                // 失敗を空欄でなく error 列に残す。連続性が確認できないため
                // エピソード追跡はリセットする（持続を水増ししない）。
                tracker.reset();
                let _ = writeln!(file, "{}", error_row(ts, &e));
                println!("[{round}/{rounds}] ts={ts} ERROR {e}");
            }
        }
        let _ = file.flush();
        if round < rounds {
            tokio::time::sleep(Duration::from_secs(interval_sec)).await;
        }
    }
    println!("done episodes={} -> {path}", tracker.total_episodes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekend_window_is_jst_sat_to_mon() {
        // 2026-12-19 19:54 JST（土）/ 2026-12-20 12:00 JST（日）は週末
        assert_eq!(jst_dow_hour(1797677640), (6, 19));
        assert!(is_weekend_jst(1797677640));
        assert_eq!(jst_dow_hour(1797735600), (0, 12));
        assert!(is_weekend_jst(1797735600));
        // 2026-12-21 00:00 JST（月）は週末でない（窓の終端）
        assert_eq!(jst_dow_hour(1797778800), (1, 0));
        assert!(!is_weekend_jst(1797778800));
    }

    #[test]
    fn net_components_separate_funding() {
        // 2026-12-19 週末実測 PURR 相当: basis +0.865%・funding +0.0624%/h・コスト0.54%
        let (price, funding, roundtrip, excess) = net_components(0.865, 0.0624, 0.54);
        assert!((price - 0.325).abs() < 1e-9, "price={price}");
        assert!((funding - 0.4992).abs() < 1e-9, "funding={funding}");
        assert!((roundtrip - 0.8242).abs() < 1e-9, "roundtrip={roundtrip}");
        // 基準 funding 0.01%/8h を引いた超過分
        assert!((excess - 0.4892).abs() < 1e-9, "excess={excess}");
        assert!(is_qualified(
            true,
            "short_perp_long_spot",
            0.865,
            roundtrip,
            0.25,
            0.40
        ));
    }

    #[test]
    fn funding_alone_does_not_qualify() {
        // basis +0.10%・funding +0.20%/h: roundtrip は +1.16% でも
        // 乖離そのものが候補水準（0.25%）未満なら合格にしない
        let (_price, _funding, roundtrip, _excess) = net_components(0.10, 0.20, 0.54);
        assert!(roundtrip >= 0.40);
        assert!(!is_qualified(
            true,
            "short_perp_long_spot",
            0.10,
            roundtrip,
            0.25,
            0.40
        ));
    }

    #[test]
    fn weekday_and_untakeable_direction_do_not_qualify() {
        // 平日は同じ数値でも qualified にならない（週末仮説の検証のため）
        assert!(!is_qualified(
            false,
            "short_perp_long_spot",
            0.865,
            0.8242,
            0.25,
            0.40
        ));
        // 現物ショートが要る方向は数えない
        assert!(!is_qualified(
            true,
            "long_perp_short_spot",
            0.865,
            0.8242,
            0.25,
            0.40
        ));
        // 往復net が閾値未満なら不合格（境界: ちょうど0.40は合格）
        assert!(!is_qualified(
            true,
            "short_perp_long_spot",
            0.60,
            0.3999,
            0.25,
            0.40
        ));
        assert!(is_qualified(
            true,
            "short_perp_long_spot",
            0.60,
            0.40,
            0.25,
            0.40
        ));
    }

    #[test]
    fn episode_counts_once_after_60min() {
        let mut tr = EpisodeTracker::default();
        let q: HashSet<String> = ["PURR".to_string()].into_iter().collect();
        let t0 = 1_797_677_640;
        assert!(tr.update(t0, &q).is_empty());
        assert!(tr.update(t0 + 3540, &q).is_empty()); // 59分ではまだ
        assert_eq!(tr.sustained_min(t0 + 3540, "PURR"), 59);
        assert_eq!(tr.update(t0 + 3600, &q), vec!["PURR".to_string()]);
        assert_eq!(tr.total_episodes, 1);
        // 続いていても二重に数えない
        assert!(tr.update(t0 + 7200, &q).is_empty());
        assert_eq!(tr.total_episodes, 1);
        // 途切れて再び60分続けば2件目
        assert!(tr.update(t0 + 7800, &HashSet::new()).is_empty());
        assert!(tr.update(t0 + 8400, &q).is_empty());
        assert_eq!(tr.update(t0 + 8400 + 3600, &q), vec!["PURR".to_string()]);
        assert_eq!(tr.total_episodes, 2);
    }

    #[test]
    fn csv_header_and_error_row_have_25_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 25);
        // panel 改善: raw_spread 併記・source_type 列
        assert!(CSV_HEADER.contains("raw_spread_pct"));
        assert!(CSV_HEADER.contains("source_type"));
        assert!(CSV_HEADER.contains("roundtrip_net_pct"));
        let row = error_row(123, "http 429");
        assert_eq!(row.split(',').count(), 25, "row={row}");
        assert!(row.starts_with("123,"));
        assert!(row.ends_with("http 429"));
    }
}
