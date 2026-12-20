// 実験016: Lighter vs Hyperliquid 執行コスト差モニター（Perp×Perp クロスベニュー）
// panel 判定（2026-12-20）で実験化。仮説: Lighter は taker 手数料 0 表示
// （API 実測、下記）で Hyperliquid（taker 前提 0.045%）より執行コストが低く、
// 同一 Perp 銘柄の両会場価格差が、両レグ執行可能価格（板 VWAP）ベースでも
// 手数料・出口コスト控除後に残る局面がある。
//
// 2段階測定:
//   1. スクリーニング（毎ラウンド2コール）: Lighter orderBookDetails（全銘柄）×
//      Hyperliquid metaAndAssetCtxs。共通銘柄の mark 価格差 raw_spread_pct を計算。
//      この行は source_type=market_ref（mark は執行価格ではない）。
//   2. 板検証（候補のみ）: raw_spread >= CANDIDATE_RAW_PCT の上位 BOOK_TOP_N 銘柄に
//      ついて両会場の板（Lighter orderBookOrders / HL l2Book）を取得し、
//      $65（NOTIONAL_USD）の VWAP で執行可能価格を測る。source_type=exec_book。
//      mark 差が大きくても板では取れない（2026-12-20 実測 PONS: mark差0.207%だが
//      執行エッジは両方向マイナス）ため、判定は exec_book 行のみで行う。
//
//   raw_spread_pct    = |lt_mark / hl_mark - 1| * 100（併記義務）
//   exec_spread_pct   = max(hl_bid_vwap/lt_ask_vwap, lt_bid_vwap/hl_ask_vwap) - 1（%）
//                       入口で両レグを板にぶつけたときの価格差（入口スリッページ込み）
//   exit_cost_est_pct = 両会場の現在 VWAP スプレッド半分ずつの合計（出口で板を
//                       渡るコストの推計。出口時点の板は未測）
//   fee_cost_pct      = 2*lighter_taker_fee_pct（API値） + 2*hl_taker_pct（前提）
//   roundtrip_net_pct = exec_spread_pct - exit_cost_est_pct - fee_cost_pct - gas_pct
//                       （乖離が0に収束して出口する前提の往復net推計）
//
// 合格の形（panel 判定）: $65 往復net +0.10〜0.20% 以上。本設計の固定:
//   qualified = roundtrip_net_pct >= +0.10%（THRESHOLD_PCT）、
//   qualified_strong = >= +0.20%（STRONG_PCT）を別集計。
//   合格 = qualified が10分以上持続するエピソードが7日で3回以上・2銘柄以上。
// 終了条件: 7日観測でエピソード0件なら終了。72時間で qualified 行が0件なら
//   Fail Fast 候補として panel / FJ 判定に上げる（自動では止めない）。
//
// funding は net に含めない（保有時間不定＋Lighter funding の周期が未確認 ⚠️）。
// lighter_funding_rate（生値）と hl_funding_pct_h（%/h）を記録のみする。
// 取得失敗は error 列に残し、数値をゼロで偽装しない（未測定は空欄）。
// 読み取り専用・dry-run。鍵・wallet・発注コードなし。
// 使い方: cargo run --release（既定 10080回 × 60秒 = 7日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LIGHTER_BASE: &str = "https://mainnet.zklighter.elliot.ai/api/v1";
const HL_INFO_URL: &str = "https://api.hyperliquid.xyz/info";
const SOURCE_MARKET_REF: &str = "market_ref"; // mark 価格のみ（スクリーニング行）
const SOURCE_EXEC_BOOK: &str = "exec_book"; // 両レグ板 VWAP 測定済み（判定行）

// ---- 前提値（実測でなく前提。env で上書き可）----
const DEFAULT_NOTIONAL_USD: f64 = 65.0; // panel 指定の想定サイズ
const DEFAULT_THRESHOLD_PCT: f64 = 0.10; // 合格の形の下限（panel: +0.10〜0.20%以上）
const DEFAULT_STRONG_PCT: f64 = 0.20; // 合格の形の上限側（別集計）
const DEFAULT_CANDIDATE_PCT: f64 = 0.05; // candidate: 往復net がこの水準以上
const DEFAULT_CANDIDATE_RAW_PCT: f64 = 0.05; // 板検証に進む mark 差の下限
const DEFAULT_MIN_VOL_USD: f64 = 100_000.0; // 両会場とも24h出来高この額以上
const DEFAULT_HL_TAKER_PCT: f64 = 0.045; // ⚠️ Hyperliquid 基礎ティア想定、未確認
const DEFAULT_GAS_PCT: f64 = 0.02; // ⚠️ 入出金・ガス償却前提（$65換算、未実測）
const DEFAULT_BOOK_TOP_N: u64 = 5; // 毎ラウンド板検証する候補数（API負荷の上限）
const PERSIST_SEC: u64 = 600; // 持続条件10分（瞬間的な板の歪み・stale 除外）
const TOP_N: usize = 10; // 板検証対象外でも毎ラウンド raw 上位N件は記録（分布比較用）

const CSV_HEADER: &str = "timestamp,symbol,lighter_market_id,lt_mark,hl_mark,\
raw_spread_pct,lt_day_vol_usd,hl_day_vol_usd,lt_taker_fee_pct,hl_taker_fee_pct,\
lt_bid_vwap,lt_ask_vwap,hl_bid_vwap,hl_ask_vwap,exec_spread_pct,direction,\
exit_cost_est_pct,fee_cost_pct,gas_pct,roundtrip_net_pct,lighter_funding_rate,\
hl_funding_pct_h,candidate,qualified,qualified_strong,qualified_sustained_sec,\
is_episode,source_type,error";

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
struct ScreenRow {
    symbol: String,
    market_id: i64,
    lt_mark: f64,
    hl_mark: f64,
    raw_spread_pct: f64,
    lt_day_vol_usd: f64,
    hl_day_vol_usd: f64,
    lt_taker_fee_pct: f64, // API の taker_fee（割合）×100。0表示でも実測値をそのまま使う
    hl_funding_pct_h: f64,
}

/// スクリーニング: Lighter 全銘柄詳細 × HL 全銘柄 ctx を銘柄名の完全一致で突合。
/// 完全一致のみ（1000PEPE と kPEPE のような倍率違い銘柄は突合しない＝誤判定防止）。
/// 両会場とも出来高フィルターを通った行だけを raw_spread 降順で返す。
fn parse_screening(lt: &Value, hl: &Value, min_vol_usd: f64) -> Result<Vec<ScreenRow>, String> {
    let lt_rows = lt["order_book_details"]
        .as_array()
        .ok_or("lighter: order_book_details missing")?;
    let universe = hl[0]["universe"]
        .as_array()
        .ok_or("hyperliquid: universe missing")?;
    let ctxs = hl[1].as_array().ok_or("hyperliquid: ctxs missing")?;

    let mut hl_map: HashMap<String, (f64, f64, f64)> = HashMap::new(); // mark, vol, funding%/h
    for (u, c) in universe.iter().zip(ctxs.iter()) {
        if u["isDelisted"].as_bool().unwrap_or(false) {
            continue;
        }
        let (Some(name), Some(mark)) = (u["name"].as_str(), parse_f64(&c["markPx"])) else {
            continue;
        };
        if mark <= 0.0 {
            continue;
        }
        hl_map.insert(
            name.to_string(),
            (
                mark,
                parse_f64(&c["dayNtlVlm"]).unwrap_or(0.0),
                parse_f64(&c["funding"]).unwrap_or(0.0) * 100.0,
            ),
        );
    }

    let mut out = Vec::new();
    for r in lt_rows {
        if r["status"].as_str() != Some("active") || r["market_type"].as_str() != Some("perp") {
            continue;
        }
        let (Some(symbol), Some(market_id), Some(lt_mark)) = (
            r["symbol"].as_str(),
            r["market_id"].as_i64(),
            parse_f64(&r["mark_price"]),
        ) else {
            continue;
        };
        if lt_mark <= 0.0 {
            continue;
        }
        let Some(&(hl_mark, hl_vol, hl_funding)) = hl_map.get(symbol) else {
            continue;
        };
        let lt_vol = parse_f64(&r["daily_quote_token_volume"]).unwrap_or(0.0);
        if lt_vol < min_vol_usd || hl_vol < min_vol_usd {
            continue;
        }
        out.push(ScreenRow {
            symbol: symbol.to_string(),
            market_id,
            lt_mark,
            hl_mark,
            raw_spread_pct: (lt_mark / hl_mark - 1.0).abs() * 100.0,
            lt_day_vol_usd: lt_vol,
            hl_day_vol_usd: hl_vol,
            // taker_fee が読めない行は手数料不明として除外する（0と偽装しない）
            lt_taker_fee_pct: match parse_f64(&r["taker_fee"]) {
                Some(f) => f * 100.0,
                None => continue,
            },
            hl_funding_pct_h: hl_funding,
        });
    }
    out.sort_by(|a, b| {
        b.raw_spread_pct
            .partial_cmp(&a.raw_spread_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(out)
}

/// Lighter 板: 個別注文の列（price / remaining_base_amount）。bids 降順・asks 昇順に整列。
fn parse_lighter_book(v: &Value) -> Result<(Vec<(f64, f64)>, Vec<(f64, f64)>), String> {
    let side = |key: &str| -> Result<Vec<(f64, f64)>, String> {
        let arr = v[key].as_array().ok_or(format!("lighter book: {key} missing"))?;
        let mut levels: Vec<(f64, f64)> = arr
            .iter()
            .filter_map(|o| {
                let px = parse_f64(&o["price"])?;
                let sz = parse_f64(&o["remaining_base_amount"])?;
                (px > 0.0 && sz > 0.0).then_some((px, sz))
            })
            .collect();
        if levels.is_empty() {
            return Err(format!("lighter book: {key} empty"));
        }
        Ok(std::mem::take(&mut levels))
    };
    let mut bids = side("bids")?;
    let mut asks = side("asks")?;
    bids.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    asks.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    Ok((bids, asks))
}

/// Hyperliquid 板: levels[0]=bids（降順）, levels[1]=asks（昇順）, px/sz 文字列。
fn parse_hl_book(v: &Value) -> Result<(Vec<(f64, f64)>, Vec<(f64, f64)>), String> {
    let levels = v["levels"].as_array().ok_or("hl book: levels missing")?;
    if levels.len() < 2 {
        return Err("hl book: levels < 2".into());
    }
    let side = |idx: usize| -> Result<Vec<(f64, f64)>, String> {
        let arr = levels[idx]
            .as_array()
            .ok_or(format!("hl book: levels[{idx}] missing"))?;
        let out: Vec<(f64, f64)> = arr
            .iter()
            .filter_map(|o| {
                let px = parse_f64(&o["px"])?;
                let sz = parse_f64(&o["sz"])?;
                (px > 0.0 && sz > 0.0).then_some((px, sz))
            })
            .collect();
        if out.is_empty() {
            return Err(format!("hl book: levels[{idx}] empty"));
        }
        Ok(out)
    };
    Ok((side(0)?, side(1)?))
}

/// 板を $notional 分だけ食ったときの VWAP。板が足りなければ None（推計で埋めない）。
fn vwap_usd(levels: &[(f64, f64)], notional_usd: f64) -> Option<f64> {
    let mut remaining = notional_usd;
    let mut qty = 0.0;
    for &(px, sz) in levels {
        let take_usd = remaining.min(px * sz);
        qty += take_usd / px;
        remaining -= take_usd;
        if remaining <= 1e-9 {
            return Some(notional_usd / qty);
        }
    }
    None
}

struct ExecCalc {
    exec_spread_pct: f64,
    direction: &'static str,
    exit_cost_est_pct: f64,
    fee_cost_pct: f64,
    roundtrip_net_pct: f64,
}

/// 両レグ板 VWAP から往復net推計を計算する。
/// 入口エッジは板を渡った後の価格同士の差。出口は乖離0収束＋現在スプレッドの
/// 半分ずつを両会場で払う前提。手数料は入口・出口の両レグ分（各会場2回）。
fn exec_calc(
    lt_bid: f64,
    lt_ask: f64,
    hl_bid: f64,
    hl_ask: f64,
    lt_taker_fee_pct: f64,
    hl_taker_fee_pct: f64,
    gas_pct: f64,
) -> ExecCalc {
    let edge_long_lt = (hl_bid / lt_ask - 1.0) * 100.0; // Lighter買い・HL売り
    let edge_long_hl = (lt_bid / hl_ask - 1.0) * 100.0; // HL買い・Lighter売り
    let (exec_spread_pct, direction) = if edge_long_lt >= edge_long_hl {
        (edge_long_lt, "long_lighter_short_hl")
    } else {
        (edge_long_hl, "long_hl_short_lighter")
    };
    let lt_mid = (lt_bid + lt_ask) / 2.0;
    let hl_mid = (hl_bid + hl_ask) / 2.0;
    let exit_cost_est_pct =
        ((lt_ask - lt_bid) / (2.0 * lt_mid) + (hl_ask - hl_bid) / (2.0 * hl_mid)) * 100.0;
    let fee_cost_pct = 2.0 * lt_taker_fee_pct + 2.0 * hl_taker_fee_pct;
    ExecCalc {
        exec_spread_pct,
        direction,
        exit_cost_est_pct,
        fee_cost_pct,
        roundtrip_net_pct: exec_spread_pct - exit_cost_est_pct - fee_cost_pct - gas_pct,
    }
}

/// エピソード追跡: qualified が連続している (銘柄,方向) の開始時刻を持ち、
/// PERSIST_SEC 以上続いた時点で1エピソードとして数える（行数でなくエピソード数）。
/// 取得失敗ラウンドで連続が確認できない場合はリセットする（持続を水増ししない）。
#[derive(Default)]
struct EpisodeTracker {
    since: HashMap<String, u64>,
    counted: HashSet<String>,
    total_episodes: u64,
}

impl EpisodeTracker {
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

    fn sustained_sec(&self, ts: u64, key: &str) -> u64 {
        self.since
            .get(key)
            .map(|&since| ts.saturating_sub(since))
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

async fn get_json(client: &reqwest::Client, url: &str, label: &str) -> Result<Value, String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("{label}: request {e} source={:?}", std::error::Error::source(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("{label}: http {}", resp.status()));
    }
    let text = resp
        .text()
        .await
        .map_err(|e| format!("{label}: body {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{label}: json {e}"))
}

async fn post_json(
    client: &reqwest::Client,
    url: &str,
    body: Value,
    label: &str,
) -> Result<Value, String> {
    let resp = client
        .post(url)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("{label}: request {e} source={:?}", std::error::Error::source(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("{label}: http {}", resp.status()));
    }
    let text = resp
        .text()
        .await
        .map_err(|e| format!("{label}: body {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{label}: json {e}"))
}

async fn fetch_screening(
    client: &reqwest::Client,
    min_vol_usd: f64,
) -> Result<Vec<ScreenRow>, String> {
    let lt = get_json(
        client,
        &format!("{LIGHTER_BASE}/orderBookDetails"),
        "lighter_screen",
    )
    .await?;
    let hl = post_json(
        client,
        HL_INFO_URL,
        json!({"type": "metaAndAssetCtxs"}),
        "hl_screen",
    )
    .await?;
    parse_screening(&lt, &hl, min_vol_usd)
}

/// Lighter funding 生値（exchange=lighter）。周期は未確認 ⚠️ のため net に使わず記録のみ。
/// 取得失敗時は空マップ（CSV は空欄＝未取得。ゼロで偽装しない）。
async fn fetch_lighter_funding(client: &reqwest::Client) -> HashMap<String, f64> {
    let Ok(v) = get_json(client, &format!("{LIGHTER_BASE}/funding-rates"), "lighter_funding")
        .await
    else {
        println!("  WARN lighter funding 取得失敗（列は空欄で記録）");
        return HashMap::new();
    };
    let mut out = HashMap::new();
    if let Some(arr) = v["funding_rates"].as_array() {
        for r in arr {
            if r["exchange"].as_str() == Some("lighter") {
                if let (Some(sym), Some(rate)) = (r["symbol"].as_str(), parse_f64(&r["rate"])) {
                    out.insert(sym.to_string(), rate);
                }
            }
        }
    }
    out
}

/// 候補1銘柄の板検証。両会場の板 VWAP が揃ったときだけ ExecCalc を返す。
async fn fetch_exec(
    client: &reqwest::Client,
    row: &ScreenRow,
    notional_usd: f64,
    hl_taker_pct: f64,
    gas_pct: f64,
) -> Result<(f64, f64, f64, f64, ExecCalc), String> {
    let lt_book = get_json(
        client,
        &format!(
            "{LIGHTER_BASE}/orderBookOrders?market_id={}&limit=20",
            row.market_id
        ),
        "lighter_book",
    )
    .await?;
    let (lt_bids, lt_asks) = parse_lighter_book(&lt_book)?;
    let hl_book = post_json(
        client,
        HL_INFO_URL,
        json!({"type": "l2Book", "coin": row.symbol}),
        "hl_book",
    )
    .await?;
    let (hl_bids, hl_asks) = parse_hl_book(&hl_book)?;
    let lt_bid = vwap_usd(&lt_bids, notional_usd).ok_or("lighter_book: depth < notional")?;
    let lt_ask = vwap_usd(&lt_asks, notional_usd).ok_or("lighter_book: depth < notional")?;
    let hl_bid = vwap_usd(&hl_bids, notional_usd).ok_or("hl_book: depth < notional")?;
    let hl_ask = vwap_usd(&hl_asks, notional_usd).ok_or("hl_book: depth < notional")?;
    let calc = exec_calc(
        lt_bid,
        lt_ask,
        hl_bid,
        hl_ask,
        row.lt_taker_fee_pct,
        hl_taker_pct,
        gas_pct,
    );
    Ok((lt_bid, lt_ask, hl_bid, hl_ask, calc))
}

struct Config {
    threshold_pct: f64,
    strong_pct: f64,
    candidate_pct: f64,
    candidate_raw_pct: f64,
    notional_usd: f64,
    hl_taker_pct: f64,
    gas_pct: f64,
    book_top_n: usize,
}

/// スクリーニング行の共通部分（先頭10列）。板未検証行はこの後ろが空欄になる。
fn screen_prefix(ts: u64, r: &ScreenRow, hl_taker_pct: f64) -> String {
    format!(
        "{ts},{},{},{},{},{:.4},{:.0},{:.0},{:.4},{:.4}",
        r.symbol,
        r.market_id,
        r.lt_mark,
        r.hl_mark,
        r.raw_spread_pct,
        r.lt_day_vol_usd,
        r.hl_day_vol_usd,
        r.lt_taker_fee_pct,
        hl_taker_pct,
    )
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 10080); // 7日 × 1440回/日（60秒間隔）
    let interval_sec = env_u64("INTERVAL_SEC", 60);
    let min_vol = env_f64("MIN_VOL_USD", DEFAULT_MIN_VOL_USD);
    let cfg = Config {
        threshold_pct: env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT),
        strong_pct: env_f64("STRONG_PCT", DEFAULT_STRONG_PCT),
        candidate_pct: env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT),
        candidate_raw_pct: env_f64("CANDIDATE_RAW_PCT", DEFAULT_CANDIDATE_RAW_PCT),
        notional_usd: env_f64("NOTIONAL_USD", DEFAULT_NOTIONAL_USD),
        hl_taker_pct: env_f64("HL_TAKER_PCT", DEFAULT_HL_TAKER_PCT),
        gas_pct: env_f64("GAS_PCT", DEFAULT_GAS_PCT),
        book_top_n: env_u64("BOOK_TOP_N", DEFAULT_BOOK_TOP_N) as usize,
    };

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-016 lighter-hyperliquid-exec-cost: rounds={rounds} interval={interval_sec}s \
         notional=${} threshold(往復net)={}% strong={}% candidate_raw={}% min_vol=${min_vol:.0} \
         hl_taker前提={}% gas前提={}% -> {path}",
        cfg.notional_usd,
        cfg.threshold_pct,
        cfg.strong_pct,
        cfg.candidate_raw_pct,
        cfg.hl_taker_pct,
        cfg.gas_pct
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("lighter-hyperliquid-exec-cost/0.1")
        .build()
        .expect("client");

    let mut tracker = EpisodeTracker::default();

    for round in 1..=rounds {
        let ts = now_unix();
        match fetch_screening(&client, min_vol).await {
            Ok(rows) => {
                let funding = fetch_lighter_funding(&client).await;
                // 板検証対象: raw が候補水準以上の上位 BOOK_TOP_N
                let book_targets: Vec<&ScreenRow> = rows
                    .iter()
                    .filter(|r| r.raw_spread_pct >= cfg.candidate_raw_pct)
                    .take(cfg.book_top_n)
                    .collect();
                let book_symbols: HashSet<&str> =
                    book_targets.iter().map(|r| r.symbol.as_str()).collect();

                // 先に板検証を全部やってから qualified 集合を確定する
                // （エピソード判定と CSV の is_episode を同じラウンドで揃えるため）
                let mut exec_results: Vec<(&ScreenRow, Result<_, String>)> = Vec::new();
                for r in &book_targets {
                    let res = fetch_exec(&client, r, cfg.notional_usd, cfg.hl_taker_pct, cfg.gas_pct)
                        .await;
                    exec_results.push((r, res));
                }
                let qualified_keys: HashSet<String> = exec_results
                    .iter()
                    .filter_map(|(r, res)| match res {
                        Ok((_, _, _, _, calc)) if calc.roundtrip_net_pct >= cfg.threshold_pct => {
                            Some(format!("{}:{}", r.symbol, calc.direction))
                        }
                        _ => None,
                    })
                    .collect();
                // 板検証が1件でも失敗したら連続性を確認できない銘柄がありうるが、
                // 成功した銘柄の持続まで消すと過小評価になる。失敗銘柄は qualified
                // 集合に入らないため、その銘柄の連続だけが自然にリセットされる。
                let newly_episodes = tracker.update(ts, &qualified_keys);
                let episode_set: HashSet<&str> =
                    newly_episodes.iter().map(|s| s.as_str()).collect();

                let mut best_net: Option<(String, f64)> = None;
                let mut qualified_count = 0usize;
                for (r, res) in &exec_results {
                    let prefix = screen_prefix(ts, r, cfg.hl_taker_pct);
                    let lt_funding = funding
                        .get(&r.symbol)
                        .map(|v| format!("{v:.8}"))
                        .unwrap_or_default();
                    match res {
                        Ok((lt_bid, lt_ask, hl_bid, hl_ask, calc)) => {
                            let key = format!("{}:{}", r.symbol, calc.direction);
                            let qualified = calc.roundtrip_net_pct >= cfg.threshold_pct;
                            if qualified {
                                qualified_count += 1;
                            }
                            if best_net
                                .as_ref()
                                .map(|(_, n)| calc.roundtrip_net_pct > *n)
                                .unwrap_or(true)
                            {
                                best_net = Some((r.symbol.clone(), calc.roundtrip_net_pct));
                            }
                            let _ = writeln!(
                                file,
                                "{prefix},{lt_bid},{lt_ask},{hl_bid},{hl_ask},{:.4},{},{:.4},{:.4},{:.4},{:.4},{lt_funding},{:.5},{},{},{},{},{},{SOURCE_EXEC_BOOK},",
                                calc.exec_spread_pct,
                                calc.direction,
                                calc.exit_cost_est_pct,
                                calc.fee_cost_pct,
                                cfg.gas_pct,
                                calc.roundtrip_net_pct,
                                r.hl_funding_pct_h,
                                if calc.roundtrip_net_pct >= cfg.candidate_pct { 1 } else { 0 },
                                if qualified { 1 } else { 0 },
                                if calc.roundtrip_net_pct >= cfg.strong_pct { 1 } else { 0 },
                                tracker.sustained_sec(ts, &key),
                                if episode_set.contains(key.as_str()) { 1 } else { 0 },
                            );
                        }
                        Err(e) => {
                            // 板検証失敗: mark 行として残し error に理由。数値は空欄（ゼロ偽装禁止）
                            let _ = writeln!(
                                file,
                                "{prefix},,,,,,,,,,,{lt_funding},{:.5},,,,,,{SOURCE_MARKET_REF},{}",
                                r.hl_funding_pct_h,
                                e.replace(',', ";")
                            );
                        }
                    }
                }
                // 分布比較用: 板検証対象外の raw 上位 TOP_N を market_ref 行で記録
                for r in rows.iter().take(TOP_N) {
                    if book_symbols.contains(r.symbol.as_str()) {
                        continue;
                    }
                    let prefix = screen_prefix(ts, r, cfg.hl_taker_pct);
                    let lt_funding = funding
                        .get(&r.symbol)
                        .map(|v| format!("{v:.8}"))
                        .unwrap_or_default();
                    // exec 系・candidate・qualified は未測定のため空欄（0と書かない）
                    let _ = writeln!(
                        file,
                        "{prefix},,,,,,,,,,,{lt_funding},{:.5},,,,,,{SOURCE_MARKET_REF},",
                        r.hl_funding_pct_h
                    );
                }
                let top_raw = rows
                    .first()
                    .map(|r| format!("top_raw {} {:.3}%", r.symbol, r.raw_spread_pct))
                    .unwrap_or_else(|| "no common symbols".into());
                let best = best_net
                    .map(|(s, n)| format!("best_net {s} {n:+.3}%"))
                    .unwrap_or_else(|| "best_net -（板検証なし）".into());
                println!(
                    "[{round}/{rounds}] ts={ts} 共通銘柄{} 板検証{} qualified:{}件 累積エピソード:{} | {top_raw} {best}",
                    rows.len(),
                    exec_results.len(),
                    qualified_count,
                    tracker.total_episodes
                );
                if !newly_episodes.is_empty() {
                    println!(
                        "  EPISODE 10分持続達成: {newly_episodes:?}（累積{}件、合格の形は7日で3回以上・2銘柄以上）",
                        tracker.total_episodes
                    );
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

    fn lt_fixture() -> Value {
        json!({"code": 200, "order_book_details": [
            {"symbol": "ETH", "market_id": 0, "market_type": "perp", "status": "active",
             "mark_price": "101.0", "daily_quote_token_volume": 5000000.0, "taker_fee": "0.0000"},
            {"symbol": "PONS", "market_id": 231, "market_type": "perp", "status": "active",
             "mark_price": "0.15386", "daily_quote_token_volume": 542545.0, "taker_fee": "0.0000"},
            {"symbol": "THIN", "market_id": 99, "market_type": "perp", "status": "active",
             "mark_price": "2.0", "daily_quote_token_volume": 100.0, "taker_fee": "0.0000"},
            {"symbol": "DEAD", "market_id": 98, "market_type": "perp", "status": "inactive",
             "mark_price": "2.0", "daily_quote_token_volume": 999999.0, "taker_fee": "0.0000"},
            {"symbol": "1000PEPE", "market_id": 97, "market_type": "perp", "status": "active",
             "mark_price": "0.01", "daily_quote_token_volume": 999999.0, "taker_fee": "0.0000"}
        ]})
    }
    fn hl_fixture() -> Value {
        json!([
            {"universe": [
                {"name": "ETH"}, {"name": "PONS"}, {"name": "THIN"},
                {"name": "DEAD"}, {"name": "kPEPE"}, {"name": "GONE", "isDelisted": true}
            ]},
            [
                {"markPx": "100.0", "dayNtlVlm": "9000000", "funding": "0.0000125"},
                {"markPx": "0.15418", "dayNtlVlm": "4200732", "funding": "0.0001"},
                {"markPx": "2.0", "dayNtlVlm": "9000000", "funding": "0"},
                {"markPx": "2.0", "dayNtlVlm": "9000000", "funding": "0"},
                {"markPx": "0.01", "dayNtlVlm": "9000000", "funding": "0"},
                {"markPx": "1.0", "dayNtlVlm": "9000000", "funding": "0"}
            ]
        ])
    }

    #[test]
    fn screening_matches_exact_symbols_and_filters() {
        let rows = parse_screening(&lt_fixture(), &hl_fixture(), 100_000.0).unwrap();
        // THIN は Lighter 出来高不足、DEAD は inactive、1000PEPE/kPEPE は倍率違いで不一致
        let names: Vec<&str> = rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(names, vec!["ETH", "PONS"]); // raw_spread 降順
        assert!((rows[0].raw_spread_pct - 1.0).abs() < 1e-9);
        assert_eq!(rows[0].lt_taker_fee_pct, 0.0); // API値0をそのまま使う
        assert!((rows[0].hl_funding_pct_h - 0.00125).abs() < 1e-12);
    }

    #[test]
    fn vwap_walks_the_book_and_fails_when_thin() {
        let asks = vec![(100.0, 0.5), (101.0, 1.0)]; // $50 + $101
        // $65: 0.5枚@100 + 15/101枚@101
        let v = vwap_usd(&asks, 65.0).unwrap();
        let expect = 65.0 / (0.5 + 15.0 / 101.0);
        assert!((v - expect).abs() < 1e-9, "v={v} expect={expect}");
        assert!(vwap_usd(&asks, 200.0).is_none()); // 板不足は None（推計しない）
        assert!(vwap_usd(&[], 65.0).is_none());
    }

    #[test]
    fn exec_calc_roundtrip_net_includes_all_costs() {
        // Lighter が割安: lt 99.8/100.0, hl 100.3/100.5 → 入口エッジ (100.3/100-1)=+0.30%
        let c = exec_calc(99.8, 100.0, 100.3, 100.5, 0.0, 0.045, 0.02);
        assert_eq!(c.direction, "long_lighter_short_hl");
        assert!((c.exec_spread_pct - 0.30).abs() < 1e-9);
        // 出口コスト: lt半スプレッド 0.2/(2*99.9) + hl 0.2/(2*100.4)（%）
        let exit = (0.2 / 199.8 + 0.2 / 200.8) * 100.0;
        assert!((c.exit_cost_est_pct - exit).abs() < 1e-9);
        assert!((c.fee_cost_pct - 0.09).abs() < 1e-12); // HL taker 0.045×2、Lighter 0×2
        assert!((c.roundtrip_net_pct - (0.30 - exit - 0.09 - 0.02)).abs() < 1e-9);
        // この例は出口コスト約0.20%が効いて net 約-0.01%（入口エッジ+0.30%でも
        // 合格ライン+0.10%どころか candidate +0.05% にも届かない）
        assert!(c.roundtrip_net_pct < 0.0 && c.roundtrip_net_pct > -0.05);
    }

    #[test]
    fn mark_gap_can_be_untakeable_on_the_book() {
        // 2026-12-20 実測 PONS 相当: mark差0.207%でも板では両方向マイナス
        let c = exec_calc(0.15394, 0.15408, 0.15389, 0.15404, 0.0, 0.045, 0.02);
        assert!(c.exec_spread_pct < 0.0, "exec={}", c.exec_spread_pct);
        assert!(c.roundtrip_net_pct < 0.0);
    }

    #[test]
    fn lighter_fee_from_api_is_charged_when_nonzero() {
        // 将来 Lighter taker が 0.02% になれば往復で 0.04% 引かれる（0固定でない）
        let free = exec_calc(99.8, 100.0, 100.3, 100.5, 0.0, 0.045, 0.02);
        let paid = exec_calc(99.8, 100.0, 100.3, 100.5, 0.02, 0.045, 0.02);
        assert!((free.roundtrip_net_pct - paid.roundtrip_net_pct - 0.04).abs() < 1e-12);
    }

    #[test]
    fn book_parsers_sort_and_reject_empty() {
        let lt = json!({"bids": [
                {"price": "99.0", "remaining_base_amount": "1.0"},
                {"price": "99.5", "remaining_base_amount": "1.0"}],
            "asks": [
                {"price": "100.5", "remaining_base_amount": "1.0"},
                {"price": "100.0", "remaining_base_amount": "1.0"}]});
        let (bids, asks) = parse_lighter_book(&lt).unwrap();
        assert_eq!(bids[0].0, 99.5);
        assert_eq!(asks[0].0, 100.0);
        assert!(parse_lighter_book(&json!({"bids": [], "asks": []})).is_err());

        let hl = json!({"coin": "ETH", "levels": [
            [{"px": "99.5", "sz": "1.0"}], [{"px": "100.0", "sz": "1.0"}]]});
        let (bids, asks) = parse_hl_book(&hl).unwrap();
        assert_eq!((bids[0].0, asks[0].0), (99.5, 100.0));
        assert!(parse_hl_book(&json!({"levels": [[], []]})).is_err());
    }

    #[test]
    fn episode_counts_once_after_10min() {
        let mut tr = EpisodeTracker::default();
        let q: HashSet<String> = ["ETH:long_lighter_short_hl".to_string()].into_iter().collect();
        let t0 = 1_797_739_200;
        assert!(tr.update(t0, &q).is_empty());
        assert!(tr.update(t0 + 540, &q).is_empty()); // 9分ではまだ
        assert_eq!(tr.update(t0 + 600, &q).len(), 1);
        assert_eq!(tr.total_episodes, 1);
        assert!(tr.update(t0 + 1200, &q).is_empty()); // 二重に数えない
        // 途切れて再び10分続けば2件目
        assert!(tr.update(t0 + 1260, &HashSet::new()).is_empty());
        assert!(tr.update(t0 + 1320, &q).is_empty());
        assert_eq!(tr.update(t0 + 1320 + 600, &q).len(), 1);
        assert_eq!(tr.total_episodes, 2);
    }

    #[test]
    fn csv_header_and_rows_have_29_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 29);
        // panel 改善: raw_spread 併記・source_type 列
        assert!(CSV_HEADER.contains("raw_spread_pct"));
        assert!(CSV_HEADER.contains("source_type"));
        assert!(CSV_HEADER.contains("roundtrip_net_pct"));
        let row = error_row(123, "lighter_screen: http 429");
        assert_eq!(row.split(',').count(), 29, "row={row}");
        assert!(row.starts_with("123,"));
        assert!(row.ends_with("lighter_screen: http 429"));
    }
}
