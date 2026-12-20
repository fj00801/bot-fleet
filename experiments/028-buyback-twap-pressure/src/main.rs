// 実験028: バイバック TWAP 圧力（第5型 予測可能な大口フロー）
// プロトコルのバイバック（自社トークン買い戻し）は TWAP 等で機械的に
// 買い続けるため、買い圧力が価格に先行して観測できるのではないか、
// という仮説。既存4型（新規ローンチ/インセンティブ/時間外/ブリッジ）
// に入らないため第5型として明示する。誰が損をするか: 機械的な買い
// 圧力の前に売る側・板の反対側。
// 代理指標: Hyperliquid Perp の mark が oracle を上回る premium が
// 持続する状態を「買い圧力」とみなす。premium が閾値以上で10分持続
// したらシグナルエピソード開始（entry = その時点 mark）。60分後の
// mark で方向一致と forward net（手数料・滑り前提控除後）を確定する。
// 対象は BUYBACK_SYMBOLS（既定 HYPE）。バイバック実施の公式裏取りは
// 昇格前必須で、premium は買い圧力の代理指標にすぎない（需給一般でも
// 同じ形になる）。mark は執行可能価格ではないため source_type=
// market_ref、合格しても仮昇格（板 VWAP 再測が要る）。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 10080回 × 60秒 = 7日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HL_INFO_URL: &str = "https://api.hyperliquid.xyz/info";
const DEFAULT_THRESHOLD_PCT: f64 = 0.20; // 合格の形: forward net +0.20%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.10;
const DEFAULT_PREMIUM_PCT: f64 = 0.05; // mark/oracle premium のシグナル閾値
const DEFAULT_SUSTAIN_SEC: u64 = 600; // premium 持続10分でシグナル開始
const DEFAULT_HORIZON_SEC: u64 = 3600; // 60分後の mark で確定
const DEFAULT_FEE_PCT: f64 = 0.09; // 往復 taker 前提（0.045% × 2、要裏取り）
const DEFAULT_SLIP_PCT: f64 = 0.02; // 滑り前提

const CSV_HEADER: &str = "timestamp,symbol,mark_px,oracle_px,mid_px,premium_pct,\
raw_spread_pct,funding_pct_h,open_interest_usd,day_volume_usd,signal_active,\
episode_id,is_episode,entry_mark_px,forward_return_pct,direction_match,\
roundtrip_net_pct,candidate,qualified,source_type,error,warn";

fn env_u64(k: &str, d: u64) -> u64 {
    std::env::var(k)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(d)
}
fn env_f64(k: &str, d: f64) -> f64 {
    std::env::var(k)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(d)
}
fn env_str(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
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
fn cell(v: Option<f64>, prec: usize) -> String {
    v.map(|x| format!("{x:.prec$}")).unwrap_or_default()
}
fn esc(s: &str) -> String {
    s.replace(',', ";").replace('\n', " ")
}

// ---- 純粋計算（テスト対象） ----

/// premium: mark が oracle を何%上回るか（買い圧力の代理指標）
fn premium_pct(mark: f64, oracle: f64) -> f64 {
    (mark / oracle - 1.0) * 100.0
}
/// forward net（判定値）: entry→exit の変化率 − 手数料 − 滑り前提
fn forward_net_pct(entry: f64, exit: f64, fee_pct: f64, slip_pct: f64) -> f64 {
    (exit / entry - 1.0) * 100.0 - fee_pct - slip_pct
}
/// 方向一致: シグナル方向（ロング）と forward return の符号が一致するか
fn direction_match(entry: f64, exit: f64) -> bool {
    exit > entry
}
/// シグナル開始判定: premium 閾値超えが sustain_sec 以上持続したか
fn signal_started(above_since: Option<u64>, ts: u64, sustain_sec: u64) -> bool {
    above_since
        .map(|s| ts.saturating_sub(s) >= sustain_sec)
        .unwrap_or(false)
}

#[derive(Clone, Default)]
struct Ctx {
    mark: Option<f64>,
    oracle: Option<f64>,
    mid: Option<f64>,
    funding_pct_h: Option<f64>,
    oi_usd: Option<f64>,
    day_volume_usd: Option<f64>,
}

/// metaAndAssetCtxs 応答から対象銘柄の ctx を取り出す。
/// universe[i] と ctxs[i] が対応する（Hyperliquid Info API の仕様）。
fn parse_ctxs(body: &Value, symbols: &[String]) -> HashMap<String, Ctx> {
    let mut out = HashMap::new();
    let (Some(universe), Some(ctxs)) = (body[0]["universe"].as_array(), body[1].as_array()) else {
        return out;
    };
    for (i, meta) in universe.iter().enumerate() {
        let Some(name) = meta["name"].as_str() else {
            continue;
        };
        if !symbols.iter().any(|s| s == name) {
            continue;
        }
        let Some(c) = ctxs.get(i) else { continue };
        let mark = parse_f64(&c["markPx"]);
        out.insert(
            name.to_string(),
            Ctx {
                mark,
                oracle: parse_f64(&c["oraclePx"]),
                mid: parse_f64(&c["midPx"]),
                funding_pct_h: parse_f64(&c["funding"]).map(|f| f * 100.0),
                oi_usd: match (parse_f64(&c["openInterest"]), mark) {
                    (Some(oi), Some(m)) => Some(oi * m),
                    _ => None,
                },
                day_volume_usd: parse_f64(&c["dayNtlVlm"]),
            },
        );
    }
    out
}

async fn post_json(client: &reqwest::Client, url: &str, body: &Value) -> Result<Value, String> {
    // 403/429 は再試行せず即記録。他は最大3回。
    let mut last = String::new();
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2 * attempt)).await;
        }
        match client.post(url).json(body).send().await {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.map_err(|e| format!("body: {e}"))?;
                return serde_json::from_str(&text).map_err(|e| format!("json: {e}"));
            }
            Ok(resp) => {
                let s = resp.status();
                last = format!("http {s}");
                if s.as_u16() == 403 || s.as_u16() == 429 {
                    return Err(last);
                }
            }
            Err(e) => last = format!("request: {e}"),
        }
    }
    Err(last)
}

#[derive(Default)]
struct SymbolState {
    above_since: Option<u64>,
    // 進行中エピソード: (episode_id, entry_ts, entry_mark)
    open_episode: Option<(u64, u64, f64)>,
    resolved: u64,
    direction_hits: u64,
    qualified_eps: u64,
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 10080); // 7日 × 1440回/日
    let interval_sec = env_u64("INTERVAL_SEC", 60);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let premium_threshold = env_f64("PREMIUM_PCT", DEFAULT_PREMIUM_PCT);
    let sustain_sec = env_u64("SUSTAIN_SEC", DEFAULT_SUSTAIN_SEC);
    let horizon_sec = env_u64("HORIZON_SEC", DEFAULT_HORIZON_SEC);
    let fee_pct = env_f64("FEE_PCT", DEFAULT_FEE_PCT);
    let slip_pct = env_f64("SLIP_PCT", DEFAULT_SLIP_PCT);
    let symbols: Vec<String> = env_str("BUYBACK_SYMBOLS", "HYPE")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let trip = env_u64("HL_429_TRIP", 3).max(1);
    let cooldown = env_u64("HL_COOLDOWN_ROUNDS", 10);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-028 buyback-twap-pressure: rounds={rounds} interval={interval_sec}s \
         symbols={symbols:?} premium>={premium_threshold}% sustain={sustain_sec}s \
         horizon={horizon_sec}s threshold={threshold}% -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("buyback-twap-pressure/0.1")
        .build()
        .expect("client");
    let info_url = env_str("HL_INFO_URL", HL_INFO_URL);
    let mut states: HashMap<String, SymbolState> = HashMap::new();
    let mut next_episode_id: u64 = 0;
    // API 全体のサーキットブレーカー（単一ソースのため全体で1つ）
    let mut consecutive_429: u64 = 0;
    let mut skip_until_round: u64 = 0;

    for round in 1..=rounds {
        let ts = now_unix();
        let warn = "premium is buy-pressure proxy; verify buyback program; mark is not executable";
        let mut errors = 0usize;
        let mut skipped = 0usize;

        // 取得（skipped 中は叩かない）
        let (ctxs, fetch_err): (HashMap<String, Ctx>, String) =
            if round < skip_until_round {
                (HashMap::new(),
             format!("skipped: hyperliquid circuit open (429; probe at round {skip_until_round})"))
            } else {
                match post_json(
                    &client,
                    &info_url,
                    &serde_json::json!({"type": "metaAndAssetCtxs"}),
                )
                .await
                {
                    Ok(body) => {
                        consecutive_429 = 0;
                        (parse_ctxs(&body, &symbols), String::new())
                    }
                    Err(e) => {
                        if e.contains("429") {
                            consecutive_429 += 1;
                            if consecutive_429 >= trip {
                                skip_until_round = round + cooldown;
                                consecutive_429 = trip.saturating_sub(1);
                            }
                        } else {
                            consecutive_429 = 0;
                        }
                        (HashMap::new(), e)
                    }
                }
            };

        for symbol in &symbols {
            let st = states.entry(symbol.clone()).or_default();
            let ctx = ctxs.get(symbol);
            let (mark, oracle) = (ctx.and_then(|c| c.mark), ctx.and_then(|c| c.oracle));
            let premium = match (mark, oracle) {
                (Some(m), Some(o)) if o > 0.0 => Some(premium_pct(m, o)),
                _ => None,
            };

            // premium 持続の追跡。取得失敗・閾値割れで持続は切れる（保守的）
            match premium {
                Some(p) if p >= premium_threshold => {
                    if st.above_since.is_none() {
                        st.above_since = Some(ts);
                    }
                }
                _ => st.above_since = None,
            }

            let mut is_episode = false;
            let mut episode_id: Option<u64> = None;
            let mut entry_mark: Option<f64> = None;
            let mut forward_return: Option<f64> = None;
            let mut dir_match: Option<bool> = None;
            let mut net: Option<f64> = None;
            let mut error = String::new();

            if fetch_err.starts_with("skipped:") {
                skipped += 1;
                error = fetch_err.clone();
            } else if !fetch_err.is_empty() {
                errors += 1;
                error = format!("hyperliquid: {fetch_err}");
            } else if ctx.is_none() {
                errors += 1;
                error = "symbol not in universe".into();
            } else if premium.is_none() {
                errors += 1;
                error = "mark/oracle missing".into();
            }

            // エピソード確定: horizon 経過後の最初の取得成功行で確定する
            if let (Some((id, entry_ts, entry)), Some(m)) = (st.open_episode, mark) {
                episode_id = Some(id);
                entry_mark = Some(entry);
                if ts.saturating_sub(entry_ts) >= horizon_sec && error.is_empty() {
                    forward_return = Some((m / entry - 1.0) * 100.0);
                    dir_match = Some(direction_match(entry, m));
                    net = Some(forward_net_pct(entry, m, fee_pct, slip_pct));
                    st.resolved += 1;
                    if dir_match == Some(true) {
                        st.direction_hits += 1;
                    }
                    if net.map(|n| n >= threshold).unwrap_or(false) {
                        st.qualified_eps += 1;
                    }
                    st.open_episode = None;
                }
            }
            // シグナル開始: 進行中エピソードが無く、premium が持続したとき
            if st.open_episode.is_none()
                && error.is_empty()
                && signal_started(st.above_since, ts, sustain_sec)
            {
                if let Some(m) = mark {
                    next_episode_id += 1;
                    st.open_episode = Some((next_episode_id, ts, m));
                    is_episode = true;
                    episode_id = Some(next_episode_id);
                    entry_mark = Some(m);
                }
            }

            let signal_active = st.open_episode.is_some();
            let cand = net.map(|n| n >= candidate_pct).unwrap_or(false);
            let qual = net.map(|n| n >= threshold).unwrap_or(false);
            let _ =
                writeln!(
                file,
                "{ts},{symbol},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},market_ref,{},{}",
                cell(mark, 6), cell(oracle, 6), cell(ctx.and_then(|c| c.mid), 6),
                cell(premium, 4),
                // raw_spread_pct: コスト控除前の premium そのもの（併記義務）
                cell(premium, 4),
                cell(ctx.and_then(|c| c.funding_pct_h), 6),
                cell(ctx.and_then(|c| c.oi_usd), 2),
                cell(ctx.and_then(|c| c.day_volume_usd), 2),
                signal_active as u8,
                episode_id.map(|i| i.to_string()).unwrap_or_default(),
                is_episode as u8,
                cell(entry_mark, 6),
                cell(forward_return, 4),
                dir_match.map(|b| (b as u8).to_string()).unwrap_or_default(),
                cell(net, 4),
                cand as u8, qual as u8,
                esc(&error), esc(warn),
            );
        }

        // 集計サマリ（方向一致率・qualified エピソード数）をログに出す
        let summary: Vec<String> = symbols
            .iter()
            .map(|s| {
                let st = &states[s];
                let rate = if st.resolved > 0 {
                    format!(
                        "{:.0}%",
                        st.direction_hits as f64 / st.resolved as f64 * 100.0
                    )
                } else {
                    "-".into()
                };
                format!(
                    "{s} resolved={} dir_match={rate} qualified_eps={}",
                    st.resolved, st.qualified_eps
                )
            })
            .collect();
        println!(
            "[{round}/{rounds}] ts={ts} errors={errors} skipped={skipped} | {}",
            summary.join(" / ")
        );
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
    fn premium_and_forward_net() {
        assert!((premium_pct(100.05, 100.0) - 0.05).abs() < 1e-9);
        assert!(premium_pct(99.9, 100.0) < 0.0);
        // entry100 -> exit100.35: +0.35% − 手数料0.09 − 滑り0.02 = +0.24%
        let n = forward_net_pct(100.0, 100.35, DEFAULT_FEE_PCT, DEFAULT_SLIP_PCT);
        assert!((n - 0.24).abs() < 1e-9 && n >= DEFAULT_THRESHOLD_PCT);
        // 方向は合っても net が閾値に届かないケース
        let thin = forward_net_pct(100.0, 100.15, DEFAULT_FEE_PCT, DEFAULT_SLIP_PCT);
        assert!(direction_match(100.0, 100.15) && thin < DEFAULT_THRESHOLD_PCT);
        assert!(!direction_match(100.0, 99.9));
    }

    #[test]
    fn signal_needs_sustain() {
        assert!(!signal_started(None, 10_000, 600));
        assert!(!signal_started(Some(10_000), 10_599, 600));
        assert!(signal_started(Some(10_000), 10_600, 600));
    }

    #[test]
    fn parse_ctxs_sample() {
        // metaAndAssetCtxs の形（universe[i] と ctxs[i] が対応）
        let body: Value = serde_json::json!([
            {"universe": [{"name": "BTC"}, {"name": "HYPE"}]},
            [
                {"markPx": "97000.0", "oraclePx": "96990.0", "midPx": "97001.0",
                 "funding": "0.0000125", "openInterest": "100.0", "dayNtlVlm": "1000000.0"},
                {"markPx": "25.10", "oraclePx": "25.08", "midPx": "25.09",
                 "funding": "0.00002", "openInterest": "1000000.0", "dayNtlVlm": "50000000.0"}
            ]
        ]);
        let ctxs = parse_ctxs(&body, &["HYPE".to_string()]);
        assert_eq!(ctxs.len(), 1);
        let hype = &ctxs["HYPE"];
        assert_eq!(hype.mark, Some(25.10));
        assert!((premium_pct(hype.mark.unwrap(), hype.oracle.unwrap()) - 0.0797).abs() < 0.001);
        assert_eq!(hype.oi_usd, Some(25_100_000.0));
        // 対象外銘柄・壊れた応答は空（0で埋めない）
        assert!(parse_ctxs(&body, &["DOGE".to_string()]).is_empty());
        assert!(parse_ctxs(&serde_json::json!({}), &["HYPE".to_string()]).is_empty());
    }

    #[test]
    fn csv_header_has_mandatory_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 22);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
            "direction_match",
            "candidate",
            "qualified",
            "is_episode",
            "source_type",
            "error",
            "warn",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
    }
}
