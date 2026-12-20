// 実験029: 予測市場 決着収束（settlement convergence）
// 決着がほぼ確定した予測市場では、勝ち側トークンが $1 償還に対して
// 割引で残ることがある（決着待ち・異議申立期間の拘束と、僅かな
// 覆りリスクの対価）。誰が損をするか: 決着前に資金を回収したい売り手。
// 測定: Polymarket Gamma API（鍵なし）で終了間近（48時間以内）または
// 終了直後で未クローズの市場を探し、outcomePrices が 0.95 以上の側に
// ついて CLOB 板（鍵なし）の最良 ask を取り、$1 償還への収束 net を測る。
//   raw_spread_pct    = (1/ask − 1) × 100（$1償還前提の粗利、併記義務）
//   roundtrip_net_pct = 期待値 net = (outcome_price/ask − 1) × 100
//                       − 手数料前提 − ガス% − 追加リスク控除前提
//                       （$1前提のままだと 0.95 の市場で自明に合格する
//                       ため、覆り確率を outcome_price で織り込む）
// 判定は source_type=market_ref（Gamma の outcomePrices を「ほぼ確定」
// の根拠にするため）で、合格しても仮昇格。実決着結果との照合と
// 手数料表の裏取りが要る。
// ⚠️ 日本制限注記: Polymarket は日本居住者への提供が制限されている
// 可能性がある。本実験は公開データの観測のみ（dry-run）で、実弾の
// 前提にしない。昇格判定では規約・法務面の確認を必須条件とする。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 2016回 × 300秒 = 7日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GAMMA_BASE: &str = "https://gamma-api.polymarket.com";
const CLOB_BASE: &str = "https://clob.polymarket.com";
const TRADE_USD: f64 = 65.0;
const DEFAULT_THRESHOLD_PCT: f64 = 0.25; // 合格の形: 収束 net +0.25%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.10;
const DEFAULT_MIN_OUTCOME_PRICE: f64 = 0.95; // 「ほぼ確定」とみなす下限
const DEFAULT_MAX_ASK: f64 = 0.999;
const DEFAULT_MIN_ASK: f64 = 0.90; // sanity: これ未満は覆りリスクが別物
const DEFAULT_MIN_LIQUIDITY_USD: f64 = 1000.0;
const DEFAULT_END_WITHIN_H: f64 = 48.0; // 終了まで48時間以内
const DEFAULT_ENDED_GRACE_H: f64 = 0.0; // 終了後は板が空になる実測（2026-12-20）のため対象外
const DEFAULT_MIN_HOURS_TO_END: f64 = 1.0; // 終了1時間未満は板が細るため対象外
const DEFAULT_FEE_PCT: f64 = 0.10; // 手数料前提（市場別 feeSchedule 要裏取り）
const DEFAULT_GAS_USD: f64 = 0.02;
const DEFAULT_RISK_HAIRCUT_PCT: f64 = 0.05; // 追加リスク控除前提（覆り確率分は別途織り込み）
const DEFAULT_MAX_TARGETS: usize = 10;
const EPISODE_GAP_SEC: u64 = 3600;

const CSV_HEADER: &str = "timestamp,market_id,slug,question,outcome,outcome_price,\
end_ts,hours_to_end,liquidity_usd,volume24h_usd,best_ask,ask_size_usd,\
raw_spread_pct,fee_pct,gas_pct,risk_haircut_pct,roundtrip_net_pct,candidate,\
qualified,is_episode,episode_id,source_type,error,warn";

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
    s.replace(',', ";")
        .replace('\n', " ")
        .chars()
        .take(120)
        .collect()
}

// ---- 純粋計算（テスト対象） ----

/// raw_spread: ask で買って $1 償還された場合の粗利%
fn raw_spread_pct(ask: f64) -> f64 {
    (1.0 / ask - 1.0) * 100.0
}
/// 収束 net（判定値）: raw − 手数料前提 − ガス% − リスク控除
fn implied_risk_haircut_pct(ask: f64, outcome_price: f64) -> f64 {
    (1.0 - outcome_price) / ask * 100.0
}
/// 収束 net（判定値）: 期待値ベース。
/// = raw_spread − 覆りリスク控除 − 手数料前提 − ガス% − 追加控除前提
fn settlement_net_pct(
    ask: f64,
    outcome_price: f64,
    fee_pct: f64,
    gas_usd: f64,
    extra_haircut_pct: f64,
) -> f64 {
    raw_spread_pct(ask)
        - implied_risk_haircut_pct(ask, outcome_price)
        - fee_pct
        - gas_usd / TRADE_USD * 100.0
        - extra_haircut_pct
}
/// ISO8601（例 2026-12-21T12:00:00Z / +00:00 付き）を unix 秒へ。
/// chrono を入れないための最小実装（UTC 前提、オフセットは無視せず補正）。
fn parse_iso8601(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    // days from civil（Howard Hinnant のアルゴリズム）
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut ts = days * 86400 + h * 3600 + mi * 60 + sec;
    // 末尾オフセット ±HH:MM の補正（Z は補正なし）
    if let Some(pos) = s[19..].find(['+', '-']) {
        let off = &s[19 + pos..];
        if off.len() >= 6 {
            let sign = if off.starts_with('+') { 1 } else { -1 };
            let oh: i64 = off.get(1..3)?.parse().ok()?;
            let om: i64 = off.get(4..6)?.parse().ok()?;
            ts -= sign * (oh * 3600 + om * 60);
        }
    }
    Some(ts)
}
/// unix 秒を ISO8601 UTC 文字列へ（Gamma の end_date_min/max 用）
fn format_iso8601(ts: i64) -> String {
    let days = ts.div_euclid(86400);
    let secs = ts.rem_euclid(86400);
    // civil from days（Howard Hinnant のアルゴリズム）
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}
/// Gamma の JSON 文字列フィールド（outcomePrices / clobTokenIds / outcomes）を
/// 文字列配列として読む。配列そのままの場合も受ける。
fn parse_string_array(v: &Value) -> Vec<String> {
    if let Some(s) = v.as_str() {
        if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(s) {
            return a
                .iter()
                .filter_map(|x| x.as_str().map(|t| t.to_string()))
                .collect();
        }
        return Vec::new();
    }
    if let Some(a) = v.as_array() {
        return a
            .iter()
            .filter_map(|x| x.as_str().map(|t| t.to_string()))
            .collect();
    }
    Vec::new()
}
/// CLOB 板から最良 ask（最小価格）とその USD サイズを取る
fn best_ask(book: &Value) -> Option<(f64, f64)> {
    let asks = book["asks"].as_array()?;
    let mut best: Option<(f64, f64)> = None;
    for a in asks {
        let (Some(price), Some(size)) = (parse_f64(&a["price"]), parse_f64(&a["size"])) else {
            continue;
        };
        if price <= 0.0 || price >= 1.0 {
            continue;
        }
        if best.map(|(bp, _)| price < bp).unwrap_or(true) {
            best = Some((price, price * size));
        }
    }
    best
}

#[derive(Default)]
struct Episodes {
    active: HashMap<String, (u64, u64)>,
    next_id: u64,
}
impl Episodes {
    fn update(&mut self, key: &str, qualified: bool, ts: u64) -> (bool, Option<u64>) {
        if !qualified {
            return (false, None);
        }
        if let Some(&(id, last)) = self.active.get(key) {
            if ts.saturating_sub(last) <= EPISODE_GAP_SEC {
                self.active.insert(key.to_string(), (id, ts));
                return (false, Some(id));
            }
        }
        self.next_id += 1;
        let id = self.next_id;
        self.active.insert(key.to_string(), (id, ts));
        (true, Some(id))
    }
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2 * attempt)).await;
        }
        match client
            .get(url)
            .header("Accept", "application/json")
            .send()
            .await
        {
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

struct Target {
    market_id: String,
    slug: String,
    question: String,
    outcome: String,
    outcome_price: f64,
    end_ts: i64,
    liquidity_usd: Option<f64>,
    volume24h_usd: Option<f64>,
    token_id: String,
}

/// Gamma 市場一覧から決着収束の対象を抽出する（判定前に固定したフィルター）。
/// 戻り値は (対象, フィルターで落ちた件数)。取得失敗は呼び出し側で error 行。
fn extract_targets(
    markets: &Value,
    ts: u64,
    min_outcome_price: f64,
    min_liquidity: f64,
    end_within_h: f64,
    ended_grace_h: f64,
) -> Vec<Target> {
    let mut out = Vec::new();
    let Some(arr) = markets.as_array() else {
        return out;
    };
    for m in arr {
        if m["closed"].as_bool() == Some(true) || m["active"].as_bool() == Some(false) {
            continue;
        }
        let Some(end_ts) = m["endDate"].as_str().and_then(parse_iso8601) else {
            continue;
        };
        let hours_to_end = (end_ts - ts as i64) as f64 / 3600.0;
        if hours_to_end > end_within_h
            || hours_to_end < DEFAULT_MIN_HOURS_TO_END.max(-ended_grace_h)
        {
            continue;
        }
        let liquidity = parse_f64(&m["liquidityNum"]).or_else(|| parse_f64(&m["liquidity"]));
        if liquidity.map(|l| l < min_liquidity).unwrap_or(true) {
            continue;
        }
        let prices: Vec<f64> = parse_string_array(&m["outcomePrices"])
            .iter()
            .filter_map(|s| s.parse().ok())
            .collect();
        let outcomes = parse_string_array(&m["outcomes"]);
        let token_ids = parse_string_array(&m["clobTokenIds"]);
        // ほぼ確定した側（outcomePrice 最大かつ閾値以上）だけを対象にする
        let Some((idx, &price)) = prices
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
        else {
            continue;
        };
        if price < min_outcome_price {
            continue;
        }
        let Some(token_id) = token_ids.get(idx) else {
            continue;
        };
        out.push(Target {
            market_id: m["id"]
                .as_str()
                .map(|s| s.to_string())
                .or_else(|| m["id"].as_u64().map(|n| n.to_string()))
                .unwrap_or_default(),
            slug: m["slug"].as_str().unwrap_or_default().to_string(),
            question: m["question"].as_str().unwrap_or_default().to_string(),
            outcome: outcomes
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("idx{idx}")),
            outcome_price: price,
            end_ts,
            liquidity_usd: liquidity,
            volume24h_usd: parse_f64(&m["volume24hr"]),
            token_id: token_id.clone(),
        });
    }
    // 終了時刻が現在に近い順（過去の決着待ちで枠を埋めない）
    out.sort_by_key(|t| (t.end_ts - ts as i64).abs());
    out
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 2016); // 7日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let min_outcome_price = env_f64("MIN_OUTCOME_PRICE", DEFAULT_MIN_OUTCOME_PRICE);
    let min_liquidity = env_f64("MIN_LIQUIDITY_USD", DEFAULT_MIN_LIQUIDITY_USD);
    let fee_pct = env_f64("FEE_PCT", DEFAULT_FEE_PCT);
    let gas_usd = env_f64("GAS_USD", DEFAULT_GAS_USD);
    let haircut = env_f64("RISK_HAIRCUT_PCT", DEFAULT_RISK_HAIRCUT_PCT);
    let max_targets = env_u64("MAX_TARGETS", DEFAULT_MAX_TARGETS as u64) as usize;
    let call_interval_ms = env_u64("CALL_INTERVAL_MS", 500);
    let trip = env_u64("POLY_429_TRIP", 3).max(1);
    let cooldown = env_u64("POLY_COOLDOWN_ROUNDS", 6);
    let gas_pct = gas_usd / TRADE_USD * 100.0;

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-029 prediction-market-settlement: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% min_outcome_price={min_outcome_price} -> {path}"
    );
    println!("⚠️ 日本制限注記: Polymarket は日本居住者への提供制限の可能性あり。観測のみ・実弾前提にしない");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("prediction-market-settlement/0.1")
        .build()
        .expect("client");
    let gamma_base = env_str("GAMMA_BASE_URL", GAMMA_BASE);
    let clob_base = env_str("CLOB_BASE_URL", CLOB_BASE);
    let mut episodes = Episodes::default();
    let mut consecutive_429: u64 = 0;
    let mut skip_until_round: u64 = 0;

    for round in 1..=rounds {
        let ts = now_unix();
        let warn = "market_ref provisional; fee assumed; JP restriction check required before any promotion";
        let mut errors = 0usize;
        let mut best = String::new();
        let mut best_net = f64::MIN;

        // heartbeat / error 行（対象0件・取得失敗を「候補なし」と混ぜない）
        macro_rules! status_row {
            ($error:expr) => {{
                let _ = writeln!(
                    file,
                    "{ts},,,,,,,,,,,,,{fee_pct:.4},{gas_pct:.4},{haircut:.4},,0,0,0,,market_ref,{},{}",
                    esc($error), esc(warn)
                );
            }};
        }

        if round < skip_until_round {
            status_row!(&format!(
                "skipped: polymarket circuit open (429; probe at round {skip_until_round})"
            ));
            println!("[{round}/{rounds}] ts={ts} skipped (circuit open)");
            let _ = file.flush();
            if round < rounds {
                tokio::time::sleep(Duration::from_secs(interval_sec)).await;
            }
            continue;
        }

        // endDate 昇順の先頭200件は過去の市場で埋まるため、期間で絞って
        // 最大1000件までページングする（300秒間隔なら負荷は許容範囲）
        let end_min =
            format_iso8601(ts as i64 - (DEFAULT_ENDED_GRACE_H * 3600.0) as i64).replace(':', "%3A");
        let end_max =
            format_iso8601(ts as i64 + (DEFAULT_END_WITHIN_H * 3600.0) as i64).replace(':', "%3A");
        let mut market_items: Vec<Value> = Vec::new();
        let mut gamma_err = String::new();
        for offset in (0..1000).step_by(100) {
            let markets_url = format!(
                "{gamma_base}/markets?active=true&closed=false&order=endDate&ascending=true\
                 &limit=100&offset={offset}&liquidity_num_min={min_liquidity:.0}\
                 &end_date_min={end_min}&end_date_max={end_max}"
            );
            match get_json(&client, &markets_url).await {
                Ok(Value::Array(items)) => {
                    consecutive_429 = 0;
                    let page_len = items.len();
                    market_items.extend(items);
                    if page_len < 100 {
                        break;
                    }
                }
                Ok(_) => {
                    gamma_err = "gamma markets: unexpected response shape".into();
                    break;
                }
                Err(e) => {
                    if e.contains("429") {
                        consecutive_429 += 1;
                        if consecutive_429 >= trip {
                            skip_until_round = round + cooldown;
                            consecutive_429 = trip.saturating_sub(1);
                        }
                    }
                    gamma_err = format!("gamma markets offset={offset}: {e}");
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(call_interval_ms)).await;
        }
        if market_items.is_empty() {
            errors += 1;
            let e = if gamma_err.is_empty() {
                "gamma markets: empty".to_string()
            } else {
                gamma_err
            };
            status_row!(&e);
            println!("[{round}/{rounds}] ts={ts} errors={errors} gamma fetch failed: {e}");
            let _ = file.flush();
            if round < rounds {
                tokio::time::sleep(Duration::from_secs(interval_sec)).await;
            }
            continue;
        }
        if !gamma_err.is_empty() {
            // 部分取得で測定は続けるが、欠測を隠さない
            println!("  ⚠️ {gamma_err} ({} markets fetched)", market_items.len());
        }
        let markets = Value::Array(market_items);

        let mut targets = extract_targets(
            &markets,
            ts,
            min_outcome_price,
            min_liquidity,
            DEFAULT_END_WITHIN_H,
            DEFAULT_ENDED_GRACE_H,
        );
        let found = targets.len();
        targets.truncate(max_targets);
        if targets.is_empty() {
            status_row!("warn=no_targets (no near-settlement market passed filters)");
        }

        for t in &targets {
            let hours_to_end = (t.end_ts - ts as i64) as f64 / 3600.0;
            let book_url = format!("{clob_base}/book?token_id={}", t.token_id);
            let book = get_json(&client, &book_url).await;
            tokio::time::sleep(Duration::from_millis(call_interval_ms)).await;

            let (ask, ask_usd, mut error) = match book {
                Ok(b) => match best_ask(&b) {
                    Some((p, usd)) => (Some(p), Some(usd), String::new()),
                    None => (None, None, "empty ask book".to_string()),
                },
                Err(e) => {
                    if e.contains("429") {
                        consecutive_429 += 1;
                        if consecutive_429 >= trip {
                            skip_until_round = round + cooldown;
                            consecutive_429 = trip.saturating_sub(1);
                        }
                    }
                    (None, None, format!("clob book: {e}"))
                }
            };
            // sanity: ask が想定帯の外なら合格にしない（覆りリスクが別物/ stale）
            let sanity_ok = ask
                .map(|a| (DEFAULT_MIN_ASK..=DEFAULT_MAX_ASK).contains(&a))
                .unwrap_or(false);
            if ask.is_some() && !sanity_ok && error.is_empty() {
                error = format!("warn=ask_out_of_sanity_band ask={:.4}", ask.unwrap());
            }
            if ask.is_none() {
                errors += 1;
            }
            let raw = ask.map(raw_spread_pct);
            let haircut_total = ask
                .map(|a| implied_risk_haircut_pct(a, t.outcome_price) + haircut)
                .unwrap_or(haircut);
            let net =
                ask.map(|a| settlement_net_pct(a, t.outcome_price, fee_pct, gas_usd, haircut));
            let cand = sanity_ok && net.map(|n| n >= candidate_pct).unwrap_or(false);
            let qual = sanity_ok && net.map(|n| n >= threshold).unwrap_or(false);
            let key = format!("{}:{}", t.market_id, t.outcome);
            let (is_ep, ep_id) = episodes.update(&key, qual, ts);
            if let Some(n) = net {
                if sanity_ok && n > best_net {
                    best_net = n;
                    best = format!(
                        "{} {} net={n:.4}% ask={:.4}",
                        t.slug,
                        t.outcome,
                        ask.unwrap_or(f64::NAN)
                    );
                }
            }
            let _ = writeln!(
                file,
                "{ts},{},{},{},{},{:.4},{},{:.2},{},{},{},{},{},{fee_pct:.4},{gas_pct:.4},\
                 {haircut_total:.4},{},{},{},{},{},market_ref,{},{}",
                esc(&t.market_id),
                esc(&t.slug),
                esc(&t.question),
                esc(&t.outcome),
                t.outcome_price,
                t.end_ts,
                hours_to_end,
                cell(t.liquidity_usd, 2),
                cell(t.volume24h_usd, 2),
                cell(ask, 4),
                cell(ask_usd, 2),
                cell(raw, 4),
                cell(net, 4),
                cand as u8,
                qual as u8,
                is_ep as u8,
                ep_id.map(|i| i.to_string()).unwrap_or_default(),
                esc(&error),
                esc(warn),
            );
        }
        println!(
            "[{round}/{rounds}] ts={ts} targets={found} measured={} errors={errors} skipped=0 | {}",
            targets.len(),
            if best.is_empty() {
                "no qualified-band quote".into()
            } else {
                best
            }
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
    fn settlement_net() {
        // ask 0.99: raw = 1.0101%（$1償還前提の粗利）
        assert!((raw_spread_pct(0.99) - 1.0101).abs() < 0.001);
        // outcome_price 0.995（覆り0.5%）なら期待値 net は約+0.32%で合格帯
        let n = settlement_net_pct(
            0.99,
            0.995,
            DEFAULT_FEE_PCT,
            DEFAULT_GAS_USD,
            DEFAULT_RISK_HAIRCUT_PCT,
        );
        assert!(
            (n - 0.324).abs() < 0.01 && n >= DEFAULT_THRESHOLD_PCT,
            "net={n}"
        );
        // outcome_price 0.95 の市場は ask 0.956 でも期待値では負
        // （$1前提なら +4.6% に見えるが、それはリスクの対価）
        let risky = settlement_net_pct(
            0.956,
            0.954,
            DEFAULT_FEE_PCT,
            DEFAULT_GAS_USD,
            DEFAULT_RISK_HAIRCUT_PCT,
        );
        assert!(risky < 0.0, "risky={risky}");
        // ask が outcome_price と同水準ならコスト分だけ負
        let fair = settlement_net_pct(
            0.99,
            0.99,
            DEFAULT_FEE_PCT,
            DEFAULT_GAS_USD,
            DEFAULT_RISK_HAIRCUT_PCT,
        );
        assert!(fair < 0.0 && fair > -0.5);
    }

    #[test]
    fn iso8601_parse() {
        // 2026-12-20T00:00:00Z = 1797724800（既知の epoch 換算で確認）
        assert_eq!(parse_iso8601("2026-12-20T00:00:00Z"), Some(1_797_724_800));
        assert_eq!(
            parse_iso8601("2026-12-20T09:00:00+09:00"),
            Some(1_797_724_800)
        );
        assert_eq!(format_iso8601(1_797_724_800), "2026-12-20T00:00:00Z");
        assert_eq!(
            parse_iso8601(&format_iso8601(1_797_724_800 + 90_061)),
            Some(1_797_724_800 + 90_061)
        );
        assert_eq!(parse_iso8601("not-a-date"), None);
        assert_eq!(parse_iso8601("2026-12-20"), None);
    }

    #[test]
    fn extract_targets_filters() {
        let ts = 1_797_724_800u64; // 2026-12-20T00:00:00Z
        let markets: Value = serde_json::json!([
            {   // 対象: 終了12時間後、Yes 0.97、流動性十分
                "id": "1", "slug": "will-x", "question": "Will X?",
                "active": true, "closed": false,
                "endDate": "2026-12-20T12:00:00Z",
                "liquidityNum": 50000.0, "volume24hr": 10000.0,
                "outcomes": "[\"Yes\", \"No\"]",
                "outcomePrices": "[\"0.97\", \"0.03\"]",
                "clobTokenIds": "[\"111\", \"222\"]"
            },
            {   // 除外: まだ確定していない（0.60）
                "id": "2", "slug": "will-y", "question": "Will Y?",
                "active": true, "closed": false,
                "endDate": "2026-12-20T12:00:00Z",
                "liquidityNum": 50000.0,
                "outcomes": "[\"Yes\", \"No\"]",
                "outcomePrices": "[\"0.60\", \"0.40\"]",
                "clobTokenIds": "[\"333\", \"444\"]"
            },
            {   // 除外: 終了が遠い（30日後）
                "id": "3", "slug": "will-z", "question": "Will Z?",
                "active": true, "closed": false,
                "endDate": "2027-01-19T00:00:00Z",
                "liquidityNum": 50000.0,
                "outcomes": "[\"Yes\", \"No\"]",
                "outcomePrices": "[\"0.99\", \"0.01\"]",
                "clobTokenIds": "[\"555\", \"666\"]"
            },
            {   // 除外: クローズ済み
                "id": "4", "slug": "done", "question": "Done?",
                "active": true, "closed": true,
                "endDate": "2026-12-19T00:00:00Z",
                "liquidityNum": 50000.0,
                "outcomes": "[\"Yes\", \"No\"]",
                "outcomePrices": "[\"1\", \"0\"]",
                "clobTokenIds": "[\"777\", \"888\"]"
            }
        ]);
        let targets = extract_targets(&markets, ts, 0.95, 1000.0, 48.0, 72.0);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].slug, "will-x");
        assert_eq!(targets[0].outcome, "Yes");
        assert_eq!(targets[0].token_id, "111");
    }

    #[test]
    fn best_ask_picks_min_price() {
        let book: Value = serde_json::json!({"asks": [
            {"price": "0.995", "size": "100"},
            {"price": "0.990", "size": "50"},
            {"price": "1.0", "size": "10"}
        ]});
        let (price, usd) = best_ask(&book).unwrap();
        assert!((price - 0.990).abs() < 1e-12 && (usd - 49.5).abs() < 1e-9);
        assert!(best_ask(&serde_json::json!({"asks": []})).is_none());
    }

    #[test]
    fn episodes_count_gap_not_rows() {
        let mut e = Episodes::default();
        assert!(e.update("1:Yes", true, 10_000).0);
        assert!(!e.update("1:Yes", true, 10_300).0);
        assert!(e.update("1:Yes", true, 10_300 + 3601).0);
        assert_eq!(e.update("2:Yes", false, 10_000), (false, None));
    }

    #[test]
    fn csv_header_has_mandatory_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 24);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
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
