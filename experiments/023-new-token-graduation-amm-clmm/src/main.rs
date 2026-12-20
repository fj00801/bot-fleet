// 実験023: 新規トークン卒業直後の AMM / CLMM 初期レンジ乖離モニター（型①）
// 仮説: ボンディングカーブ卒業直後（Pump.fun -> PumpSwap AMM、LaunchLab ->
// Raydium、Meteora DBC -> DAMM v2 等）の AMM プール価格と、直後に作られる
// CLMM 系プール（Raydium CLMM / Orca Whirlpool / Meteora DLMM）の初期レンジ
// 価格は、レンジ設定ミス・片側流動性・裁定資本の到達遅れで一時的にずれる。
// 安い venue で買って高い venue で売る出口込み往復が、手数料・価格影響・
// ガス前提を引いても +0.60% 以上残る窓が、1日2エピソード以上出るかを測る。
//
// 測り方:
//   1. GeckoTerminal new_pools（鍵なし）で卒業先 AMM プール（pumpswap /
//      raydium / meteora-damm-v2、reserve $10k 以上、プール年齢 120分以内）を
//      発見し watchlist に入れる。pump-fun 本体（卒業前カーブ）は対象外。
//   2. lead-scanner 第0関門の考え方で GoPlus（鍵なし）素性チェックを通す。
//      Solana には EVM の is_honeypot が無いため、譲渡不可・transfer hook/fee・
//      mint+freeze 両権限・なりすまし symbol・⚠️不明3件以上を除外し、
//      「売り quote が実際に返ること」自体を出口（honeypot 実地）確認にする。
//   3. Jupiter lite quote（鍵なし、dexes 指定 + onlyDirectRoutes=true）で
//      A: AMM買い -> CLMM売り / B: CLMM買い -> AMM売り を連鎖往復させる。
//      買い outAmount をそのまま売り入力にする出口込み実効値。両レグとも
//      routePlan 1件・label が想定 venue 群・ammKey ありを検証する
//      （source_type=pool_quote 必須。aggregator_best / market_ref は使わない）。
//      AMM レグの ammKey が発見した卒業プールと一致しない行は合格に数えない。
//      CLMM ルートが無いのは error ではなく「CLMM 未出現」という観測結果
//      （status=no_clmm_route）。error 率は NO_ROUTES を除く quote 失敗 /
//      quote 試行で数える。
//
// 合格の形: 出口込み往復net（roundtrip_net_pct、ガス前提控除後）>= +0.60% が
//   2エピソード/日（48時間で異なるトークン4件以上。1トークン最大1件）、
//   error 率 < 5%、pool_quote 必須。期間 48時間。
// 終了条件（Fail Fast）: 24時間時点で CLMM ルート成立トークン（対象）0件、
//   または観測した往復net 最大値 < +0.15% ならその時点で終了する。
// 読み取り専用・dry-run。鍵・wallet・発注コードなし。
// 使い方: cargo run --release（既定 2880回 x 60秒 = 48時間。動作確認は
//         ROUNDS=2 INTERVAL_SEC=5 cargo run --release）
use serde_json::Value;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const GT_NEW_POOLS: &str = "https://api.geckoterminal.com/api/v2/networks/solana/new_pools";
const GOPLUS_SOLANA: &str = "https://api.gopluslabs.io/api/v1/solana/token_security";
const QUOTE_URL: &str = "https://lite-api.jup.ag/swap/v1/quote";
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const SOURCE_TYPE: &str = "pool_quote";

// 卒業先 AMM（GeckoTerminal dex id）。pump-fun 本体は卒業前なので入れない。
const GRADUATION_DEXES: [&str; 3] = ["pumpswap", "raydium", "meteora-damm-v2"];
// Jupiter dexes 指定と、routePlan label の検証に使う venue 群。
const AMM_DEXES_PARAM: &str = "Pump.fun Amm,Raydium,Raydium CP,Meteora DAMM v2";
const AMM_LABELS: [&str; 4] = ["Pump.fun Amm", "Raydium", "Raydium CP", "Meteora DAMM v2"];
const CLMM_DEXES_PARAM: &str = "Raydium CLMM,Orca V2,Meteora DLMM";
const CLMM_LABELS: [&str; 3] = ["Raydium CLMM", "Orca V2", "Meteora DLMM"];
// symbol なりすまし判定（mint が本物でないのにこの symbol を名乗るもの）
const MAJOR_SYMBOLS: [&str; 6] = ["SOL", "WSOL", "USDC", "USDT", "BTC", "ETH"];

// ---- 前提値（env で上書き可。判定前に固定し、事後に動かさない）----
const DEFAULT_THRESHOLD_PCT: f64 = 0.60; // 合格の形: 往復net +0.60%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.30; // 候補（診断用。合格ではない）
const DEFAULT_GAS_PCT: f64 = 0.10; // 往復2 swap のガス+priority 前提%（新規トークンの混雑込み）
const DEFAULT_START_SOL: f64 = 1.0; // SOL 建てプールの開始額（約$59、2026-12-20 実測）
const DEFAULT_START_USDC: f64 = 65.0; // USDC 建てプールの開始額（約1万円）
const DEFAULT_MIN_RESERVE_USD: f64 = 10_000.0; // lead-scanner と同じ流動性下限
const DEFAULT_MAX_RESERVE_USD: f64 = 2_000_000.0; // 競争が厚い規模は卒業直後の歪み対象外
const DEFAULT_MAX_AGE_MIN: f64 = 120.0; // 「卒業直後」の定義: プール年齢120分以内
const DEFAULT_MIN_TXNS_H1: u64 = 10; // 実際に取引が起きていること
const DEFAULT_MAX_TARGETS: usize = 5; // 1ラウンドで quote する上限（quote 負荷の上限）
const DEFAULT_MAX_NEW_PER_ROUND: usize = 10; // 1ラウンドの GoPlus チェック上限
const UNKNOWN_EXCLUDE_N: usize = 3; // ⚠️不明3件以上は除外（lead-scanner 2026-12-17）

const CSV_HEADER: &str = "timestamp,round,status,token_mint,symbol,pool_name,\
graduation_dex,graduation_pool,pool_created_at,pool_age_min,reserve_usd,txns_h1,\
quote_mint,start_amount,security_status,security_reasons,lp_burn_pct,top10_pct,\
mintable,freezable,non_transferable,unknown_count,amm_buy_eff,amm_sell_eff,amm_mid,\
clmm_buy_eff,clmm_sell_eff,clmm_mid,mid_gap_pct,raw_spread_pct,a_gross_pct,b_gross_pct,\
best_direction,roundtrip_gross_pct,gas_pct,roundtrip_net_pct,candidate,qualified,\
is_episode,persist_30s_net_pct,amm_buy_label,amm_sell_label,clmm_buy_label,\
clmm_sell_label,amm_buy_pool,amm_sell_pool,clmm_buy_pool,clmm_sell_pool,\
amm_match_graduation,clmm_route_found,quote_calls,quote_errors,source_type,error,warn";

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}
fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}
fn env_f64(key: &str, default: f64) -> f64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}
fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
fn head(body: &str) -> String {
    body.chars()
        .take(120)
        .collect::<String>()
        .replace('\n', " ")
}
/// CSV を壊さないようカンマ・改行を潰す。
fn sanitize(msg: &str) -> String {
    msg.replace(',', ";").replace('\n', " ")
}
fn cell(v: Option<f64>, decimals: usize) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.*}", decimals, x),
        _ => String::new(),
    }
}
fn flag_cell(v: Option<bool>) -> String {
    match v {
        Some(true) => "1".to_string(),
        Some(false) => "0".to_string(),
        None => String::new(), // 不明は空欄（0 で偽装しない）
    }
}

// ================= 計算・判定層（純関数。テスト対象） =================

/// "2026-12-20T05:04:43Z" 形式を unix 秒へ。解釈できなければ None。
fn parse_iso8601_z(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    let num = |from: usize, len: usize| -> Option<i64> { s.get(from..from + len)?.parse().ok() };
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, sec) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    // days_from_civil（Howard Hinnant のアルゴリズム）
    let y_adj = if mo <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3_600 + mi * 60 + sec)
}

#[derive(Clone, Debug)]
struct Discovered {
    token_mint: String,
    symbol: String,
    pool_name: String,
    graduation_dex: String,
    graduation_pool: String,
    pool_created_at: String,
    pool_created_unix: i64,
    reserve_usd: f64,
    txns_h1: u64,
    quote_mint: String, // SOL か USDC
}

impl Discovered {
    fn age_min(&self, now: u64) -> f64 {
        (now as i64 - self.pool_created_unix) as f64 / 60.0
    }
    /// 開始額（human）と raw。SOL 建ては 1 SOL、USDC 建ては $65。
    fn start_amount(&self, start_sol: f64, start_usdc: f64) -> (f64, u64) {
        if self.quote_mint == SOL_MINT {
            (start_sol, (start_sol * 1_000_000_000.0) as u64)
        } else {
            (start_usdc, (start_usdc * 1_000_000.0) as u64)
        }
    }
    fn quote_decimals_factor(&self) -> f64 {
        if self.quote_mint == SOL_MINT {
            1_000_000_000.0
        } else {
            1_000_000.0
        }
    }
}

struct DiscoveryConfig {
    min_reserve_usd: f64,
    max_reserve_usd: f64,
    max_age_min: f64,
    min_txns_h1: u64,
}

/// GeckoTerminal new_pools 応答から卒業先 AMM プールだけを抜く。
/// 片側が SOL/USDC、もう片側が対象トークンのプールのみ。
fn parse_gt_pools(json: &Value, now: u64, cfg: &DiscoveryConfig) -> Vec<Discovered> {
    let mut out = Vec::new();
    let Some(data) = json["data"].as_array() else {
        return out;
    };
    for pool in data {
        let dex = pool["relationships"]["dex"]["data"]["id"]
            .as_str()
            .unwrap_or("");
        if !GRADUATION_DEXES.contains(&dex) {
            continue;
        }
        let attr = &pool["attributes"];
        let strip = |id: Option<&str>| -> String {
            id.unwrap_or("")
                .strip_prefix("solana_")
                .unwrap_or(id.unwrap_or(""))
                .to_string()
        };
        let base = strip(pool["relationships"]["base_token"]["data"]["id"].as_str());
        let quote = strip(pool["relationships"]["quote_token"]["data"]["id"].as_str());
        let pool_name = attr["name"].as_str().unwrap_or("").to_string();
        let symbols: Vec<&str> = pool_name.split(" / ").collect();
        // 対象トークン = SOL/USDC でない側。両側メジャー・両側不明は対象外。
        let (token_mint, quote_mint, symbol) = if (quote == SOL_MINT || quote == USDC_MINT)
            && base != SOL_MINT
            && base != USDC_MINT
        {
            (base, quote, symbols.first().copied().unwrap_or(""))
        } else if (base == SOL_MINT || base == USDC_MINT) && quote != SOL_MINT && quote != USDC_MINT
        {
            (quote, base, symbols.get(1).copied().unwrap_or(""))
        } else {
            continue;
        };
        if token_mint.is_empty() {
            continue;
        }
        let reserve_usd: f64 = attr["reserve_in_usd"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0);
        if !(cfg.min_reserve_usd..=cfg.max_reserve_usd).contains(&reserve_usd) {
            continue;
        }
        let created = attr["pool_created_at"].as_str().unwrap_or("").to_string();
        let Some(created_unix) = parse_iso8601_z(&created) else {
            continue;
        };
        let age_min = (now as i64 - created_unix) as f64 / 60.0;
        if !(-5.0..=cfg.max_age_min).contains(&age_min) {
            continue;
        }
        let txns_h1 = attr["transactions"]["h1"]["buys"].as_u64().unwrap_or(0)
            + attr["transactions"]["h1"]["sells"].as_u64().unwrap_or(0);
        if txns_h1 < cfg.min_txns_h1 {
            continue;
        }
        out.push(Discovered {
            token_mint,
            symbol: sanitize(symbol),
            pool_name: sanitize(&pool_name),
            graduation_dex: dex.to_string(),
            graduation_pool: attr["address"].as_str().unwrap_or("").to_string(),
            pool_created_at: created,
            pool_created_unix: created_unix,
            reserve_usd,
            txns_h1,
            quote_mint,
        });
    }
    out
}

// ---- GoPlus 素性チェック（lead-scanner 第0関門の Solana 版を流用・強化）----

#[derive(Default, Clone, Debug)]
struct Security {
    mintable: Option<bool>,
    freezable: Option<bool>,
    non_transferable: Option<bool>,
    lp_burn_pct: Option<f64>,
    top10_pct: Option<f64>,
    transfer_hook_or_fee: bool, // Token-2022 の hook / transfer fee 存在
    fetch_error: Option<String>,
}

fn flag(v: &Value, key: &str) -> Option<bool> {
    match v.get(key)? {
        Value::String(s) => match s.trim() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        },
        Value::Number(n) => n.as_i64().map(|i| i != 0),
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}
fn num_str(v: &Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}
/// GoPlus percent は割合（0〜1）と %表記（0〜100）が混在する（lead-scanner 実測）。
fn norm_pct(v: f64) -> f64 {
    if v <= 1.0 {
        v * 100.0
    } else {
        v
    }
}

fn parse_solana_security(v: &Value) -> Security {
    let status = |key: &str| -> Option<bool> { flag(v.get(key)?, "status") };
    let mut sec = Security {
        mintable: status("mintable"),
        freezable: status("freezable"),
        non_transferable: flag(v, "non_transferable"),
        ..Default::default()
    };
    if let Some(dex) = v.get("dex").and_then(|x| x.as_array()) {
        sec.lp_burn_pct = dex
            .iter()
            .filter_map(|d| num_str(d, "burn_percent"))
            .fold(None, |acc: Option<f64>, x| {
                Some(acc.map_or(x, |a| a.max(x)))
            });
    }
    if let Some(holders) = v.get("holders").and_then(|x| x.as_array()) {
        if !holders.is_empty() {
            let mut pcts: Vec<f64> = holders
                .iter()
                .filter_map(|h| num_str(h, "percent").map(norm_pct))
                .collect();
            pcts.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
            sec.top10_pct = Some(pcts.iter().take(10).sum());
        }
    }
    // transfer_hook が非空配列、または transfer_fee が非空オブジェクトなら
    // 出口で追加徴収・転送停止がありうる（quote に反映される保証がない）。
    let hook = v
        .get("transfer_hook")
        .and_then(|x| x.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let fee = v
        .get("transfer_fee")
        .and_then(|x| x.as_object())
        .map(|o| !o.is_empty())
        .unwrap_or(false);
    sec.transfer_hook_or_fee = hook || fee;
    sec
}

struct SecurityVerdict {
    excluded: bool,
    reasons: Vec<String>,
    warnings: Vec<String>,
    unknown_count: usize,
}

/// 第0関門。除外は「出口を塞ぐ素性」と「⚠️不明の重なり」。
/// EVM の honeypot / cannot_sell_all / sell_tax に相当する Solana 項目として
/// non_transferable と transfer hook/fee を除外に置き、最終的な売り可否は
/// 測定時の売り quote 成立で確認する（quote が返らなければ合格に数えない）。
fn evaluate_security(sec: &Security, symbol: &str, token_mint: &str) -> SecurityVerdict {
    let mut reasons = Vec::new();
    let mut warnings = Vec::new();
    let mut unknowns: Vec<&str> = Vec::new();
    if let Some(e) = &sec.fetch_error {
        reasons.push(format!("⚠️素性取得失敗（全項目不明: {e}）"));
        return SecurityVerdict {
            excluded: true,
            reasons,
            warnings,
            unknown_count: 99,
        };
    }
    if MAJOR_SYMBOLS.contains(&symbol.to_ascii_uppercase().as_str())
        && token_mint != SOL_MINT
        && token_mint != USDC_MINT
    {
        reasons.push(format!("major symbol なりすまし疑い（{symbol}）"));
    }
    match sec.non_transferable {
        Some(true) => reasons.push("譲渡不可（non_transferable、honeypot相当）".to_string()),
        Some(false) => {}
        None => unknowns.push("譲渡可否"),
    }
    if sec.transfer_hook_or_fee {
        reasons.push("transfer hook/fee あり（出口徴収・停止リスク）".to_string());
    }
    match (sec.mintable, sec.freezable) {
        (Some(true), Some(true)) => {
            reasons.push("mint+freeze 両権限残存".to_string());
        }
        (Some(true), _) => warnings.push("mint権限あり".to_string()),
        (_, Some(true)) => warnings.push("freeze権限あり".to_string()),
        _ => {}
    }
    if sec.mintable.is_none() {
        unknowns.push("mint権限");
    }
    if sec.freezable.is_none() {
        unknowns.push("freeze権限");
    }
    match sec.lp_burn_pct {
        Some(b) if b < 10.0 => warnings.push(format!("LPバーン率{b:.1}%と低い")),
        Some(_) => {}
        None => unknowns.push("LPバーン率"),
    }
    match sec.top10_pct {
        Some(t) if t > 50.0 => warnings.push(format!("上位10保有{t:.1}%（プール口座含む可能性）")),
        Some(_) => {}
        None => unknowns.push("保有分布"),
    }
    if unknowns.len() >= UNKNOWN_EXCLUDE_N {
        reasons.push(format!(
            "⚠️不明項目{}件（{}）",
            unknowns.len(),
            unknowns.join(" / ")
        ));
    }
    SecurityVerdict {
        excluded: !reasons.is_empty(),
        reasons,
        warnings,
        unknown_count: unknowns.len(),
    }
}

// ---- quote 判定 ----

#[derive(Debug)]
enum QuoteError {
    /// ルートが無い（CLMM 未出現・片側レンジ等）。error 率には数えない観測結果。
    NoRoute(String),
    /// HTTP/解釈/venue 不一致などの失敗。error 率に数える。
    Other(String),
}

#[derive(Clone, Debug)]
struct LegQuote {
    out_raw: u64,
    label: String,
    amm_key: String,
}

/// Jupiter quote 応答を検証する。pool_quote 必須のため、routePlan 1件・
/// label が想定 venue 群・ammKey 非空でなければ Other として落とす。
fn parse_quote_body(
    status: u16,
    body: &str,
    allowed_labels: &[&str],
) -> Result<LegQuote, QuoteError> {
    if status != 200 {
        if body.contains("NO_ROUTES_FOUND") || body.contains("No routes found") {
            return Err(QuoteError::NoRoute(format!(
                "HTTP {status}: {}",
                head(body)
            )));
        }
        return Err(QuoteError::Other(format!("HTTP {status}: {}", head(body))));
    }
    let json: Value = serde_json::from_str(body)
        .map_err(|e| QuoteError::Other(format!("JSON解釈に失敗: {e}")))?;
    let out_raw: u64 = json["outAmount"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| QuoteError::Other(format!("outAmount が取れません: {}", head(body))))?;
    let plan = json["routePlan"].as_array();
    if plan.map_or(0, |p| p.len()) != 1 {
        return Err(QuoteError::Other(format!(
            "routePlan が1件でない（direct想定崩れ）: {}",
            head(body)
        )));
    }
    let info = &plan.unwrap()[0]["swapInfo"];
    let label = info["label"].as_str().unwrap_or("").to_string();
    let amm_key = info["ammKey"].as_str().unwrap_or("").to_string();
    if !allowed_labels.contains(&label.as_str()) {
        return Err(QuoteError::Other(format!(
            "label {label} が想定 venue 群にない（pool_quote 検証失敗）"
        )));
    }
    if amm_key.is_empty() {
        return Err(QuoteError::Other(
            "ammKey が空（プール特定できない）".to_string(),
        ));
    }
    Ok(LegQuote {
        out_raw,
        label,
        amm_key,
    })
}

#[derive(Clone, Debug)]
struct DirectionResult {
    gross_pct: f64,
    buy_eff: f64, // quote資産 / (token raw / 1e6)。token decimals 不明のため尺度は任意だが比は正しい
    sell_eff: f64,
    buy_label: String,
    sell_label: String,
    buy_pool: String,
    sell_pool: String,
}

enum DirectionError {
    NoRoute { stage: &'static str, msg: String },
    Other(String),
}

/// 合格判定（純関数）。net 閾値・卒業プール一致・CLMM ルート成立・年齢内が全て必要。
fn is_qualified(
    net_pct: f64,
    threshold_pct: f64,
    amm_match_graduation: bool,
    clmm_route_found: bool,
    pool_age_min: f64,
    max_age_min: f64,
) -> bool {
    net_pct >= threshold_pct
        && amm_match_graduation
        && clmm_route_found
        && pool_age_min <= max_age_min
}

/// Fail Fast 判定（純関数）。24時間時点で対象0、または best net < +0.15%。
fn fail_fast_hit(
    elapsed_hours: f64,
    failfast_hours: f64,
    clmm_targets: usize,
    best_net: Option<f64>,
) -> bool {
    elapsed_hours >= failfast_hours && (clmm_targets == 0 || best_net.map_or(true, |n| n < 0.15))
}

// ================= 取得層 =================

struct Counters {
    discovery_calls: u64,
    discovery_errors: u64,
    goplus_calls: u64,
    goplus_errors: u64,
    quote_calls: u64,
    quote_errors: u64, // NO_ROUTES を除く失敗
    discovered: u64,
    excluded: u64,
    measured_rows: u64,
}

async fn fetch_gt_page(
    client: &reqwest::Client,
    page: u64,
    counters: &mut Counters,
) -> Result<Value, String> {
    // 一時的な接続失敗で発見ラウンドを丸ごと落とさないよう1回だけ再試行
    let mut last_err = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        match fetch_gt_page_once(client, page, counters).await {
            Ok(v) => return Ok(v),
            Err(e) => {
                if e.contains("429") {
                    return Err(e); // レート制限は再試行しない
                }
                last_err = e;
            }
        }
    }
    Err(last_err)
}

async fn fetch_gt_page_once(
    client: &reqwest::Client,
    page: u64,
    counters: &mut Counters,
) -> Result<Value, String> {
    counters.discovery_calls += 1;
    let resp = client
        .get(GT_NEW_POOLS)
        .query(&[("page", page.to_string().as_str())])
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| {
            counters.discovery_errors += 1;
            format!("GeckoTerminal HTTP取得に失敗: {e:?}")
        })?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| {
        counters.discovery_errors += 1;
        format!("GeckoTerminal 本文の取得に失敗: {e:?}")
    })?;
    if !status.is_success() {
        counters.discovery_errors += 1;
        return Err(format!(
            "GeckoTerminal HTTP {}: {}",
            status.as_u16(),
            head(&body)
        ));
    }
    serde_json::from_str(&body).map_err(|e| {
        counters.discovery_errors += 1;
        format!("GeckoTerminal JSON解釈に失敗: {e}")
    })
}

async fn fetch_security(
    client: &reqwest::Client,
    token: &str,
    counters: &mut Counters,
) -> Security {
    // 失敗時は1回だけ再試行。それでも駄目なら ⚠️ として除外側に倒す。
    let mut last_err = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        counters.goplus_calls += 1;
        match fetch_security_once(client, token).await {
            Ok(sec) => return sec,
            Err(e) => last_err = e,
        }
    }
    counters.goplus_errors += 1;
    Security {
        fetch_error: Some(last_err),
        ..Default::default()
    }
}

async fn fetch_security_once(client: &reqwest::Client, token: &str) -> Result<Security, String> {
    let resp = client
        .get(GOPLUS_SOLANA)
        .query(&[("contract_addresses", token)])
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("GoPlus HTTP取得に失敗: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("GoPlus 本文の取得に失敗: {e}"))?;
    if !status.is_success() {
        return Err(format!("GoPlus HTTP {}: {}", status.as_u16(), head(&body)));
    }
    let parsed: Value =
        serde_json::from_str(&body).map_err(|e| format!("GoPlus JSON解釈に失敗: {e}"))?;
    if parsed.get("code").and_then(|c| c.as_i64()) != Some(1) {
        return Err(format!(
            "GoPlus code!=1: {}",
            parsed
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("(messageなし)")
        ));
    }
    let entry = parsed["result"]
        .get(token)
        .or_else(|| parsed["result"].as_object().and_then(|o| o.values().next()))
        .ok_or_else(|| "GoPlus result が空（未収録の可能性）".to_string())?;
    Ok(parse_solana_security(entry))
}

async fn fetch_quote(
    client: &reqwest::Client,
    input_mint: &str,
    output_mint: &str,
    amount: u64,
    dexes_param: &str,
    allowed_labels: &[&str],
    counters: &mut Counters,
) -> Result<LegQuote, QuoteError> {
    counters.quote_calls += 1;
    let amount_s = amount.to_string();
    let resp = client
        .get(QUOTE_URL)
        .query(&[
            ("inputMint", input_mint),
            ("outputMint", output_mint),
            ("amount", amount_s.as_str()),
            ("slippageBps", "500"),
            ("onlyDirectRoutes", "true"),
            ("dexes", dexes_param),
        ])
        .send()
        .await
        .map_err(|e| {
            counters.quote_errors += 1;
            QuoteError::Other(format!("quote HTTP取得に失敗: {e}"))
        })?;
    let status = resp.status().as_u16();
    let body = resp.text().await.map_err(|e| {
        counters.quote_errors += 1;
        QuoteError::Other(format!("quote 本文の取得に失敗: {e}"))
    })?;
    match parse_quote_body(status, &body, allowed_labels) {
        Ok(leg) => Ok(leg),
        Err(QuoteError::NoRoute(m)) => Err(QuoteError::NoRoute(m)),
        Err(QuoteError::Other(m)) => {
            counters.quote_errors += 1;
            Err(QuoteError::Other(m))
        }
    }
}

/// quote資産 -> token（買い venue）-> quote資産（売り venue）の連鎖往復。
/// 買い outAmount をそのまま売り入力にするので出口込み（手数料・影響込み）。
#[allow(clippy::too_many_arguments)]
async fn roundtrip(
    client: &reqwest::Client,
    disc: &Discovered,
    start_raw: u64,
    buy_dexes: &str,
    buy_labels: &[&str],
    sell_dexes: &str,
    sell_labels: &[&str],
    counters: &mut Counters,
) -> Result<DirectionResult, DirectionError> {
    let buy = fetch_quote(
        client,
        &disc.quote_mint,
        &disc.token_mint,
        start_raw,
        buy_dexes,
        buy_labels,
        counters,
    )
    .await
    .map_err(|e| match e {
        QuoteError::NoRoute(m) => DirectionError::NoRoute {
            stage: "buy",
            msg: m,
        },
        QuoteError::Other(m) => DirectionError::Other(format!("買い: {m}")),
    })?;
    let sell = fetch_quote(
        client,
        &disc.token_mint,
        &disc.quote_mint,
        buy.out_raw,
        sell_dexes,
        sell_labels,
        counters,
    )
    .await
    .map_err(|e| match e {
        QuoteError::NoRoute(m) => DirectionError::NoRoute {
            stage: "sell",
            msg: m,
        },
        QuoteError::Other(m) => DirectionError::Other(format!("売り: {m}")),
    })?;
    let factor = disc.quote_decimals_factor();
    let start_human = start_raw as f64 / factor;
    let end_human = sell.out_raw as f64 / factor;
    let token_scaled = buy.out_raw as f64 / 1_000_000.0;
    Ok(DirectionResult {
        gross_pct: (end_human / start_human - 1.0) * 100.0,
        buy_eff: start_human / token_scaled,
        sell_eff: end_human / token_scaled,
        buy_label: buy.label,
        sell_label: sell.label,
        buy_pool: buy.amm_key,
        sell_pool: sell.amm_key,
    })
}

// ================= CSV 行 =================

struct Watch {
    disc: Discovered,
    security: Security,
    verdict: SecurityVerdict,
    last_measured_round: u64,
}

fn base_row(ts: u64, round: u64, status: &str, w: &Watch, gas_pct: f64) -> Vec<String> {
    let cols: Vec<&str> = CSV_HEADER.split(',').collect();
    let mut f = vec![String::new(); cols.len()];
    let set = |f: &mut Vec<String>, name: &str, val: String| {
        if let Some(i) = cols.iter().position(|c| *c == name) {
            f[i] = val;
        }
    };
    let d = &w.disc;
    set(&mut f, "timestamp", ts.to_string());
    set(&mut f, "round", round.to_string());
    set(&mut f, "status", status.to_string());
    set(&mut f, "token_mint", d.token_mint.clone());
    set(&mut f, "symbol", d.symbol.clone());
    set(&mut f, "pool_name", d.pool_name.clone());
    set(&mut f, "graduation_dex", d.graduation_dex.clone());
    set(&mut f, "graduation_pool", d.graduation_pool.clone());
    set(&mut f, "pool_created_at", d.pool_created_at.clone());
    set(&mut f, "pool_age_min", format!("{:.2}", d.age_min(ts)));
    set(&mut f, "reserve_usd", format!("{:.2}", d.reserve_usd));
    set(&mut f, "txns_h1", d.txns_h1.to_string());
    set(&mut f, "quote_mint", d.quote_mint.clone());
    set(
        &mut f,
        "security_status",
        if w.verdict.excluded {
            "excluded".to_string()
        } else {
            "passed".to_string()
        },
    );
    let mut reasons = w.verdict.reasons.clone();
    reasons.extend(w.verdict.warnings.iter().map(|x| format!("警告:{x}")));
    set(&mut f, "security_reasons", sanitize(&reasons.join(" / ")));
    set(&mut f, "lp_burn_pct", cell(w.security.lp_burn_pct, 2));
    set(&mut f, "top10_pct", cell(w.security.top10_pct, 2));
    set(&mut f, "mintable", flag_cell(w.security.mintable));
    set(&mut f, "freezable", flag_cell(w.security.freezable));
    set(
        &mut f,
        "non_transferable",
        flag_cell(w.security.non_transferable),
    );
    set(&mut f, "unknown_count", w.verdict.unknown_count.to_string());
    set(&mut f, "gas_pct", format!("{gas_pct:.4}"));
    set(&mut f, "candidate", "0".to_string());
    set(&mut f, "qualified", "0".to_string());
    set(&mut f, "is_episode", "0".to_string());
    set(&mut f, "amm_match_graduation", "0".to_string());
    set(&mut f, "clmm_route_found", "0".to_string());
    set(&mut f, "quote_calls", "0".to_string());
    set(&mut f, "quote_errors", "0".to_string());
    set(&mut f, "source_type", SOURCE_TYPE.to_string());
    f
}

fn set_field(f: &mut Vec<String>, name: &str, val: String) {
    let cols: Vec<&str> = CSV_HEADER.split(',').collect();
    if let Some(i) = cols.iter().position(|c| *c == name) {
        f[i] = val;
    }
}

// ================= main =================

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 2_880); // 60秒 x 2880 = 48時間
    let interval_sec = env_u64("INTERVAL_SEC", 60);
    let threshold_pct = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let gas_pct = env_f64("GAS_PCT", DEFAULT_GAS_PCT);
    let start_sol = env_f64("START_SOL", DEFAULT_START_SOL);
    let start_usdc = env_f64("START_USDC", DEFAULT_START_USDC);
    let max_age_min = env_f64("MAX_AGE_MIN", DEFAULT_MAX_AGE_MIN);
    let gt_pages = env_u64("GT_PAGES", 3);
    let max_targets = env_usize("MAX_TARGETS_PER_ROUND", DEFAULT_MAX_TARGETS);
    let max_new = env_usize("MAX_NEW_PER_ROUND", DEFAULT_MAX_NEW_PER_ROUND);
    let persist_delay_sec = env_u64("PERSIST_DELAY_SEC", 30);
    let failfast_hours = env_f64("FAILFAST_HOURS", 24.0);
    let disc_cfg = DiscoveryConfig {
        min_reserve_usd: env_f64("MIN_RESERVE_USD", DEFAULT_MIN_RESERVE_USD),
        max_reserve_usd: env_f64("MAX_RESERVE_USD", DEFAULT_MAX_RESERVE_USD),
        max_age_min,
        min_txns_h1: env_u64("MIN_TXNS_H1", DEFAULT_MIN_TXNS_H1),
    };

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("exp-023-graduation-amm-clmm/0.1 (bot-fleet, dry-run)")
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("⚠️ HTTP クライアントを作れませんでした: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = fs::create_dir_all("data") {
        eprintln!("⚠️ data/ を作れませんでした: {e}");
        std::process::exit(1);
    }
    let csv_path = format!("data/run-{}.csv", now_unix());
    let mut file = match OpenOptions::new().create(true).append(true).open(&csv_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("⚠️ {csv_path} を開けませんでした: {e}");
            std::process::exit(1);
        }
    };
    if file.metadata().map(|m| m.len() == 0).unwrap_or(false) {
        let _ = writeln!(file, "{CSV_HEADER}");
    }

    println!(
        "開始 exp-023: {rounds}回 x {interval_sec}秒（48時間）/ 卒業AMM vs CLMM / 合格 net>={threshold_pct}%・2エピソード/日・error<5%・pool_quote必須"
    );
    println!("出力: {csv_path}（Ctrl+C で止めても CSV は残る。再起動で watchlist/集計はリセット）");

    let started = Instant::now();
    let mut counters = Counters {
        discovery_calls: 0,
        discovery_errors: 0,
        goplus_calls: 0,
        goplus_errors: 0,
        quote_calls: 0,
        quote_errors: 0,
        discovered: 0,
        excluded: 0,
        measured_rows: 0,
    };
    let mut watchlist: Vec<Watch> = Vec::new();
    let mut episode_tokens: HashSet<String> = HashSet::new();
    let mut clmm_target_tokens: HashSet<String> = HashSet::new();
    let mut best_net: Option<f64> = None;
    let mut fail_fast_checked = false;

    for round in 1..=rounds {
        let round_start = Instant::now();
        let ts = now_unix();
        let mut backoff_429 = false;

        // --- 1. 発見（GeckoTerminal new_pools、卒業先 AMM のみ）---
        let mut found: Vec<Discovered> = Vec::new();
        for page in 1..=gt_pages {
            match fetch_gt_page(&client, page, &mut counters).await {
                Ok(json) => found.extend(parse_gt_pools(&json, ts, &disc_cfg)),
                Err(e) => {
                    eprintln!("⚠️ [{round}] 発見失敗 page={page}: {e}");
                    if e.contains("429") {
                        backoff_429 = true;
                        break;
                    }
                }
            }
        }
        // ページ間の重複を token+pool で除く
        let mut seen: HashSet<String> = HashSet::new();
        found.retain(|d| seen.insert(format!("{}:{}", d.token_mint, d.graduation_pool)));

        let mut new_this_round = 0usize;
        for disc in found {
            if let Some(w) = watchlist
                .iter_mut()
                .find(|w| w.disc.token_mint == disc.token_mint)
            {
                // 既知トークンは reserve/txns だけ更新（卒業プールは初見を正とする）
                if w.disc.graduation_pool == disc.graduation_pool {
                    w.disc.reserve_usd = disc.reserve_usd;
                    w.disc.txns_h1 = disc.txns_h1;
                }
                continue;
            }
            if new_this_round >= max_new {
                println!(
                    "⚠️ [{round}] 新規上限 {max_new} 件に達したため {} ({}) は次ラウンドへ繰越",
                    disc.symbol, disc.token_mint
                );
                continue;
            }
            new_this_round += 1;
            let security = fetch_security(&client, &disc.token_mint, &mut counters).await;
            let verdict = evaluate_security(&security, &disc.symbol, &disc.token_mint);
            counters.discovered += 1;
            if verdict.excluded {
                counters.excluded += 1;
            }
            let w = Watch {
                disc,
                security,
                verdict,
                last_measured_round: 0,
            };
            let status = if w.verdict.excluded {
                "excluded_security"
            } else {
                "discovered"
            };
            println!(
                "[{round}] {} {} reserve=${:.0} age={:.1}分 {} {}",
                status,
                w.disc.symbol,
                w.disc.reserve_usd,
                w.disc.age_min(ts),
                w.disc.graduation_dex,
                sanitize(&w.verdict.reasons.join(" / "))
            );
            let row = base_row(ts, round, status, &w, gas_pct);
            debug_assert_eq!(row.len(), CSV_HEADER.split(',').count());
            let _ = writeln!(file, "{}", row.join(","));
            watchlist.push(w);
        }

        // --- 2. 年齢切れを watchlist から外す（エピソード集計は保持）---
        let before = watchlist.len();
        watchlist.retain(|w| w.disc.age_min(ts) <= max_age_min);
        if watchlist.len() != before {
            println!(
                "[{round}] 年齢>{max_age_min}分で {} 件を watchlist から除外（残り {} 件）",
                before - watchlist.len(),
                watchlist.len()
            );
        }

        // --- 3. 測定対象の選定（未測定・久しく測っていない順、同点は reserve 順）---
        let mut idx: Vec<usize> = watchlist
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.verdict.excluded)
            .map(|(i, _)| i)
            .collect();
        idx.sort_by(|&a, &b| {
            watchlist[a]
                .last_measured_round
                .cmp(&watchlist[b].last_measured_round)
                .then(
                    watchlist[b]
                        .disc
                        .reserve_usd
                        .partial_cmp(&watchlist[a].disc.reserve_usd)
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
        });
        let target_mints: Vec<String> = idx
            .iter()
            .take(max_targets)
            .map(|&i| watchlist[i].disc.token_mint.clone())
            .collect();

        // --- 4. 各対象を両方向に連鎖往復 quote ---
        for mint in target_mints {
            let Some(pos) = watchlist.iter().position(|w| w.disc.token_mint == mint) else {
                continue;
            };
            watchlist[pos].last_measured_round = round;
            let disc = watchlist[pos].disc.clone();
            let (start_amount, start_raw) = disc.start_amount(start_sol, start_usdc);
            let calls_before = counters.quote_calls;
            let errors_before = counters.quote_errors;

            // 順序バイアス対策: ラウンド奇偶で A/B の実行順を入れ替える
            let a_first = round % 2 == 1;
            let (a_res, b_res) = if a_first {
                let a = roundtrip(
                    &client,
                    &disc,
                    start_raw,
                    AMM_DEXES_PARAM,
                    &AMM_LABELS,
                    CLMM_DEXES_PARAM,
                    &CLMM_LABELS,
                    &mut counters,
                )
                .await;
                let b = roundtrip(
                    &client,
                    &disc,
                    start_raw,
                    CLMM_DEXES_PARAM,
                    &CLMM_LABELS,
                    AMM_DEXES_PARAM,
                    &AMM_LABELS,
                    &mut counters,
                )
                .await;
                (a, b)
            } else {
                let b = roundtrip(
                    &client,
                    &disc,
                    start_raw,
                    CLMM_DEXES_PARAM,
                    &CLMM_LABELS,
                    AMM_DEXES_PARAM,
                    &AMM_LABELS,
                    &mut counters,
                )
                .await;
                let a = roundtrip(
                    &client,
                    &disc,
                    start_raw,
                    AMM_DEXES_PARAM,
                    &AMM_LABELS,
                    CLMM_DEXES_PARAM,
                    &CLMM_LABELS,
                    &mut counters,
                )
                .await;
                (a, b)
            };

            counters.measured_rows += 1;
            let a_ok = match &a_res {
                Ok(r) => Some(r.clone()),
                Err(_) => None,
            };
            let b_ok = match &b_res {
                Ok(r) => Some(r.clone()),
                Err(_) => None,
            };
            // CLMM レグが1つでも成立したか（A の売り / B の買い）
            let clmm_route_found = a_ok.is_some() || b_ok.is_some();
            if clmm_route_found {
                clmm_target_tokens.insert(mint.clone());
            }

            let mut warn_parts: Vec<String> = Vec::new();
            let mut error_parts: Vec<String> = Vec::new();
            let mut no_route_stages: Vec<String> = Vec::new();
            for (name, res) in [
                ("A(AMM買い->CLMM売り)", &a_res),
                ("B(CLMM買い->AMM売り)", &b_res),
            ] {
                match res {
                    Ok(_) => {}
                    Err(DirectionError::NoRoute { stage, msg }) => {
                        no_route_stages.push(format!("{name}:{stage}"));
                        warn_parts.push(format!("no_route {name} {stage}: {msg}"));
                    }
                    Err(DirectionError::Other(m)) => {
                        error_parts.push(format!("{name}: {m}"));
                        if m.contains("429") {
                            backoff_429 = true;
                        }
                    }
                }
            }

            let status = if a_ok.is_some() && b_ok.is_some() {
                "ok"
            } else if a_ok.is_some() || b_ok.is_some() {
                "one_sided"
            } else if !error_parts.is_empty() {
                "error"
            } else if no_route_stages.iter().any(|s| s.contains("CLMM")) {
                // CLMM レグの no-route が主因なら CLMM 未出現として記録
                "no_clmm_route"
            } else {
                "no_amm_route"
            };

            // 最良方向（出口込み gross 最大）
            let best: Option<(&str, &DirectionResult)> = match (&a_ok, &b_ok) {
                (Some(a), Some(b)) => {
                    if a.gross_pct >= b.gross_pct {
                        Some(("buy_amm_sell_clmm", a))
                    } else {
                        Some(("buy_clmm_sell_amm", b))
                    }
                }
                (Some(a), None) => Some(("buy_amm_sell_clmm", a)),
                (None, Some(b)) => Some(("buy_clmm_sell_amm", b)),
                (None, None) => None,
            };
            let net_pct = best.map(|(_, r)| r.gross_pct - gas_pct);
            if let Some(n) = net_pct {
                best_net = Some(best_net.map_or(n, |b: f64| b.max(n)));
            }
            let amm_match = match best {
                Some(("buy_amm_sell_clmm", r)) => r.buy_pool == disc.graduation_pool,
                Some((_, r)) => r.sell_pool == disc.graduation_pool,
                None => false,
            };
            if best.is_some() && !amm_match {
                warn_parts.push("amm_leg_not_graduation_pool".to_string());
            }
            let age_min = disc.age_min(ts);
            let qualified = net_pct.map_or(false, |n| {
                is_qualified(
                    n,
                    threshold_pct,
                    amm_match,
                    clmm_route_found,
                    age_min,
                    max_age_min,
                )
            });
            let is_episode = qualified && episode_tokens.insert(mint.clone());
            let candidate = net_pct.map_or(false, |n| n >= candidate_pct);

            // 合格水準なら persist 再測（持続の記録。合格ゲートではない）
            let mut persist_net: Option<f64> = None;
            if qualified && persist_delay_sec > 0 {
                if let Some((dir, _)) = best {
                    tokio::time::sleep(Duration::from_secs(persist_delay_sec)).await;
                    let again = if dir == "buy_amm_sell_clmm" {
                        roundtrip(
                            &client,
                            &disc,
                            start_raw,
                            AMM_DEXES_PARAM,
                            &AMM_LABELS,
                            CLMM_DEXES_PARAM,
                            &CLMM_LABELS,
                            &mut counters,
                        )
                        .await
                    } else {
                        roundtrip(
                            &client,
                            &disc,
                            start_raw,
                            CLMM_DEXES_PARAM,
                            &CLMM_LABELS,
                            AMM_DEXES_PARAM,
                            &AMM_LABELS,
                            &mut counters,
                        )
                        .await
                    };
                    match again {
                        Ok(r) => persist_net = Some(r.gross_pct - gas_pct),
                        Err(DirectionError::NoRoute { stage, .. }) => {
                            warn_parts.push(format!("persist再測 no_route({stage})"))
                        }
                        Err(DirectionError::Other(m)) => {
                            warn_parts.push(format!("persist再測失敗: {m}"))
                        }
                    }
                }
            }

            if candidate || status == "error" {
                println!(
                    "[{round}] {} {} net={} ({}) age={:.1}分 qualified={} episode={}（合格エピソード {} 件 / CLMM対象 {} 件）",
                    status,
                    disc.symbol,
                    cell(net_pct, 4),
                    best.map(|(d, _)| d).unwrap_or("-"),
                    age_min,
                    qualified as u8,
                    is_episode as u8,
                    episode_tokens.len(),
                    clmm_target_tokens.len()
                );
            }

            let w = &watchlist[pos];
            let mut row = base_row(ts, round, status, w, gas_pct);
            set_field(&mut row, "start_amount", format!("{start_amount:.6}"));
            // 実効価格: A の買い=AMM買い、B の売り=AMM売り、B の買い=CLMM買い、A の売り=CLMM売り
            let amm_buy = a_ok.as_ref().map(|r| r.buy_eff);
            let amm_sell = b_ok.as_ref().map(|r| r.sell_eff);
            let clmm_buy = b_ok.as_ref().map(|r| r.buy_eff);
            let clmm_sell = a_ok.as_ref().map(|r| r.sell_eff);
            set_field(&mut row, "amm_buy_eff", cell(amm_buy, 10));
            set_field(&mut row, "amm_sell_eff", cell(amm_sell, 10));
            set_field(&mut row, "clmm_buy_eff", cell(clmm_buy, 10));
            set_field(&mut row, "clmm_sell_eff", cell(clmm_sell, 10));
            let amm_mid = match (amm_buy, amm_sell) {
                (Some(b), Some(s)) => Some((b + s) / 2.0),
                _ => None,
            };
            let clmm_mid = match (clmm_buy, clmm_sell) {
                (Some(b), Some(s)) => Some((b + s) / 2.0),
                _ => None,
            };
            set_field(&mut row, "amm_mid", cell(amm_mid, 10));
            set_field(&mut row, "clmm_mid", cell(clmm_mid, 10));
            if let (Some(am), Some(cm)) = (amm_mid, clmm_mid) {
                if am > 0.0 {
                    let gap = (cm / am - 1.0) * 100.0;
                    set_field(&mut row, "mid_gap_pct", format!("{gap:.4}"));
                    set_field(&mut row, "raw_spread_pct", format!("{:.4}", gap.abs()));
                }
            } else if best.is_some() {
                warn_parts.push("one_sided_raw_spread_unavailable".to_string());
            }
            set_field(
                &mut row,
                "a_gross_pct",
                cell(a_ok.as_ref().map(|r| r.gross_pct), 4),
            );
            set_field(
                &mut row,
                "b_gross_pct",
                cell(b_ok.as_ref().map(|r| r.gross_pct), 4),
            );
            if let Some((dir, r)) = best {
                set_field(&mut row, "best_direction", dir.to_string());
                set_field(
                    &mut row,
                    "roundtrip_gross_pct",
                    format!("{:.4}", r.gross_pct),
                );
            }
            set_field(&mut row, "roundtrip_net_pct", cell(net_pct, 4));
            set_field(&mut row, "candidate", (candidate as u8).to_string());
            set_field(&mut row, "qualified", (qualified as u8).to_string());
            set_field(&mut row, "is_episode", (is_episode as u8).to_string());
            set_field(&mut row, "persist_30s_net_pct", cell(persist_net, 4));
            if let Some(a) = &a_ok {
                set_field(&mut row, "amm_buy_label", a.buy_label.clone());
                set_field(&mut row, "clmm_sell_label", a.sell_label.clone());
                set_field(&mut row, "amm_buy_pool", a.buy_pool.clone());
                set_field(&mut row, "clmm_sell_pool", a.sell_pool.clone());
            }
            if let Some(b) = &b_ok {
                set_field(&mut row, "clmm_buy_label", b.buy_label.clone());
                set_field(&mut row, "amm_sell_label", b.sell_label.clone());
                set_field(&mut row, "clmm_buy_pool", b.buy_pool.clone());
                set_field(&mut row, "amm_sell_pool", b.sell_pool.clone());
            }
            set_field(
                &mut row,
                "amm_match_graduation",
                (amm_match as u8).to_string(),
            );
            set_field(
                &mut row,
                "clmm_route_found",
                (clmm_route_found as u8).to_string(),
            );
            set_field(
                &mut row,
                "quote_calls",
                (counters.quote_calls - calls_before).to_string(),
            );
            set_field(
                &mut row,
                "quote_errors",
                (counters.quote_errors - errors_before).to_string(),
            );
            set_field(&mut row, "error", sanitize(&error_parts.join(" / ")));
            set_field(&mut row, "warn", sanitize(&warn_parts.join("; ")));
            debug_assert_eq!(row.len(), CSV_HEADER.split(',').count());
            let _ = writeln!(file, "{}", row.join(","));
            let _ = file.flush();
        }

        if round % 60 == 0 {
            let q_err_rate = if counters.quote_calls > 0 {
                counters.quote_errors as f64 / counters.quote_calls as f64 * 100.0
            } else {
                0.0
            };
            println!(
                "[{round}] 経過{:.2}h watchlist={} 発見={} 除外={} CLMM対象={} 合格エピソード={} best_net={} quote_error={:.2}%（{}/{}）",
                started.elapsed().as_secs_f64() / 3600.0,
                watchlist.len(),
                counters.discovered,
                counters.excluded,
                clmm_target_tokens.len(),
                episode_tokens.len(),
                cell(best_net, 4),
                q_err_rate,
                counters.quote_errors,
                counters.quote_calls
            );
        }

        // --- 5. Fail Fast（24時間時点）---
        let elapsed_hours = started.elapsed().as_secs_f64() / 3600.0;
        if !fail_fast_checked && elapsed_hours >= failfast_hours {
            fail_fast_checked = true;
            if fail_fast_hit(
                elapsed_hours,
                failfast_hours,
                clmm_target_tokens.len(),
                best_net,
            ) {
                println!(
                    "⛔ Fail Fast: {failfast_hours}時間時点で CLMM対象={}件 / best_net={}% のため終了（DESIGN.md 終了条件）",
                    clmm_target_tokens.len(),
                    cell(best_net, 4)
                );
                break;
            }
            println!(
                "✅ Fail Fast 通過: {failfast_hours}時間時点で CLMM対象={}件 / best_net={}%。48時間まで継続",
                clmm_target_tokens.len(),
                cell(best_net, 4)
            );
        }

        if backoff_429 {
            eprintln!("⚠️ 429 のため60秒追加で待機します（レート制限を悪化させない）");
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        if round < rounds {
            let elapsed = round_start.elapsed();
            let interval = Duration::from_secs(interval_sec);
            if elapsed < interval {
                tokio::time::sleep(interval - elapsed).await;
            }
        }
    }

    let elapsed_hours = started.elapsed().as_secs_f64() / 3600.0;
    let q_err_rate = if counters.quote_calls > 0 {
        counters.quote_errors as f64 / counters.quote_calls as f64 * 100.0
    } else {
        0.0
    };
    let episodes_per_day = if elapsed_hours > 0.0 {
        episode_tokens.len() as f64 / (elapsed_hours / 24.0)
    } else {
        0.0
    };
    println!("完了。集計（判定は48時間完走時のみ確定）:");
    println!("| 項目 | 値 |");
    println!("|---|---|");
    println!("| 経過時間 | {elapsed_hours:.2}h |");
    println!(
        "| 発見（卒業AMM・素性チェック済み） | {}件 |",
        counters.discovered
    );
    println!("| 素性除外 | {}件 |", counters.excluded);
    println!(
        "| CLMM対象（ルート成立・distinct token） | {}件 |",
        clmm_target_tokens.len()
    );
    println!("| 測定行 | {}行 |", counters.measured_rows);
    println!(
        "| 合格エピソード（distinct token） | {}件（{episodes_per_day:.2}件/日換算） |",
        episode_tokens.len()
    );
    println!("| best roundtrip_net_pct | {}% |", cell(best_net, 4));
    println!(
        "| quote error率（NO_ROUTES除く） | {q_err_rate:.2}%（{}/{}） |",
        counters.quote_errors, counters.quote_calls
    );
    println!(
        "| 発見API error | {}/{} |",
        counters.discovery_errors, counters.discovery_calls
    );
    println!("| CSV | {csv_path} |");
    if elapsed_hours >= 47.0 {
        let pass = episode_tokens.len() >= 4 && q_err_rate < 5.0;
        println!(
            "合格の形判定: {}（48時間で4エピソード以上 かつ error<5%。pool_quote は全行必須化済み）",
            if pass { "合格" } else { "不合格" }
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DiscoveryConfig {
        DiscoveryConfig {
            min_reserve_usd: 10_000.0,
            max_reserve_usd: 2_000_000.0,
            max_age_min: 120.0,
            min_txns_h1: 10,
        }
    }

    #[test]
    fn iso8601_parse() {
        // 2026-12-20T05:04:43Z（GeckoTerminal 実測値の形式）
        assert_eq!(parse_iso8601_z("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_z("1970-01-02T00:00:00Z"), Some(86_400));
        assert!(parse_iso8601_z("2026-12-20T05:04:43Z").unwrap() > 1_700_000_000);
        assert_eq!(parse_iso8601_z("not-a-date"), None);
        assert_eq!(parse_iso8601_z("2026-13-01T00:00:00Z"), None);
    }

    #[test]
    fn gt_parse_keeps_graduation_amm_only() {
        // 2026-12-20 実測の形: pumpswap は残し、pump-fun（卒業前）と
        // reserve 不足・古いプールは落とす
        let now = parse_iso8601_z("2026-12-20T05:10:00Z").unwrap() as u64;
        let json: Value = serde_json::from_str(
            r#"{"data":[
              {"attributes":{"name":"INU / SOL","address":"PoolA","pool_created_at":"2026-12-20T05:04:43Z","reserve_in_usd":"16995.27","transactions":{"h1":{"buys":30,"sells":20}}},
               "relationships":{"dex":{"data":{"id":"pumpswap"}},"base_token":{"data":{"id":"solana_TokenA"}},"quote_token":{"data":{"id":"solana_So11111111111111111111111111111111111111112"}}}},
              {"attributes":{"name":"INU / SOL","address":"PoolB","pool_created_at":"2026-12-20T05:04:43Z","reserve_in_usd":"16995.27","transactions":{"h1":{"buys":30,"sells":20}}},
               "relationships":{"dex":{"data":{"id":"pump-fun"}},"base_token":{"data":{"id":"solana_TokenA"}},"quote_token":{"data":{"id":"solana_So11111111111111111111111111111111111111112"}}}},
              {"attributes":{"name":"DUST / SOL","address":"PoolC","pool_created_at":"2026-12-20T05:04:43Z","reserve_in_usd":"17.4","transactions":{"h1":{"buys":30,"sells":20}}},
               "relationships":{"dex":{"data":{"id":"pumpswap"}},"base_token":{"data":{"id":"solana_TokenC"}},"quote_token":{"data":{"id":"solana_So11111111111111111111111111111111111111112"}}}},
              {"attributes":{"name":"OLD / SOL","address":"PoolD","pool_created_at":"2026-12-20T01:00:00Z","reserve_in_usd":"50000","transactions":{"h1":{"buys":30,"sells":20}}},
               "relationships":{"dex":{"data":{"id":"raydium"}},"base_token":{"data":{"id":"solana_TokenD"}},"quote_token":{"data":{"id":"solana_So11111111111111111111111111111111111111112"}}}}
            ]}"#,
        )
        .unwrap();
        let found = parse_gt_pools(&json, now, &cfg());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].token_mint, "TokenA");
        assert_eq!(found[0].symbol, "INU");
        assert_eq!(found[0].graduation_pool, "PoolA");
        assert!((found[0].age_min(now) - 5.28).abs() < 0.1);
    }

    #[test]
    fn security_excludes_honeypot_equivalents() {
        // 譲渡不可 = honeypot 相当で除外
        let sec = Security {
            mintable: Some(false),
            freezable: Some(false),
            non_transferable: Some(true),
            lp_burn_pct: Some(100.0),
            top10_pct: Some(20.0),
            ..Default::default()
        };
        assert!(evaluate_security(&sec, "INU", "TokenA").excluded);
        // transfer hook/fee でも除外
        let sec = Security {
            transfer_hook_or_fee: true,
            ..sec.clone()
        };
        let sec = Security {
            non_transferable: Some(false),
            ..sec
        };
        assert!(evaluate_security(&sec, "INU", "TokenA").excluded);
        // mint+freeze 両権限でも除外
        let sec = Security {
            mintable: Some(true),
            freezable: Some(true),
            non_transferable: Some(false),
            lp_burn_pct: Some(100.0),
            top10_pct: Some(20.0),
            ..Default::default()
        };
        assert!(evaluate_security(&sec, "INU", "TokenA").excluded);
        // major symbol なりすまし
        let sec = Security {
            mintable: Some(false),
            freezable: Some(false),
            non_transferable: Some(false),
            lp_burn_pct: Some(100.0),
            top10_pct: Some(20.0),
            ..Default::default()
        };
        assert!(evaluate_security(&sec, "USDC", "TokenA").excluded);
        assert!(!evaluate_security(&sec, "INU", "TokenA").excluded);
    }

    #[test]
    fn security_unknown_three_excluded_but_fresh_token_passes() {
        // 卒業直後の実測形（2026-12-20）: mint/freeze/譲渡は判明、
        // LPバーン・保有分布は未収録で不明2件 -> 通過（警告付き）
        let json: Value = serde_json::from_str(
            r#"{"mintable":{"status":"0"},"freezable":{"status":"0"},
                "non_transferable":"0","transfer_fee":{},"transfer_hook":[]}"#,
        )
        .unwrap();
        let sec = parse_solana_security(&json);
        let v = evaluate_security(&sec, "NOSAAS", "TokenA");
        assert_eq!(v.unknown_count, 2);
        assert!(!v.excluded);
        // 不明が3件以上重なれば除外（lead-scanner 2026-12-17）
        let sec = Security {
            mintable: None,
            freezable: Some(false),
            non_transferable: Some(false),
            lp_burn_pct: None,
            top10_pct: None,
            ..Default::default()
        };
        let v = evaluate_security(&sec, "INU", "TokenA");
        assert_eq!(v.unknown_count, 3);
        assert!(v.excluded);
        // 取得失敗は全項目不明として除外
        let sec = Security {
            fetch_error: Some("HTTP 429".to_string()),
            ..Default::default()
        };
        assert!(evaluate_security(&sec, "INU", "TokenA").excluded);
    }

    #[test]
    fn quote_body_validates_pool_quote() {
        let ok = r#"{"outAmount":"12345","routePlan":[{"swapInfo":{"label":"Pump.fun Amm","ammKey":"PoolA"}}]}"#;
        let leg = parse_quote_body(200, ok, &AMM_LABELS).unwrap();
        assert_eq!(leg.out_raw, 12345);
        assert_eq!(leg.amm_key, "PoolA");
        // 想定外 venue（aggregator が別 venue を混ぜた等）は落とす
        assert!(matches!(
            parse_quote_body(200, ok, &CLMM_LABELS),
            Err(QuoteError::Other(_))
        ));
        // ammKey 空はプール特定できないので落とす
        let no_key =
            r#"{"outAmount":"1","routePlan":[{"swapInfo":{"label":"Raydium CLMM","ammKey":""}}]}"#;
        assert!(matches!(
            parse_quote_body(200, no_key, &CLMM_LABELS),
            Err(QuoteError::Other(_))
        ));
        // NO_ROUTES は error ではなく観測結果
        assert!(matches!(
            parse_quote_body(
                400,
                r#"{"error":"No routes found","errorCode":"NO_ROUTES_FOUND"}"#,
                &CLMM_LABELS
            ),
            Err(QuoteError::NoRoute(_))
        ));
        // 429 は error
        assert!(matches!(
            parse_quote_body(429, "rate limited", &CLMM_LABELS),
            Err(QuoteError::Other(_))
        ));
    }

    #[test]
    fn qualified_needs_all_gates() {
        assert!(is_qualified(0.60, 0.60, true, true, 30.0, 120.0));
        assert!(!is_qualified(0.599, 0.60, true, true, 30.0, 120.0));
        // AMM レグが卒業プールでない行は数えない
        assert!(!is_qualified(1.20, 0.60, false, true, 30.0, 120.0));
        // CLMM ルート無しは数えない
        assert!(!is_qualified(1.20, 0.60, true, false, 30.0, 120.0));
        // 年齢切れは数えない
        assert!(!is_qualified(1.20, 0.60, true, true, 121.0, 120.0));
    }

    #[test]
    fn fail_fast_rules() {
        assert!(!fail_fast_hit(23.9, 24.0, 0, None)); // 24h 前は判定しない
        assert!(fail_fast_hit(24.0, 24.0, 0, Some(0.50))); // 対象0
        assert!(fail_fast_hit(24.0, 24.0, 3, Some(0.149))); // best net < +0.15
        assert!(fail_fast_hit(24.0, 24.0, 3, None));
        assert!(!fail_fast_hit(24.0, 24.0, 3, Some(0.15)));
    }

    #[test]
    fn csv_header_has_required_columns() {
        let cols: Vec<&str> = CSV_HEADER.split(',').collect();
        for required in [
            "raw_spread_pct",
            "roundtrip_net_pct",
            "qualified",
            "is_episode",
            "source_type",
            "error",
            "warn",
            "amm_match_graduation",
            "clmm_route_found",
        ] {
            assert!(cols.contains(&required), "missing {required}");
        }
        // 重複列なし
        let mut uniq = cols.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), cols.len());
    }
}
