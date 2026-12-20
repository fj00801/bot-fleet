// 実験025: 新規DEX/Vault初週のガス・手数料補助切れ乖離モニター（型①②）
// 仮説: 新規DEX/Vaultのプールは初週、ガス補助・手数料リベート・LPインセンティブで
// 裁定と流動性が人為的に厚く価格が参照プールに張り付く。補助が切れる（初週後半〜
// 7日目）とLP/裁定が細り、プール価格が同一ペアの深い参照プールから乖離したまま
// 残る窓が出る。安い側で買って深い側で売る出口込み往復が、手数料・価格影響・
// 補助なしガスを引いてもプラスになるかを見る。
//
// 測り方（pool_quote）: GeckoTerminal 無料API（鍵なし）で base/arbitrum/solana/
// unichain の new_pools / trending_pools / pools を巡回し、age<=7日・流動性/出来高/
// txns フィルターを通ったプールを対象にする。出口は同一トークンペアで最も深い
// 別プール（参照プール、reserve >= $50k かつ対象以上）。両方向の往復 net を
//   raw_spread_pct    = |参照価格/対象価格 - 1| * 100（コスト控除前、併記義務）
//   cost_pct          = 両プール手数料 + 価格影響近似(trade/reserve)両レグ + ガス%
//   roundtrip_net_pct = raw_spread_pct - cost_pct（判定値、出口込み）
// で計算する。ガスは補助切れ後を想定した補助なし前提（チェーン別既定値、env上書き可）。
// 補助の有無・終了時刻は公開APIで直接取れないため、pool age（subsidy_phase）と
// DefiLlama listedAt<=7日の新規プロトコル一致（venue_match）を代理指標として記録し、
// 補助終了時刻が判明した venue は SUBSIDY_DEX_ID + SUBSIDY_END_TS で窓を明示できる。
// 合格候補が出ても補助実在の裏取りなしに昇格しない（DESIGN.md 留保）。
//
// 合格の形: roundtrip_net_pct >= +0.45% の qualified エピソードが
// 開始から24時間区切りで各区間2件以上（72時間で計6件以上）。
// エピソード = 同一プール・同一方向で qualified が連続する区間（非qualified行か
// 60分超の空白で切れる）。行数は数えない（is_episode 合計が件数）。
// 候補 candidate = net >= +0.10%。Fail Fast: 48時間時点で候補0件、または
// 最大 net < +0.10% なら終了（判定は CSV 集計を見て FJ/panel が行う）。
// sanity: |raw_gap| > 10% は stale/詐欺/別トークン疑いとして qualified にしない。
// 取得失敗は error 列に明記し、ゼロや候補なしに偽装しない。429 は再試行せず
// そのラウンドの残り GT 呼び出しを止め、未測定対象は skipped: として残す。
// 読み取り専用・dry-run。鍵・wallet・発注コードなし。
// 使い方: cargo run --release（既定 864回 x 300秒 = 72時間。動作確認は
//         ROUNDS=2 INTERVAL_SEC=5 cargo run --release）
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const GT_BASE: &str = "https://api.geckoterminal.com/api/v2";
const LLAMA_PROTOCOLS_URL: &str = "https://api.llama.fi/protocols";
const SOURCE_TYPE: &str = "pool_quote";

// ---- 前提値（env で上書き可。判定前に固定し、事後に動かさない）----
const DEFAULT_TRADE_USD: f64 = 65.0; // 約1万円。exp-005/007 系と同水準
const DEFAULT_THRESHOLD_PCT: f64 = 0.45; // 合格の形: 出口込み往復net +0.45%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.10; // 候補（Fail Fast の候補定義）
const DEFAULT_MAX_AGE_DAYS: f64 = 7.0; // 初週だけを見る
const DEFAULT_MIN_RESERVE_USD: f64 = 10_000.0;
const DEFAULT_MAX_RESERVE_USD: f64 = 2_000_000.0; // 競争が薄い規模の上限
const DEFAULT_MIN_VOLUME_H24_USD: f64 = 5_000.0;
const DEFAULT_MIN_TXNS_H24: u64 = 50;
const DEFAULT_MIN_REF_RESERVE_USD: f64 = 50_000.0; // 出口プールの深さ下限
const DEFAULT_MAX_RAW_GAP_PCT: f64 = 10.0; // sanity 上限（超えたら合格にしない）
const DEFAULT_ASSUMED_FEE_PCT: f64 = 0.30; // 手数料不明時の前提（fee_known=0で区別）
const EPISODE_GAP_SEC: u64 = 3600; // qualified 空白がこれを超えたら新エピソード

const CSV_HEADER: &str = "timestamp,round,network,dex_id,venue_kind,venue_match,\
venue_listed_age_days,pool_address,pool_name,pool_age_days,subsidy_phase,\
minutes_since_subsidy_end,in_subsidy_expiry_window,asset_symbol,asset_address,\
quote_symbol,target_price_usd,reference_pool_address,reference_dex_id,\
reference_price_usd,target_reserve_usd,reference_reserve_usd,target_volume_h24_usd,\
target_txns_h24,target_fee_pct,target_fee_known,reference_fee_pct,reference_fee_known,\
raw_gap_pct,raw_spread_pct,fee_cost_pct,impact_cost_pct,gas_usd_2tx,gas_pct,cost_pct,\
direction,roundtrip_net_pct,candidate,qualified,is_episode,episode_id,sanity_ok,\
source_type,error,warn";

fn env_u64(key: &str, default: u64) -> u64 {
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
        .take(100)
        .collect::<String>()
        .replace('\n', " ")
}
/// CSV を壊さないようカンマ・改行を潰す（pool_name/error/warn 列用）。
fn sanitize(msg: &str) -> String {
    msg.replace(',', ";").replace('\n', " ")
}
fn cell(v: Option<f64>, decimals: usize) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.*}", decimals, x),
        _ => String::new(),
    }
}

/// 補助なしガス前提（往復2tx、USD）。補助切れ後の実コストで見るための保守側前提。
/// 実測ではなく前提値。GAS_USD_2TX で全チェーン一括上書き可。
fn default_gas_usd_2tx(network: &str) -> f64 {
    match network {
        "solana" => 0.02,
        "base" | "arbitrum" | "unichain" => 0.10,
        _ => 0.20,
    }
}

// ================= 計算層（純関数。テスト対象） =================

// "2026-12-10T11:48:36Z" → unix 秒。パース失敗は None（lead-scanner と同じ実装）。
fn parse_iso8601(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |from: usize, len: usize| -> Option<i64> {
        std::str::from_utf8(&b[from..from + len]).ok()?.parse().ok()
    };
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, sec) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + sec)
}

/// プール名 "INSTAR / ETH 0.5%" から手数料%を取り出す。無ければ None（前提値で埋め、
/// fee_known=0 で区別する。0% と偽装しない）。
fn parse_fee_pct(pool_name: &str) -> Option<f64> {
    let pct_pos = pool_name.rfind('%')?;
    let before = &pool_name[..pct_pos];
    let start = before
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let fee: f64 = before[start..].trim().parse().ok()?;
    if (0.0..=20.0).contains(&fee) {
        Some(fee)
    } else {
        None
    }
}

fn is_major_symbol(sym: &str) -> bool {
    matches!(
        sym.to_ascii_uppercase().as_str(),
        "USDC"
            | "USDT"
            | "USDC.E"
            | "DAI"
            | "WETH"
            | "ETH"
            | "SOL"
            | "WSOL"
            | "WBTC"
            | "BTC"
            | "WSTETH"
            | "RETH"
            | "CBETH"
            | "WEETH"
            | "USDE"
            | "FDUSD"
    )
}

/// pool age から補助フェーズの代理区分。補助切れは初週後半に来る想定で、
/// d3_7 を本命区間として集計時に分けて見られるようにする。
fn subsidy_phase(age_days: f64) -> &'static str {
    if age_days < 1.0 {
        "d0_1"
    } else if age_days < 3.0 {
        "d1_3"
    } else if age_days <= 7.0 {
        "d3_7"
    } else {
        "after_week1"
    }
}

struct NetCalc {
    raw_gap_pct: f64,    // (参照/対象 - 1) * 100、符号付き
    raw_spread_pct: f64, // |raw_gap|（コスト控除前）
    fee_cost_pct: f64,
    impact_cost_pct: f64,
    gas_pct: f64,
    cost_pct: f64,
    direction: &'static str,
    net_pct: f64,
}

/// 出口込み往復 net。対象が割安なら buy_target_sell_reference、割高なら逆。
/// 手数料・影響・ガスは両方向で同じ合計を引く（保守側）。
#[allow(clippy::too_many_arguments)]
fn roundtrip_net(
    target_price: f64,
    reference_price: f64,
    target_fee_pct: f64,
    reference_fee_pct: f64,
    trade_usd: f64,
    target_reserve_usd: f64,
    reference_reserve_usd: f64,
    gas_usd_2tx: f64,
) -> Option<NetCalc> {
    if target_price <= 0.0
        || reference_price <= 0.0
        || target_reserve_usd <= 0.0
        || reference_reserve_usd <= 0.0
        || trade_usd <= 0.0
    {
        return None;
    }
    let raw_gap_pct = (reference_price / target_price - 1.0) * 100.0;
    let raw_spread_pct = raw_gap_pct.abs();
    let fee_cost_pct = target_fee_pct + reference_fee_pct;
    // 価格影響近似 trade/reserve（exp-007 と同じ。集中流動性では過大評価側）
    let impact_cost_pct =
        (trade_usd / target_reserve_usd + trade_usd / reference_reserve_usd) * 100.0;
    let gas_pct = gas_usd_2tx / trade_usd * 100.0;
    let cost_pct = fee_cost_pct + impact_cost_pct + gas_pct;
    Some(NetCalc {
        raw_gap_pct,
        raw_spread_pct,
        fee_cost_pct,
        impact_cost_pct,
        gas_pct,
        cost_pct,
        direction: if raw_gap_pct >= 0.0 {
            "buy_target_sell_reference"
        } else {
            "buy_reference_sell_target"
        },
        net_pct: raw_spread_pct - cost_pct,
    })
}

fn is_candidate(net_pct: f64, candidate_pct: f64, sanity_ok: bool) -> bool {
    sanity_ok && net_pct >= candidate_pct
}
fn is_qualified(net_pct: f64, threshold_pct: f64, sanity_ok: bool) -> bool {
    sanity_ok && net_pct >= threshold_pct
}

/// qualified エピソード追跡。同一プール・同一方向の連続 qualified を1件と数え、
/// 非 qualified 行（同じプール）か60分超の空白で区間を切る。行数水増し防止。
struct EpisodeTracker {
    next_id: u64,
    // key: "network|pool_address|direction" -> (episode_id, last_qualified_ts, active)
    state: HashMap<String, (u64, u64, bool)>,
    total_episodes: u64,
}

impl EpisodeTracker {
    fn new() -> Self {
        EpisodeTracker {
            next_id: 0,
            state: HashMap::new(),
            total_episodes: 0,
        }
    }

    /// qualified 行を記録し、(is_episode_first, episode_id) を返す。
    fn mark_qualified(&mut self, key: &str, ts: u64) -> (bool, u64) {
        let continuing = self
            .state
            .get(key)
            .map(|(_, last, active)| *active && ts.saturating_sub(*last) <= EPISODE_GAP_SEC)
            .unwrap_or(false);
        if continuing {
            let (id, _, _) = self.state[key];
            self.state.insert(key.to_string(), (id, ts, true));
            (false, id)
        } else {
            self.next_id += 1;
            self.total_episodes += 1;
            let id = self.next_id;
            self.state.insert(key.to_string(), (id, ts, true));
            (true, id)
        }
    }

    /// 非 qualified 行が来たプールの区間を閉じる（次に qualified したら新エピソード）。
    fn close_pool(&mut self, pool_prefix: &str) {
        for (k, v) in self.state.iter_mut() {
            if k.starts_with(pool_prefix) {
                v.2 = false;
            }
        }
    }
}

/// venue 名の正規化: 小文字化し英数字だけ残す（"Uniswap V4 (Base)" -> "uniswapv4base"）。
fn normalize_name(s: &str) -> String {
    s.to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// GT dex_id からチェーン接尾辞を外した核（"uniswap-v4-base" -> "uniswapv4"）。
fn dex_core(dex_id: &str, network: &str) -> String {
    let lower = dex_id.to_ascii_lowercase();
    let stripped = lower
        .strip_suffix(&format!("-{network}"))
        .or_else(|| lower.strip_suffix(&format!("_{network}")))
        .unwrap_or(&lower);
    normalize_name(stripped)
}

struct Venue {
    slug_core: String,
    name_core: String,
    category: String,
    listed_at: i64,
}

/// DefiLlama listedAt<=7日プロトコルと dex_id の保守的な完全一致照合。
/// 曖昧な部分一致はしない（一致しない = venue_match=0、補助の有無は不明のまま）。
fn match_venue<'a>(venues: &'a [Venue], dex_id: &str, network: &str) -> Option<&'a Venue> {
    let core = dex_core(dex_id, network);
    if core.is_empty() {
        return None;
    }
    venues
        .iter()
        .find(|v| v.slug_core == core || v.name_core == core)
}

fn venue_kind(dex_id: &str, matched_category: Option<&str>) -> &'static str {
    if let Some(cat) = matched_category {
        let c = cat.to_ascii_lowercase();
        if c.contains("yield") || c.contains("liquidity") || c.contains("vault") {
            return "vault";
        }
        if c.contains("dex") {
            return "dex";
        }
    }
    if dex_id.to_ascii_lowercase().contains("vault") {
        "vault"
    } else {
        "dex"
    }
}

// ================= プール表現 =================

#[derive(Clone)]
struct Pool {
    network: String,
    dex_id: String,
    address: String,
    name: String,
    created_ts: Option<i64>,
    reserve_usd: Option<f64>,
    volume_h24_usd: Option<f64>,
    txns_h24: Option<u64>,
    base_addr: String,
    quote_addr: String,
    base_sym: String,
    quote_sym: String,
    base_price_usd: Option<f64>,
    quote_price_usd: Option<f64>,
}

impl Pool {
    fn age_days(&self, now: u64) -> Option<f64> {
        self.created_ts.map(|c| (now as i64 - c) as f64 / 86400.0)
    }
    /// 測定対象資産（非メジャー側。両方メジャーなら base）。どちらも非メジャーなら
    /// 参照価格の信頼性が無いため None（対象外）。
    fn asset_is_base(&self) -> Option<bool> {
        let base_major = is_major_symbol(&self.base_sym);
        let quote_major = is_major_symbol(&self.quote_sym);
        match (base_major, quote_major) {
            (false, true) => Some(true),
            (true, false) => Some(false),
            (true, true) => Some(true),
            (false, false) => None,
        }
    }
    fn asset_addr(&self) -> Option<&str> {
        match self.asset_is_base()? {
            true => Some(&self.base_addr),
            false => Some(&self.quote_addr),
        }
    }
    fn asset_sym(&self) -> Option<&str> {
        match self.asset_is_base()? {
            true => Some(&self.base_sym),
            false => Some(&self.quote_sym),
        }
    }
    fn quote_sym(&self) -> Option<&str> {
        match self.asset_is_base()? {
            true => Some(&self.quote_sym),
            false => Some(&self.base_sym),
        }
    }
    fn asset_price_usd(&self) -> Option<f64> {
        match self.asset_is_base()? {
            true => self.base_price_usd,
            false => self.quote_price_usd,
        }
    }
    /// このプール内での指定トークン価格（参照プール側の向き合わせ用）。
    fn price_of(&self, token_addr: &str) -> Option<f64> {
        if self.base_addr.eq_ignore_ascii_case(token_addr) {
            self.base_price_usd
        } else if self.quote_addr.eq_ignore_ascii_case(token_addr) {
            self.quote_price_usd
        } else {
            None
        }
    }
    fn same_pair(&self, other: &Pool) -> bool {
        let a = [
            self.base_addr.to_ascii_lowercase(),
            self.quote_addr.to_ascii_lowercase(),
        ];
        let b = [
            other.base_addr.to_ascii_lowercase(),
            other.quote_addr.to_ascii_lowercase(),
        ];
        (a[0] == b[0] && a[1] == b[1]) || (a[0] == b[1] && a[1] == b[0])
    }
}

fn rel_id(v: &Value, key: &str) -> String {
    // relationships.base_token.data.id = "base_0x..." 形式。アドレス部分だけ取る。
    let id = v["relationships"][key]["data"]["id"].as_str().unwrap_or("");
    id.split_once('_')
        .map(|(_, addr)| addr.to_string())
        .unwrap_or_else(|| id.to_string())
}

fn pool_symbols(name: &str) -> (String, String) {
    let mut parts = name.split('/');
    let sym = |s: Option<&str>| {
        s.unwrap_or("")
            .trim()
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string()
    };
    (sym(parts.next()), sym(parts.next()))
}

fn num_field(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

fn parse_pool(v: &Value, network: &str) -> Option<Pool> {
    let a = &v["attributes"];
    let address = a["address"].as_str()?.to_string();
    let name = a["name"].as_str().unwrap_or("").to_string();
    let (base_sym, quote_sym) = pool_symbols(&name);
    let txns = a["transactions"]["h24"].as_object().map(|t| {
        t.get("buys").and_then(|x| x.as_u64()).unwrap_or(0)
            + t.get("sells").and_then(|x| x.as_u64()).unwrap_or(0)
    });
    Some(Pool {
        network: network.to_string(),
        dex_id: v["relationships"]["dex"]["data"]["id"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        address,
        name,
        created_ts: a["pool_created_at"].as_str().and_then(parse_iso8601),
        reserve_usd: num_field(&a["reserve_in_usd"]),
        volume_h24_usd: num_field(&a["volume_usd"]["h24"]),
        txns_h24: txns,
        base_addr: rel_id(v, "base_token"),
        quote_addr: rel_id(v, "quote_token"),
        base_sym,
        quote_sym,
        base_price_usd: num_field(&a["base_token_price_usd"]),
        quote_price_usd: num_field(&a["quote_token_price_usd"]),
    })
}

/// 出口（参照）プール選定: 同一ペア・別アドレス・reserve が下限以上かつ対象以上で
/// 最も深いもの。無ければ None（net は空欄、候補なしとは区別して warn に残す）。
fn pick_reference<'a>(
    target: &Pool,
    candidates: &'a [Pool],
    min_ref_reserve: f64,
) -> Option<&'a Pool> {
    let target_reserve = target.reserve_usd.unwrap_or(0.0);
    let floor = min_ref_reserve.max(target_reserve);
    candidates
        .iter()
        .filter(|p| {
            !p.address.eq_ignore_ascii_case(&target.address)
                && target.same_pair(p)
                && p.reserve_usd.map_or(false, |r| r >= floor)
                && target
                    .asset_addr()
                    .map_or(false, |addr| p.price_of(addr).map_or(false, |x| x > 0.0))
        })
        .max_by(|a, b| {
            a.reserve_usd
                .unwrap_or(0.0)
                .partial_cmp(&b.reserve_usd.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

struct Filters {
    max_age_days: f64,
    min_reserve: f64,
    max_reserve: f64,
    min_volume: f64,
    min_txns: u64,
}

fn passes_filters(pool: &Pool, now: u64, f: &Filters) -> bool {
    let age = match pool.age_days(now) {
        Some(a) if (0.0..=f.max_age_days).contains(&a) => a,
        _ => return false,
    };
    let _ = age;
    pool.reserve_usd
        .map_or(false, |r| (f.min_reserve..=f.max_reserve).contains(&r))
        && pool.volume_h24_usd.map_or(false, |v| v >= f.min_volume)
        && pool.txns_h24.map_or(false, |t| t >= f.min_txns)
        && pool.asset_is_base().is_some()
        && pool.asset_price_usd().map_or(false, |p| p > 0.0)
        && !pool.dex_id.is_empty()
}

// ================= 取得層 =================

struct FetchError {
    msg: String,
    is_429: bool,
}

async fn fetch_json(client: &reqwest::Client, url: &str, label: &str) -> Result<Value, FetchError> {
    let resp = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| FetchError {
            // Debug 表記で原因（DNS/TLS/接続リセット等）まで error 列に残す
            msg: format!("{label} HTTP取得に失敗: {e:?}"),
            is_429: false,
        })?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| FetchError {
        msg: format!("{label} 本文の取得に失敗: {e}"),
        is_429: false,
    })?;
    if !status.is_success() {
        return Err(FetchError {
            msg: format!("{label} HTTP {}: {}", status.as_u16(), head(&body)),
            is_429: status.as_u16() == 429,
        });
    }
    serde_json::from_str(&body).map_err(|e| FetchError {
        msg: format!("{label} JSON解釈に失敗: {e}"),
        is_429: false,
    })
}

async fn fetch_pools(
    client: &reqwest::Client,
    gt_base: &str,
    url: String,
    network: &str,
    label: &str,
) -> Result<Vec<Pool>, FetchError> {
    let _ = gt_base;
    let json = fetch_json(client, &url, label).await?;
    let data = json["data"].as_array().cloned().unwrap_or_default();
    Ok(data.iter().filter_map(|v| parse_pool(v, network)).collect())
}

/// DefiLlama protocols から listedAt<=7日 かつ DEX/Vault系カテゴリだけ抽出。
/// listedAt は DefiLlama 掲載時刻でありローンチ時刻そのものではない（留保）。
async fn fetch_recent_venues(
    client: &reqwest::Client,
    url: &str,
    now: u64,
) -> Result<Vec<Venue>, FetchError> {
    let json = fetch_json(client, url, "defillama protocols").await?;
    let arr = json.as_array().cloned().unwrap_or_default();
    let mut venues = Vec::new();
    for p in &arr {
        let listed_at = match p["listedAt"].as_i64() {
            Some(t) => t,
            None => continue,
        };
        let age_days = (now as i64 - listed_at) as f64 / 86400.0;
        if !(0.0..=7.0).contains(&age_days) {
            continue;
        }
        let category = p["category"].as_str().unwrap_or("").to_string();
        let c = category.to_ascii_lowercase();
        if !(c.contains("dex")
            || c.contains("yield")
            || c.contains("liquidity")
            || c.contains("vault"))
        {
            continue;
        }
        venues.push(Venue {
            slug_core: normalize_name(p["slug"].as_str().unwrap_or("")),
            name_core: normalize_name(p["name"].as_str().unwrap_or("")),
            category,
            listed_at,
        });
    }
    Ok(venues)
}

// ================= CSV 行 =================

fn blank_row() -> Vec<String> {
    vec![String::new(); CSV_HEADER.split(',').count()]
}
fn set(fields: &mut [String], name: &str, val: String) {
    if let Some(i) = CSV_HEADER.split(',').position(|c| c == name) {
        fields[i] = val;
    }
}

fn error_row(ts: u64, round: u64, network: &str, msg: &str) -> String {
    // ヘッダーと同じ列数にする（列ずれ防止）。取得失敗をゼロや候補なしに偽装しない。
    let mut f = blank_row();
    set(&mut f, "timestamp", ts.to_string());
    set(&mut f, "round", round.to_string());
    set(&mut f, "network", network.to_string());
    set(&mut f, "candidate", "0".to_string());
    set(&mut f, "qualified", "0".to_string());
    set(&mut f, "is_episode", "0".to_string());
    set(&mut f, "source_type", SOURCE_TYPE.to_string());
    set(&mut f, "error", sanitize(msg));
    f.join(",")
}

// ================= main =================

struct Config {
    rounds: u64,
    interval_sec: u64,
    trade_usd: f64,
    threshold_pct: f64,
    candidate_pct: f64,
    assumed_fee_pct: f64,
    min_ref_reserve: f64,
    max_raw_gap_pct: f64,
    max_targets: usize,
    call_interval_ms: u64,
    networks: Vec<String>,
    filters: Filters,
    gas_override: Option<f64>,
    subsidy_dex_id: Option<String>,
    subsidy_end_ts: Option<i64>,
    watch_dex_ids: HashSet<String>,
    gt_base: String,
    llama_url: String,
}

#[tokio::main]
async fn main() {
    let cfg = Config {
        rounds: env_u64("ROUNDS", 864), // 300秒 x 864 = 72時間
        interval_sec: env_u64("INTERVAL_SEC", 300),
        trade_usd: env_f64("TRADE_USD", DEFAULT_TRADE_USD),
        threshold_pct: env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT),
        candidate_pct: env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT),
        assumed_fee_pct: env_f64("ASSUMED_FEE_PCT", DEFAULT_ASSUMED_FEE_PCT),
        min_ref_reserve: env_f64("MIN_REF_RESERVE_USD", DEFAULT_MIN_REF_RESERVE_USD),
        max_raw_gap_pct: env_f64("MAX_RAW_GAP_PCT", DEFAULT_MAX_RAW_GAP_PCT),
        max_targets: env_u64("MAX_TARGETS", 10) as usize,
        call_interval_ms: env_u64("CALL_INTERVAL_MS", 1500),
        networks: std::env::var("NETWORKS")
            .unwrap_or_else(|_| "base,arbitrum,solana,unichain".to_string())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        filters: Filters {
            max_age_days: env_f64("MAX_AGE_DAYS", DEFAULT_MAX_AGE_DAYS),
            min_reserve: env_f64("MIN_RESERVE_USD", DEFAULT_MIN_RESERVE_USD),
            max_reserve: env_f64("MAX_RESERVE_USD", DEFAULT_MAX_RESERVE_USD),
            min_volume: env_f64("MIN_VOLUME_H24_USD", DEFAULT_MIN_VOLUME_H24_USD),
            min_txns: env_u64("MIN_TXNS_H24", DEFAULT_MIN_TXNS_H24),
        },
        gas_override: std::env::var("GAS_USD_2TX")
            .ok()
            .and_then(|v| v.trim().parse().ok()),
        subsidy_dex_id: std::env::var("SUBSIDY_DEX_ID")
            .ok()
            .filter(|s| !s.is_empty()),
        subsidy_end_ts: std::env::var("SUBSIDY_END_TS")
            .ok()
            .and_then(|v| v.trim().parse().ok()),
        watch_dex_ids: std::env::var("WATCH_DEX_IDS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        gt_base: std::env::var("GT_BASE_URL").unwrap_or_else(|_| GT_BASE.to_string()),
        llama_url: std::env::var("LLAMA_PROTOCOLS_URL")
            .unwrap_or_else(|_| LLAMA_PROTOCOLS_URL.to_string()),
    };

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        // UA 無しだと弾かれる API があるため明示する（2026-12-20 VM 実測）
        .user_agent("bot-fleet-exp025/0.1 (dry-run monitor)")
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
        "開始 exp-025: {}回 x {}秒 / ${} / networks={:?} / 合格 net>={}%・2エピソード/日（72h）",
        cfg.rounds, cfg.interval_sec, cfg.trade_usd, cfg.networks, cfg.threshold_pct
    );
    println!(
        "出力: {csv_path}（Ctrl+C で止めても CSV は残る。再起動するとエピソード履歴はリセット）"
    );

    let mut tracker = EpisodeTracker::new();
    let mut venues: Vec<Venue> = Vec::new();
    let mut venues_fetched_at: Option<u64> = None;
    let mut venues_error: Option<String> = None;
    let mut total_candidates: u64 = 0;
    let mut max_net: Option<f64> = None;

    for round in 1..=cfg.rounds {
        let round_start = Instant::now();
        let ts = now_unix();

        // 新規 venue リストは6時間ごとに更新（protocols は大きいので毎ラウンド取らない）
        let need_venues = venues_fetched_at.map_or(true, |t| ts.saturating_sub(t) >= 6 * 3600);
        if need_venues {
            match fetch_recent_venues(&client, &cfg.llama_url, ts).await {
                Ok(v) => {
                    println!(
                        "[{round}] DefiLlama 新規DEX/Vault（listedAt<=7日）{}件",
                        v.len()
                    );
                    venues = v;
                    venues_fetched_at = Some(ts);
                    venues_error = None;
                }
                Err(e) => {
                    // venue 照合ができないだけ。測定は止めず、warn で不明を明示する
                    eprintln!(
                        "⚠️ [{round}] venue リスト取得失敗（照合は不明として記録）: {}",
                        e.msg
                    );
                    venues_error = Some(e.msg);
                    venues_fetched_at = Some(ts); // 失敗の連打を避け、次回は6時間後
                }
            }
        }

        // ---- 発見: new / trending / pools を巡回し age<=7日で絞る ----
        let mut discovered: Vec<Pool> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut gt_429 = false;
        let mut fetch_errors: Vec<(String, String)> = Vec::new(); // (network, msg)
        for network in &cfg.networks {
            for endpoint in ["new_pools", "trending_pools", "pools"] {
                if gt_429 {
                    break;
                }
                let url = format!("{}/networks/{network}/{endpoint}?page=1", cfg.gt_base);
                let label = format!("gt {network}/{endpoint}");
                match fetch_pools(&client, &cfg.gt_base, url, network, &label).await {
                    Ok(pools) => {
                        for p in pools {
                            let key = format!("{}|{}", p.network, p.address.to_ascii_lowercase());
                            if seen.insert(key) {
                                discovered.push(p);
                            }
                        }
                    }
                    Err(e) => {
                        if e.is_429 {
                            gt_429 = true;
                        }
                        fetch_errors.push((network.clone(), e.msg));
                    }
                }
                tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
            }
            if gt_429 {
                break;
            }
        }
        for (network, msg) in &fetch_errors {
            eprintln!("⚠️ [{round}] 取得失敗: {msg}");
            let _ = writeln!(file, "{}", error_row(ts, round, network, msg));
        }

        let discovered_n = discovered.len();
        let mut targets: Vec<Pool> = discovered
            .into_iter()
            .filter(|p| passes_filters(p, ts, &cfg.filters))
            .collect();
        // 補助切れが近い初週後半（age 大）を優先し、同順位は深い順
        targets.sort_by(|a, b| {
            let age_a = a.age_days(ts).unwrap_or(0.0);
            let age_b = b.age_days(ts).unwrap_or(0.0);
            age_b
                .partial_cmp(&age_a)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.reserve_usd
                        .unwrap_or(0.0)
                        .partial_cmp(&a.reserve_usd.unwrap_or(0.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        targets.truncate(cfg.max_targets);

        if targets.is_empty() {
            // 「候補なし（取得成功で0件）」と「取得失敗」を区別する
            let mut f = blank_row();
            set(&mut f, "timestamp", ts.to_string());
            set(&mut f, "round", round.to_string());
            set(&mut f, "candidate", "0".to_string());
            set(&mut f, "qualified", "0".to_string());
            set(&mut f, "is_episode", "0".to_string());
            set(&mut f, "source_type", SOURCE_TYPE.to_string());
            let warn = if fetch_errors.is_empty() {
                format!("no_target_pools_passed_filters; discovered={discovered_n}")
            } else {
                format!(
                    "no_target_pools; discovered={discovered_n}; fetch_errors={}",
                    fetch_errors.len()
                )
            };
            set(&mut f, "warn", sanitize(&warn));
            let _ = writeln!(file, "{}", f.join(","));
            let _ = file.flush();
            println!(
                "[{round}] 対象プール0件（発見{discovered_n}件、取得失敗{}件）",
                fetch_errors.len()
            );
        }

        // ---- 各対象: 参照プール（出口）を引いて往復 net ----
        for target in &targets {
            if gt_429 {
                let mut f = blank_row();
                set(&mut f, "timestamp", ts.to_string());
                set(&mut f, "round", round.to_string());
                set(&mut f, "network", target.network.clone());
                set(&mut f, "dex_id", target.dex_id.clone());
                set(&mut f, "pool_address", target.address.clone());
                set(&mut f, "pool_name", sanitize(&target.name));
                set(&mut f, "candidate", "0".to_string());
                set(&mut f, "qualified", "0".to_string());
                set(&mut f, "is_episode", "0".to_string());
                set(&mut f, "source_type", SOURCE_TYPE.to_string());
                set(&mut f, "error", "skipped: gt_429_cooldown".to_string());
                let _ = writeln!(file, "{}", f.join(","));
                continue;
            }

            let asset_addr = target.asset_addr().unwrap_or("").to_string();
            let url = format!(
                "{}/networks/{}/tokens/{}/pools?page=1",
                cfg.gt_base, target.network, asset_addr
            );
            let label = format!("gt {}/token_pools", target.network);
            let ref_candidates =
                match fetch_pools(&client, &cfg.gt_base, url, &target.network, &label).await {
                    Ok(pools) => pools,
                    Err(e) => {
                        if e.is_429 {
                            gt_429 = true;
                        }
                        eprintln!("⚠️ [{round}] 参照プール取得失敗 {}: {}", target.name, e.msg);
                        let mut f = blank_row();
                        set(&mut f, "timestamp", ts.to_string());
                        set(&mut f, "round", round.to_string());
                        set(&mut f, "network", target.network.clone());
                        set(&mut f, "dex_id", target.dex_id.clone());
                        set(&mut f, "pool_address", target.address.clone());
                        set(&mut f, "pool_name", sanitize(&target.name));
                        set(&mut f, "candidate", "0".to_string());
                        set(&mut f, "qualified", "0".to_string());
                        set(&mut f, "is_episode", "0".to_string());
                        set(&mut f, "source_type", SOURCE_TYPE.to_string());
                        set(&mut f, "error", sanitize(&e.msg));
                        let _ = writeln!(file, "{}", f.join(","));
                        tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;
                        continue;
                    }
                };
            tokio::time::sleep(Duration::from_millis(cfg.call_interval_ms)).await;

            let age_days = target.age_days(ts).unwrap_or(f64::NAN);
            let matched = match_venue(&venues, &target.dex_id, &target.network);
            let watch_listed = cfg
                .watch_dex_ids
                .contains(&target.dex_id.to_ascii_lowercase());
            let mut warn = String::new();
            if let Some(e) = &venues_error {
                warn.push_str(&format!("venue_list_unknown: {e}; "));
            }
            let (venue_match, venue_listed_age) = if watch_listed {
                (Some(1u8), None)
            } else if venues_error.is_some() && venues.is_empty() {
                (None, None) // 不明を0と偽装しない
            } else {
                match matched {
                    Some(v) => (Some(1u8), Some((ts as i64 - v.listed_at) as f64 / 86400.0)),
                    None => (Some(0u8), None),
                }
            };
            let kind = venue_kind(&target.dex_id, matched.map(|v| v.category.as_str()));

            // 補助終了窓（判明している venue のみ。未設定なら空欄）
            let (minutes_since_subsidy_end, in_subsidy_window) =
                match (&cfg.subsidy_dex_id, cfg.subsidy_end_ts) {
                    (Some(dex), Some(end_ts)) if dex.eq_ignore_ascii_case(&target.dex_id) => {
                        let mins = (ts as i64 - end_ts) as f64 / 60.0;
                        (Some(mins), Some((0.0..=1440.0).contains(&mins)))
                    }
                    _ => (None, None),
                };

            let reference = pick_reference(target, &ref_candidates, cfg.min_ref_reserve);
            let target_fee = parse_fee_pct(&target.name);
            let gas_usd = cfg
                .gas_override
                .unwrap_or_else(|| default_gas_usd_2tx(&target.network));

            let mut f = blank_row();
            set(&mut f, "timestamp", ts.to_string());
            set(&mut f, "round", round.to_string());
            set(&mut f, "network", target.network.clone());
            set(&mut f, "dex_id", target.dex_id.clone());
            set(&mut f, "venue_kind", kind.to_string());
            set(
                &mut f,
                "venue_match",
                venue_match.map(|v| v.to_string()).unwrap_or_default(),
            );
            set(&mut f, "venue_listed_age_days", cell(venue_listed_age, 3));
            set(&mut f, "pool_address", target.address.clone());
            set(&mut f, "pool_name", sanitize(&target.name));
            set(&mut f, "pool_age_days", cell(Some(age_days), 4));
            set(&mut f, "subsidy_phase", subsidy_phase(age_days).to_string());
            set(
                &mut f,
                "minutes_since_subsidy_end",
                cell(minutes_since_subsidy_end, 1),
            );
            set(
                &mut f,
                "in_subsidy_expiry_window",
                in_subsidy_window
                    .map(|b| (b as u8).to_string())
                    .unwrap_or_default(),
            );
            set(
                &mut f,
                "asset_symbol",
                sanitize(target.asset_sym().unwrap_or("")),
            );
            set(&mut f, "asset_address", asset_addr.clone());
            set(
                &mut f,
                "quote_symbol",
                sanitize(target.quote_sym().unwrap_or("")),
            );
            set(
                &mut f,
                "target_price_usd",
                cell(target.asset_price_usd(), 12),
            );
            set(&mut f, "target_reserve_usd", cell(target.reserve_usd, 2));
            set(
                &mut f,
                "target_volume_h24_usd",
                cell(target.volume_h24_usd, 2),
            );
            set(
                &mut f,
                "target_txns_h24",
                target.txns_h24.map(|t| t.to_string()).unwrap_or_default(),
            );
            set(
                &mut f,
                "target_fee_pct",
                cell(Some(target_fee.unwrap_or(cfg.assumed_fee_pct)), 4),
            );
            set(
                &mut f,
                "target_fee_known",
                (target_fee.is_some() as u8).to_string(),
            );
            set(&mut f, "gas_usd_2tx", format!("{gas_usd:.4}"));
            set(&mut f, "source_type", SOURCE_TYPE.to_string());

            match reference {
                None => {
                    // 出口が無い = net は測れない。候補なしと混ぜず warn で明示
                    warn.push_str("no_reference_pool_exit_unmeasured; ");
                    set(&mut f, "candidate", "0".to_string());
                    set(&mut f, "qualified", "0".to_string());
                    set(&mut f, "is_episode", "0".to_string());
                    set(&mut f, "sanity_ok", "0".to_string());
                    tracker.close_pool(&format!(
                        "{}|{}|",
                        target.network,
                        target.address.to_ascii_lowercase()
                    ));
                }
                Some(reference) => {
                    let ref_price = reference.price_of(&asset_addr);
                    let ref_fee = parse_fee_pct(&reference.name);
                    set(&mut f, "reference_pool_address", reference.address.clone());
                    set(&mut f, "reference_dex_id", reference.dex_id.clone());
                    set(&mut f, "reference_price_usd", cell(ref_price, 12));
                    set(
                        &mut f,
                        "reference_reserve_usd",
                        cell(reference.reserve_usd, 2),
                    );
                    set(
                        &mut f,
                        "reference_fee_pct",
                        cell(Some(ref_fee.unwrap_or(cfg.assumed_fee_pct)), 4),
                    );
                    set(
                        &mut f,
                        "reference_fee_known",
                        (ref_fee.is_some() as u8).to_string(),
                    );

                    let calc = match (
                        target.asset_price_usd(),
                        ref_price,
                        target.reserve_usd,
                        reference.reserve_usd,
                    ) {
                        (Some(tp), Some(rp), Some(tr), Some(rr)) => roundtrip_net(
                            tp,
                            rp,
                            target_fee.unwrap_or(cfg.assumed_fee_pct),
                            ref_fee.unwrap_or(cfg.assumed_fee_pct),
                            cfg.trade_usd,
                            tr,
                            rr,
                            gas_usd,
                        ),
                        _ => None,
                    };
                    match calc {
                        None => {
                            warn.push_str("net_uncomputable_missing_price_or_reserve; ");
                            set(&mut f, "candidate", "0".to_string());
                            set(&mut f, "qualified", "0".to_string());
                            set(&mut f, "is_episode", "0".to_string());
                            set(&mut f, "sanity_ok", "0".to_string());
                        }
                        Some(c) => {
                            let sanity_ok = c.raw_gap_pct.abs() <= cfg.max_raw_gap_pct;
                            if !sanity_ok {
                                warn.push_str("raw_gap_over_sanity_limit_stale_or_scam_suspect; ");
                            }
                            let candidate = is_candidate(c.net_pct, cfg.candidate_pct, sanity_ok);
                            let qualified = is_qualified(c.net_pct, cfg.threshold_pct, sanity_ok);
                            if candidate {
                                total_candidates += 1;
                            }
                            max_net = Some(max_net.map_or(c.net_pct, |m: f64| m.max(c.net_pct)));
                            let pool_prefix = format!(
                                "{}|{}|",
                                target.network,
                                target.address.to_ascii_lowercase()
                            );
                            let (is_episode, episode_id) = if qualified {
                                tracker.mark_qualified(&format!("{pool_prefix}{}", c.direction), ts)
                            } else {
                                tracker.close_pool(&pool_prefix);
                                (false, 0)
                            };
                            set(&mut f, "raw_gap_pct", format!("{:.4}", c.raw_gap_pct));
                            set(&mut f, "raw_spread_pct", format!("{:.4}", c.raw_spread_pct));
                            set(&mut f, "fee_cost_pct", format!("{:.4}", c.fee_cost_pct));
                            set(
                                &mut f,
                                "impact_cost_pct",
                                format!("{:.4}", c.impact_cost_pct),
                            );
                            set(&mut f, "gas_pct", format!("{:.4}", c.gas_pct));
                            set(&mut f, "cost_pct", format!("{:.4}", c.cost_pct));
                            set(&mut f, "direction", c.direction.to_string());
                            set(&mut f, "roundtrip_net_pct", format!("{:.4}", c.net_pct));
                            set(&mut f, "candidate", (candidate as u8).to_string());
                            set(&mut f, "qualified", (qualified as u8).to_string());
                            set(&mut f, "is_episode", (is_episode as u8).to_string());
                            set(
                                &mut f,
                                "episode_id",
                                if episode_id > 0 {
                                    episode_id.to_string()
                                } else {
                                    String::new()
                                },
                            );
                            set(&mut f, "sanity_ok", (sanity_ok as u8).to_string());
                            if candidate || round % 12 == 0 {
                                println!(
                                    "[{round}] {}/{} {} age={:.2}d phase={} venue_match={} net={:+.4}% raw={:.4}% cost={:.4}% candidate={} qualified={} episode={}（合格エピソード累計{}件）",
                                    target.network,
                                    target.dex_id,
                                    target.name,
                                    age_days,
                                    subsidy_phase(age_days),
                                    venue_match.map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                                    c.net_pct,
                                    c.raw_spread_pct,
                                    c.cost_pct,
                                    candidate as u8,
                                    qualified as u8,
                                    is_episode as u8,
                                    tracker.total_episodes
                                );
                            }
                        }
                    }
                }
            }
            set(&mut f, "warn", sanitize(&warn));
            debug_assert_eq!(f.len(), CSV_HEADER.split(',').count());
            let _ = writeln!(file, "{}", f.join(","));
        }
        let _ = file.flush();

        if gt_429 {
            eprintln!("⚠️ [{round}] 429 のため次ラウンドまで追加待機（レート制限を悪化させない）");
        }

        if round < cfg.rounds {
            let elapsed = round_start.elapsed();
            let interval = Duration::from_secs(cfg.interval_sec);
            if elapsed < interval {
                tokio::time::sleep(interval - elapsed).await;
            }
        }
    }

    println!(
        "完了。候補行 {}件 / 合格エピソード {}件 / 最大net {}%。cat {csv_path} で記録を見てみよう。",
        total_candidates,
        tracker.total_episodes,
        cell(max_net, 4)
    );
    println!("判定: 24時間区切り各2エピソード以上（72h計6件以上）で合格。48h時点で候補0件または最大net<+0.10%なら Fail Fast 終了（DESIGN.md）。");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_iso8601_known() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601("2026-12-20T00:00:00Z"), Some(1_797_724_800));
        assert_eq!(parse_iso8601("bad"), None);
    }

    #[test]
    fn fee_parse_from_pool_name() {
        assert_eq!(parse_fee_pct("INSTAR / ETH 0.5%"), Some(0.5));
        assert_eq!(parse_fee_pct("USDC / WETH 0.01%"), Some(0.01));
        assert_eq!(parse_fee_pct("INU / SOL"), None);
        assert_eq!(parse_fee_pct("FAKE / USDC 99%"), None);
    }

    #[test]
    fn subsidy_phase_buckets() {
        assert_eq!(subsidy_phase(0.5), "d0_1");
        assert_eq!(subsidy_phase(2.0), "d1_3");
        assert_eq!(subsidy_phase(6.9), "d3_7");
        assert_eq!(subsidy_phase(8.0), "after_week1");
    }

    #[test]
    fn roundtrip_net_both_directions() {
        // 対象が1%割安: raw=1.0、fee 0.3+0.05、impact (65/100k+65/1M)*100=0.0715、
        // gas 0.10/65*100=0.1538 → net = 1 - 0.5753 = 0.4247（候補だが合格未満）
        let c = roundtrip_net(0.99, 1.0, 0.30, 0.05, 65.0, 100_000.0, 1_000_000.0, 0.10).unwrap();
        assert_eq!(c.direction, "buy_target_sell_reference");
        assert!((c.raw_spread_pct - 1.0101).abs() < 0.001);
        assert!((c.net_pct - (c.raw_spread_pct - c.cost_pct)).abs() < 1e-9);
        assert!(is_candidate(c.net_pct, 0.10, true));
        assert!(!is_qualified(c.net_pct, 0.45, true));
        // 対象が割高なら逆方向
        let c2 = roundtrip_net(1.02, 1.0, 0.05, 0.05, 65.0, 500_000.0, 500_000.0, 0.02).unwrap();
        assert_eq!(c2.direction, "buy_reference_sell_target");
        assert!(c2.raw_gap_pct < 0.0);
        assert!(is_qualified(c2.net_pct, 0.45, true));
        // sanity NG は合格にしない
        assert!(!is_qualified(5.0, 0.45, false));
        assert!(!is_candidate(5.0, 0.10, false));
        // 価格ゼロは計算不能（ゼロ偽装しない）
        assert!(roundtrip_net(0.0, 1.0, 0.3, 0.3, 65.0, 1e5, 1e5, 0.1).is_none());
    }

    #[test]
    fn episode_counting_not_rows() {
        let mut t = EpisodeTracker::new();
        let key = "base|0xpool|buy_target_sell_reference";
        assert_eq!(t.mark_qualified(key, 1000), (true, 1));
        assert_eq!(t.mark_qualified(key, 1300), (false, 1)); // 連続行は同じ件
        t.close_pool("base|0xpool|"); // 非qualified行で区間が切れる
        assert_eq!(t.mark_qualified(key, 1600), (true, 2));
        // 60分超の空白でも新エピソード
        assert_eq!(t.mark_qualified(key, 1600 + 3601), (true, 3));
        assert_eq!(t.total_episodes, 3);
    }

    fn pool_json(name: &str, addr: &str, reserve: &str, base_id: &str, quote_id: &str) -> Value {
        json!({
            "attributes": {
                "name": name, "address": addr,
                "pool_created_at": "2026-12-19T00:00:00Z",
                "reserve_in_usd": reserve,
                "volume_usd": {"h24": "20000"},
                "transactions": {"h24": {"buys": 40, "sells": 30}},
                "base_token_price_usd": "2.0", "quote_token_price_usd": "1.0"
            },
            "relationships": {
                "base_token": {"data": {"id": base_id}},
                "quote_token": {"data": {"id": quote_id}},
                "dex": {"data": {"id": "newdex-base"}}
            }
        })
    }

    #[test]
    fn parse_and_reference_selection() {
        let target = parse_pool(
            &pool_json(
                "TOK / USDC 0.3%",
                "0xtarget",
                "100000",
                "base_0xtok",
                "base_0xusdc",
            ),
            "base",
        )
        .unwrap();
        assert_eq!(target.asset_sym(), Some("TOK"));
        assert_eq!(target.asset_price_usd(), Some(2.0));
        // 向きが逆の深いプールが参照に選ばれ、価格は asset 側で引ける
        let deep = parse_pool(
            &pool_json(
                "USDC / TOK 0.05%",
                "0xdeep",
                "900000",
                "base_0xusdc",
                "base_0xtok",
            ),
            "base",
        )
        .unwrap();
        assert_eq!(deep.price_of("0xtok"), Some(1.0));
        // 浅いプール（下限未満）は出口にしない
        let shallow = parse_pool(
            &pool_json(
                "TOK / USDC 0.3%",
                "0xshallow",
                "20000",
                "base_0xtok",
                "base_0xusdc",
            ),
            "base",
        )
        .unwrap();
        let cands = vec![shallow, deep];
        let picked = pick_reference(&target, &cands, 50_000.0).unwrap();
        assert_eq!(picked.address, "0xdeep");
        // 参照が無ければ None（net 空欄・warn 明示の材料）
        assert!(pick_reference(&target, &cands[..1], 50_000.0).is_none());
    }

    #[test]
    fn filters_age_and_major() {
        let now = parse_iso8601("2026-12-20T00:00:00Z").unwrap() as u64;
        let f = Filters {
            max_age_days: 7.0,
            min_reserve: 10_000.0,
            max_reserve: 2_000_000.0,
            min_volume: 5_000.0,
            min_txns: 50,
        };
        let p = parse_pool(
            &pool_json(
                "TOK / USDC 0.3%",
                "0xa",
                "100000",
                "base_0xtok",
                "base_0xusdc",
            ),
            "base",
        )
        .unwrap();
        assert!(passes_filters(&p, now, &f)); // age 1日
        let old_now = now + 8 * 86400;
        assert!(!passes_filters(&p, old_now, &f)); // 初週を過ぎたら対象外
        let no_major = parse_pool(
            &pool_json(
                "TOK / XYZ 0.3%",
                "0xb",
                "100000",
                "base_0xtok",
                "base_0xxyz",
            ),
            "base",
        )
        .unwrap();
        assert!(!passes_filters(&no_major, now, &f));
    }

    #[test]
    fn venue_match_conservative() {
        let venues = vec![Venue {
            slug_core: normalize_name("newdex"),
            name_core: normalize_name("NewDex"),
            category: "Dexs".to_string(),
            listed_at: 0,
        }];
        assert!(match_venue(&venues, "newdex-base", "base").is_some());
        assert!(match_venue(&venues, "uniswap-v4-base", "base").is_none());
        assert_eq!(venue_kind("some-vault", None), "vault");
        assert_eq!(venue_kind("newdex-base", Some("Yield")), "vault");
        assert_eq!(venue_kind("newdex-base", Some("Dexs")), "dex");
    }

    #[test]
    fn error_row_column_count() {
        let row = error_row(123, 1, "base", "gt HTTP 429: slow, down");
        assert_eq!(row.split(',').count(), CSV_HEADER.split(',').count());
        assert!(row.contains("429"));
        assert!(!row.contains("slow, down")); // カンマ潰し済み
    }
}
