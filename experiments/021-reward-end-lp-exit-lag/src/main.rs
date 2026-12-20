// 実験021: ポイント/報酬終了直後の LP 離脱ラグ観測（型②専用）
// 仮説: LP 報酬（ポイント/エミッション）の終了・大幅カット直後は、報酬目当ての
// LP が一斉に抜けてプールが薄くなり、そのプールの価格が市場（アグリゲーター
// 最良）から一時的に乖離する。遅れて残った薄いプールで買い（または売り）、
// アグリゲーター最良で出口を取る往復で、その乖離が手数料・ガス後も
// 取れるかを測る。損をするのは、薄くなったプールに流動性を残したままの LP と、
// そこで不利な価格で約定する側。
//
// 測り方（既定180秒間隔、72時間 = 1440ラウンド）:
//   1. DefiLlama yields（無料・鍵なし、既定15分ごと）で報酬プールを動的スキャンし、
//      前回スナップショット比で「報酬終了 / 報酬カット+TVL急落 / TVL急落（LP離脱）/
//      プール消失」をイベントとして検出する。検出後6時間がイベント窓。
//      初回スナップショットは基準でありイベントにしない（「直後」を偽装しない）。
//   2. イベント窓内のプールごとに、$65 相当を両方向で測る:
//      入口 = 対象 venue 限定 quote（Paraswap includeDEXS、単一プール経路のみ有効）、
//      出口 = アグリゲーター最良 quote（制限なし）で即時売り戻し。
//      roundtrip_net_pct = (売り戻し / 開始 - 1) * 100 - ガス2tx%（判定値・出口込み）。
//      raw_spread_pct = ガス控除前の gross（併記義務）。
//      出口が aggregator_best のため source_type=aggregator_best（合格しても仮昇格）。
//   3. qualified（窓内 net >= +0.40%）時は60秒後に同方向を再 quote し
//      persist_60s_net_pct を記録する。persist でも +0.40% 以上かつ
//      初回と同値でない場合だけエピソードとして数える（stale quote 排除）。
//
// 合格の形: 出口込み往復 net >= +0.40% のエピソードが3件/日（72時間で9件以上）
//           かつ persist 同値率 < 15%（qualified の persist チェック母数）。
// 終了条件: 24時間時点で候補（窓内 net >= +0.10%）0件、または最大 net < +0.10%
//           なら Fail Fast 終了。観測期間は72時間。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 1440回 × 180秒 = 72時間。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_YIELDS_URL: &str = "https://yields.llama.fi/pools";
const DEFAULT_PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const DEFAULT_COINS_BASE: &str = "https://coins.llama.fi/prices/current/";
const SOURCE_TYPE: &str = "aggregator_best";

// ---- 前提値・閾値（env で上書き可。DESIGN.md に根拠。判定前に固定し事後に緩めない）----
const DEFAULT_THRESHOLD_PCT: f64 = 0.40; // 合格の形: 出口込み往復 net +0.40%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.10; // 候補（candidate）水準。Fail Fast 判定にも使う
const DEFAULT_TRADE_USD: f64 = 65.0; // 約¥10,000（資金ルール内）
const DEFAULT_EVENT_WINDOW_SEC: u64 = 6 * 3600; // 検出後6時間がイベント窓
const DEFAULT_MAX_ACTIVE_EVENTS: usize = 6; // 同時測定上限（Paraswap 429 対策）
const DEFAULT_MIN_TVL_USD: f64 = 50_000.0; // 薄すぎるプールは $65 でも価格影響が支配的
const DEFAULT_MAX_TVL_USD: f64 = 5_000_000.0; // 大型プールは LP 離脱でも乖離しにくい
const DEFAULT_MIN_PREV_REWARD_PP: f64 = 5.0; // イベント前提: 直前 apyReward がこの pp 以上
const DEFAULT_REWARD_END_PP: f64 = 1.0; // apyReward がこの pp 以下に落ちたら「終了」
const DEFAULT_REWARD_CUT_DROP_PP: f64 = 5.0; // カット判定: 下落幅 pp
const DEFAULT_REWARD_CUT_DROP_REL: f64 = 0.5; // カット判定: 下落率（50%以上）
const DEFAULT_TVL_DROP_CUT_PCT: f64 = 10.0; // カット+LP離脱: TVL 下落率%
const DEFAULT_TVL_DROP_LP_EXIT_PCT: f64 = 25.0; // LP離脱単独: TVL 下落率%
const EVENT_COOLDOWN_SEC: u64 = 24 * 3600; // 同一プールの再イベントは24時間空ける
const EPISODE_GAP_SEC: u64 = 3600; // 同一ペアの再発を別エピソードと数える最小の途切れ
const MIN_COINS_CONFIDENCE: f64 = 0.5; // DefiLlama coins の価格信頼度下限（未満は測定しない）
const MIN_YIELDS_TOTAL_POOLS: usize = 10_000; // 部分データで「プール消失」を誤検出しない下限

const CSV_HEADER: &str = "timestamp,event_id,pool_id,chain,network,project,venue_dex,symbol,\
token_a,token_b,event_type,event_detected_ts,minutes_since_event,prev_apy_reward_pct,\
apy_reward_pct,reward_drop_pp,prev_tvl_usd,tvl_usd,tvl_drop_pct,apy_pct,apy_pct_1d_pp,\
trade_usd,start_token,direction,venue_out_raw,exit_back_raw,raw_spread_pct,gas_usd,gas_pct,\
roundtrip_net_pct,net_a_pct,net_b_pct,candidate,qualified,persist_60s_net_pct,\
persist_same_value,is_episode,source_type,venue_route,exit_route,quote_errors,error";

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
fn env_usize(key: &str, default: usize) -> usize {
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
fn env_string(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}
fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
fn cell(v: Option<f64>, decimals: usize) -> String {
    match v {
        Some(x) => format!("{:.*}", decimals, x),
        None => String::new(),
    }
}
fn clean(s: &str) -> String {
    s.replace(',', " ").replace('\n', " ")
}

#[derive(Clone, Debug)]
struct Config {
    threshold_pct: f64,
    candidate_pct: f64,
    trade_usd: f64,
    min_tvl_usd: f64,
    max_tvl_usd: f64,
    min_prev_reward_pp: f64,
    reward_end_pp: f64,
    reward_cut_drop_pp: f64,
    reward_cut_drop_rel: f64,
    tvl_drop_cut_pct: f64,
    tvl_drop_lp_exit_pct: f64,
}

#[derive(Clone, Debug)]
struct PoolSnapshot {
    pool_id: String,
    chain: String,
    network: u64,
    coins_slug: &'static str,
    project: String,
    venue_dex: &'static str,
    symbol: String,
    token_a: String,
    token_b: String,
    apy: Option<f64>,
    apy_reward: Option<f64>,
    apy_pct_1d: Option<f64>,
    tvl_usd: f64,
}

impl PoolSnapshot {
    /// エピソードの数え単位: チェーン＋ペア（同一ペアの複数プールで水増ししない）。
    fn pair_key(&self) -> String {
        let a = self.token_a.to_lowercase();
        let b = self.token_b.to_lowercase();
        if a <= b {
            format!("{}:{a}:{b}", self.network)
        } else {
            format!("{}:{b}:{a}", self.network)
        }
    }
}

/// DefiLlama yields の chain 名 -> (Paraswap network id, DefiLlama coins slug)。
/// Sonic(146) は Paraswap が "Invalid network" を返した実測（2026-12-20）のため対象外。
fn chain_network(chain: &str) -> Option<(u64, &'static str)> {
    match chain {
        "Ethereum" => Some((1, "ethereum")),
        "OP Mainnet" => Some((10, "optimism")),
        "BSC" => Some((56, "bsc")),
        "Polygon" => Some((137, "polygon")),
        "Base" => Some((8453, "base")),
        "Arbitrum" => Some((42161, "arbitrum")),
        "Avalanche" => Some((43114, "avax")),
        _ => None,
    }
}

/// yields project -> Paraswap includeDEXS 名。2026-12-20 に VM から curl 実測で
/// quote が返ったものだけを入れる（推測で入れない）。
/// - aero-slipstream は Base のみ実測。Paraswap 上では同じ Slipstream 系でも
///   プールにより aerodromeslipstream / aerocl の2名義で返るため両方を指定する
///   （2026-12-20 実測: USDC-METAC は aerocl のみ、WETH-VVV は両名義とも可）。
///   venue_dex 文字列の "|" は includeDEXS のカンマ区切りに変換する。
///   OP/Arbitrum の aero-slipstream は solidlyv3 経路が多段・大幅に不利な価格を
///   返したため対象外（単一プール価格として信用できない）。
/// - curve-dex / convex-finance / stake-dao-yield は Paraswap で対象ペアの
///   ルートが返らず（curve/curvev2 とも 404）、Ethereum ガスも重いため対象外。
/// - pendle-v2 は exp-013 の領分（PT 償還構造）なので対象外。
fn venue_dex_for(chain: &str, project: &str) -> Option<&'static str> {
    match project {
        "aero-slipstream" if chain == "Base" => Some("aerodromeslipstream|aerocl"),
        "uniswap-v3" => Some("uniswapv3"),
        "sushiswap-v3" => Some("sushiswapv3"),
        "pancakeswap-amm-v3" => Some("pancakeswapv3"),
        "camelot-v3" => Some("camelotv3"),
        _ => None,
    }
}

fn is_evm_address(s: &str) -> bool {
    s.len() == 42 && s.starts_with("0x") && s[2..].chars().all(|c| c.is_ascii_hexdigit())
}

/// yields /pools JSON から測定可能プールだけを抜く。
/// apyReward が null のプールも残す（null は「不明」であって 0 ではない。
/// イベント判定では prev_reward ゲートで弾かれる）。
/// 戻り値: (pool_id -> snapshot, 全プール総数)
fn parse_yields(body: &Value, cfg: &Config) -> (HashMap<String, PoolSnapshot>, usize) {
    let mut out: HashMap<String, PoolSnapshot> = HashMap::new();
    let rows = match body["data"].as_array() {
        Some(r) => r,
        None => return (out, 0),
    };
    let total = rows.len();
    for r in rows {
        let chain = match r["chain"].as_str() {
            Some(c) => c,
            None => continue,
        };
        let (network, coins_slug) = match chain_network(chain) {
            Some(v) => v,
            None => continue,
        };
        let project = r["project"].as_str().unwrap_or("");
        let venue_dex = match venue_dex_for(chain, project) {
            Some(d) => d,
            None => continue,
        };
        let tvl = match r["tvlUsd"].as_f64() {
            Some(t) if t >= cfg.min_tvl_usd && t <= cfg.max_tvl_usd => t,
            _ => continue,
        };
        let underlying: Vec<&str> = match r["underlyingTokens"].as_array() {
            Some(u) if u.len() == 2 => u.iter().filter_map(|x| x.as_str()).collect(),
            _ => continue,
        };
        if underlying.len() != 2
            || !is_evm_address(underlying[0])
            || !is_evm_address(underlying[1])
            || underlying[0].eq_ignore_ascii_case(underlying[1])
        {
            continue;
        }
        let pool_id = match r["pool"].as_str() {
            Some(p) if !p.is_empty() => p.to_string(),
            _ => continue,
        };
        out.insert(
            pool_id.clone(),
            PoolSnapshot {
                pool_id,
                chain: chain.to_string(),
                network,
                coins_slug,
                project: project.to_string(),
                venue_dex,
                symbol: r["symbol"].as_str().unwrap_or("").to_string(),
                token_a: underlying[0].to_string(),
                token_b: underlying[1].to_string(),
                apy: r["apy"].as_f64(),
                apy_reward: r["apyReward"].as_f64(),
                apy_pct_1d: r["apyPct1D"].as_f64(),
                tvl_usd: tvl,
            },
        );
    }
    (out, total)
}

fn tvl_drop_pct(prev_tvl: f64, now_tvl: f64) -> f64 {
    if prev_tvl <= 0.0 {
        0.0
    } else {
        (prev_tvl - now_tvl) / prev_tvl * 100.0
    }
}

/// イベント判定（判定前に固定）。now が None = プールが yields から消えた。
/// 前提: 直前 apyReward >= min_prev_reward_pp（報酬が実在したプールだけ）。
/// apyReward null は「不明」として終了扱いしない（ゼロ偽装禁止）。
fn detect_event(
    prev: &PoolSnapshot,
    now: Option<&PoolSnapshot>,
    cfg: &Config,
) -> Option<&'static str> {
    let prev_reward = prev.apy_reward?;
    if prev_reward < cfg.min_prev_reward_pp {
        return None;
    }
    let now = match now {
        None => return Some("pool_disappeared"),
        Some(n) => n,
    };
    let drop_tvl = tvl_drop_pct(prev.tvl_usd, now.tvl_usd);
    if let Some(now_reward) = now.apy_reward {
        if now_reward <= cfg.reward_end_pp {
            return Some("reward_end");
        }
        let drop_pp = prev_reward - now_reward;
        if drop_pp >= cfg.reward_cut_drop_pp
            && drop_pp / prev_reward >= cfg.reward_cut_drop_rel
            && drop_tvl >= cfg.tvl_drop_cut_pct
        {
            return Some("reward_cut_lp_exit");
        }
    }
    if drop_tvl >= cfg.tvl_drop_lp_exit_pct {
        return Some("lp_exit");
    }
    None
}

/// 出口込み往復 net%。売り戻し quote にはプール手数料・価格影響が内包される。
/// ガス2tx分だけ USD 建てで控除する。raw_spread（gross）= net + gas_pct。
fn roundtrip_net_pct(start_raw: u128, exit_back_raw: u128, gas_usd: f64, trade_usd: f64) -> f64 {
    (exit_back_raw as f64 / start_raw as f64 - 1.0) * 100.0 - gas_usd / trade_usd * 100.0
}

/// $trade_usd 相当の最小単位数量。価格・桁数が不正なら None（測定しない）。
fn amount_raw(trade_usd: f64, price_usd: f64, decimals: u32) -> Option<u128> {
    if !(price_usd > 0.0) || decimals > 36 {
        return None;
    }
    let v = trade_usd / price_usd * 10f64.powi(decimals as i32);
    if !(v >= 1.0) || v > 1e36 {
        return None;
    }
    Some(v.floor() as u128)
}

/// qualified の判定: イベント窓の中でのみ数える（型②専用）。
fn is_qualified(in_window: bool, net_pct: Option<f64>, threshold_pct: f64) -> bool {
    in_window && net_pct.map(|n| n >= threshold_pct).unwrap_or(false)
}

/// エピソード追跡: 同一ペアで persist 通過 qualified が EPISODE_GAP_SEC 以上
/// 途切れて再発したら別エピソード。連続行・短い途切れは二重に数えない。
#[derive(Default)]
struct EpisodeTracker {
    last_episode_ts: HashMap<String, u64>,
    total_episodes: u64,
}

impl EpisodeTracker {
    fn record(&mut self, ts: u64, pair_key: &str) -> bool {
        let is_new = match self.last_episode_ts.get(pair_key) {
            None => true,
            Some(&last) => ts.saturating_sub(last) > EPISODE_GAP_SEC,
        };
        self.last_episode_ts.insert(pair_key.to_string(), ts);
        if is_new {
            self.total_episodes += 1;
        }
        is_new
    }
}

#[derive(Clone)]
struct ActiveEvent {
    id: u64,
    pool: PoolSnapshot, // 検出時点（消失時は直前）のスナップショット
    event_type: &'static str,
    detected_ts: u64,
    prev_reward: Option<f64>,
    prev_tvl: f64,
}

struct Quote {
    dest: u128,
    gas_usd: f64,
    exchanges: String,
    pools: String,
    swaps: usize,
}

fn parse_paraswap(body: &Value) -> Result<Quote, String> {
    let route = &body["priceRoute"];
    let dest: u128 = route["destAmount"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| {
            body["error"]
                .as_str()
                .unwrap_or("destAmount missing")
                .to_string()
        })?;
    if dest == 0 {
        return Err("destAmount 0".to_string());
    }
    let gas_usd = route["gasCostUSD"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let mut exchanges: Vec<String> = Vec::new();
    let mut pools: Vec<String> = Vec::new();
    let mut swaps = 0usize;
    if let Some(best) = route["bestRoute"].as_array() {
        for leg in best {
            if let Some(sw) = leg["swaps"].as_array() {
                for s in sw {
                    swaps += 1;
                    if let Some(exs) = s["swapExchanges"].as_array() {
                        for ex in exs {
                            if let Some(name) = ex["exchange"].as_str() {
                                exchanges.push(name.to_string());
                            }
                            if let Some(ps) = ex["poolAddresses"].as_array() {
                                for p in ps {
                                    if let Some(p) = p.as_str() {
                                        pools.push(p.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(Quote {
        dest,
        gas_usd,
        exchanges: exchanges.join("+"),
        pools: pools.join("+"),
        swaps,
    })
}

#[allow(clippy::too_many_arguments)]
async fn fetch_quote(
    client: &reqwest::Client,
    base: &str,
    network: u64,
    src_token: &str,
    src_decimals: u32,
    dest_token: &str,
    dest_decimals: u32,
    amount: u128,
    include_dex: Option<&str>,
) -> Result<Quote, String> {
    let network_s = network.to_string();
    let src_dec_s = src_decimals.to_string();
    let dest_dec_s = dest_decimals.to_string();
    let amount_s = amount.to_string();
    let mut query: Vec<(&str, &str)> = vec![
        ("srcToken", src_token),
        ("srcDecimals", src_dec_s.as_str()),
        ("destToken", dest_token),
        ("destDecimals", dest_dec_s.as_str()),
        ("amount", amount_s.as_str()),
        ("side", "SELL"),
        ("network", network_s.as_str()),
        // 乖離そのものを測るため Paraswap の損失ガードで弾かせない
        // （既定では ESTIMATED_LOSS_GREATER_THAN_MAX_IMPACT で返らない。
        // 2026-12-20 実測: maxImpact=100 で venue quote が返る）
        ("maxImpact", "100"),
    ];
    let dex_param;
    if let Some(dex) = include_dex {
        dex_param = dex.replace('|', ",");
        query.push(("includeDEXS", dex_param.as_str()));
    }
    let resp = client
        .get(base)
        .query(&query)
        .send()
        .await
        .map_err(|e| format!("request: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| format!("body: {e}"))?;
    if !status.is_success() {
        if text.contains("No routes found") {
            return Err("no_route".to_string());
        }
        if text.contains("ESTIMATED_LOSS_GREATER_THAN_MAX_IMPACT") {
            return Err("max_impact".to_string());
        }
        return Err(format!("http {}", status.as_u16()));
    }
    let body: Value = serde_json::from_str(&text).map_err(|e| format!("json: {e}"))?;
    parse_paraswap(&body)
}

struct DirResult {
    net_pct: f64,
    gross_pct: f64,
    gas_usd: f64,
    venue_out: u128,
    exit_back: u128,
    venue_route: String,
    exit_route: String,
}

/// 1方向の往復: venue 限定で買い、アグリゲーター最良で売り戻す。
/// venue 経路が単一 swap・対象 DEX でなければ無効（多段経路の価格を
/// 「そのプールの価格」と偽らない）。
#[allow(clippy::too_many_arguments)]
async fn measure_direction(
    client: &reqwest::Client,
    paraswap_base: &str,
    pool: &PoolSnapshot,
    start_token: &str,
    start_decimals: u32,
    other_token: &str,
    other_decimals: u32,
    start_raw: u128,
    trade_usd: f64,
    quote_interval_ms: u64,
) -> Result<DirResult, String> {
    let entry = fetch_quote(
        client,
        paraswap_base,
        pool.network,
        start_token,
        start_decimals,
        other_token,
        other_decimals,
        start_raw,
        Some(pool.venue_dex),
    )
    .await
    .map_err(|e| format!("venue_entry:{e}"))?;
    let venue_ok = pool
        .venue_dex
        .split('|')
        .any(|d| entry.exchanges.eq_ignore_ascii_case(d));
    if entry.swaps != 1 || !venue_ok {
        return Err(format!(
            "venue_route_not_single:{} swaps={}",
            entry.exchanges, entry.swaps
        ));
    }
    tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
    let exit = fetch_quote(
        client,
        paraswap_base,
        pool.network,
        other_token,
        other_decimals,
        start_token,
        start_decimals,
        entry.dest,
        None,
    )
    .await
    .map_err(|e| format!("agg_exit:{e}"))?;
    let gas_usd = entry.gas_usd + exit.gas_usd;
    let net = roundtrip_net_pct(start_raw, exit.dest, gas_usd, trade_usd);
    Ok(DirResult {
        net_pct: net,
        gross_pct: net + gas_usd / trade_usd * 100.0,
        gas_usd,
        venue_out: entry.dest,
        exit_back: exit.dest,
        venue_route: format!("{}:{}", entry.exchanges, entry.pools),
        exit_route: format!("{}:{}", exit.exchanges, exit.pools),
    })
}

async fn fetch_yields(
    client: &reqwest::Client,
    url: &str,
    cfg: &Config,
) -> Result<(HashMap<String, PoolSnapshot>, usize), String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("yields request: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("yields http {}", resp.status().as_u16()));
    }
    let text = resp.text().await.map_err(|e| format!("yields body: {e}"))?;
    let body: Value = serde_json::from_str(&text).map_err(|e| format!("yields json: {e}"))?;
    let (pools, total) = parse_yields(&body, cfg);
    if total < MIN_YIELDS_TOTAL_POOLS {
        // 部分データの可能性がある間は消失検出も基準更新もしない
        return Err(format!(
            "yields total pools {total} < {MIN_YIELDS_TOTAL_POOLS} (partial data suspected)"
        ));
    }
    Ok((pools, total))
}

#[derive(Clone, Copy)]
struct CoinInfo {
    price_usd: f64,
    decimals: u32,
    confidence: f64,
}

/// DefiLlama coins で価格・桁数を一括取得。キーは小文字化して照合する。
async fn fetch_coins(
    client: &reqwest::Client,
    base: &str,
    keys: &[String],
) -> Result<HashMap<String, CoinInfo>, String> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let url = format!("{}{}", base, keys.join(","));
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("coins request: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("coins http {}", resp.status().as_u16()));
    }
    let text = resp.text().await.map_err(|e| format!("coins body: {e}"))?;
    let body: Value = serde_json::from_str(&text).map_err(|e| format!("coins json: {e}"))?;
    let mut out: HashMap<String, CoinInfo> = HashMap::new();
    if let Some(coins) = body["coins"].as_object() {
        for (k, v) in coins {
            if let (Some(price), Some(dec)) = (v["price"].as_f64(), v["decimals"].as_u64()) {
                out.insert(
                    k.to_lowercase(),
                    CoinInfo {
                        price_usd: price,
                        decimals: dec as u32,
                        confidence: v["confidence"].as_f64().unwrap_or(0.0),
                    },
                );
            }
        }
    }
    Ok(out)
}

fn blank_row(ts: u64) -> Vec<String> {
    let mut row = vec![String::new(); CSV_HEADER.split(',').count()];
    row[0] = ts.to_string();
    row
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 1440); // 72時間 × 20回/時間（180秒間隔）
    let interval_sec = env_u64("INTERVAL_SEC", 180);
    let cfg = Config {
        threshold_pct: env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT),
        candidate_pct: env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT),
        trade_usd: env_f64("TRADE_USD", DEFAULT_TRADE_USD),
        min_tvl_usd: env_f64("MIN_TVL_USD", DEFAULT_MIN_TVL_USD),
        max_tvl_usd: env_f64("MAX_TVL_USD", DEFAULT_MAX_TVL_USD),
        min_prev_reward_pp: env_f64("MIN_PREV_REWARD_PP", DEFAULT_MIN_PREV_REWARD_PP),
        reward_end_pp: env_f64("REWARD_END_PP", DEFAULT_REWARD_END_PP),
        reward_cut_drop_pp: env_f64("REWARD_CUT_DROP_PP", DEFAULT_REWARD_CUT_DROP_PP),
        reward_cut_drop_rel: env_f64("REWARD_CUT_DROP_REL", DEFAULT_REWARD_CUT_DROP_REL),
        tvl_drop_cut_pct: env_f64("TVL_DROP_CUT_PCT", DEFAULT_TVL_DROP_CUT_PCT),
        tvl_drop_lp_exit_pct: env_f64("TVL_DROP_LP_EXIT_PCT", DEFAULT_TVL_DROP_LP_EXIT_PCT),
    };
    let event_window_sec = env_u64("EVENT_WINDOW_SEC", DEFAULT_EVENT_WINDOW_SEC);
    let max_active = env_usize("MAX_ACTIVE_EVENTS", DEFAULT_MAX_ACTIVE_EVENTS).max(1);
    let yields_every = env_u64("YIELDS_EVERY_ROUNDS", 5).max(1); // 既定15分ごと
    let quote_interval_ms = env_u64("QUOTE_INTERVAL_MS", 3000);
    let persist_sec = env_u64("PERSIST_SEC", 60);
    let yields_url = env_string("YIELDS_URL", DEFAULT_YIELDS_URL);
    let paraswap_base = env_string("PARASWAP_BASE_URL", DEFAULT_PARASWAP_BASE);
    let coins_base = env_string("COINS_BASE_URL", DEFAULT_COINS_BASE);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!("exp-021 reward-end-lp-exit-lag: rounds={rounds} interval={interval_sec}s threshold(出口込み往復net)={}% candidate={}% trade=${} 窓{}h 同時上限{} -> {path}",
        cfg.threshold_pct, cfg.candidate_pct, cfg.trade_usd, event_window_sec / 3600, max_active);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60)) // yields /pools は約10MB・実測約9秒
        .user_agent("reward-end-lp-exit-lag/0.1")
        .build()
        .expect("client");

    let mut prev_snapshots: Option<HashMap<String, PoolSnapshot>> = None;
    let mut latest_snapshots: HashMap<String, PoolSnapshot> = HashMap::new();
    let mut active: Vec<ActiveEvent> = Vec::new();
    let mut last_event_ts: HashMap<String, u64> = HashMap::new();
    let mut next_event_id: u64 = 1;
    let mut tracker = EpisodeTracker::default();
    let mut persist_checks: u64 = 0;
    let mut persist_same: u64 = 0;
    let mut overflow_events: u64 = 0;
    let mut yields_error = String::new();

    for round in 1..=rounds {
        let ts = now_unix();

        // --- yields スキャンとイベント検出（既定15分ごと）---
        if (round - 1) % yields_every == 0 {
            match fetch_yields(&client, &yields_url, &cfg).await {
                Ok((fresh, total)) => {
                    yields_error = String::new();
                    if let Some(prev) = &prev_snapshots {
                        // 報酬下落幅の大きい順に同時上限へ入れる
                        let mut detected: Vec<(
                            f64,
                            &PoolSnapshot,
                            Option<&PoolSnapshot>,
                            &'static str,
                        )> = Vec::new();
                        for (pool_id, prev_pool) in prev.iter() {
                            let now_pool = fresh.get(pool_id);
                            if let Some(event_type) = detect_event(prev_pool, now_pool, &cfg) {
                                let drop_pp = prev_pool.apy_reward.unwrap_or(0.0)
                                    - now_pool.and_then(|n| n.apy_reward).unwrap_or(0.0);
                                detected.push((drop_pp, prev_pool, now_pool, event_type));
                            }
                        }
                        detected.sort_by(|a, b| {
                            b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal)
                        });
                        for (_, prev_pool, now_pool, event_type) in detected {
                            if active.iter().any(|e| e.pool.pool_id == prev_pool.pool_id) {
                                continue;
                            }
                            if let Some(&last) = last_event_ts.get(&prev_pool.pool_id) {
                                if ts.saturating_sub(last) < EVENT_COOLDOWN_SEC {
                                    continue;
                                }
                            }
                            if active.len() >= max_active {
                                overflow_events += 1;
                                println!("[{round}/{rounds}] ts={ts} ⚠️イベント上限超過で未測定: {} {} {}（累積{}件）",
                                    prev_pool.chain, prev_pool.symbol, event_type, overflow_events);
                                continue;
                            }
                            let pool = now_pool.cloned().unwrap_or_else(|| prev_pool.clone());
                            println!("[{round}/{rounds}] ts={ts} EVENT#{} {} {} {} type={} prev_reward={}pp reward={}pp prev_tvl=${:.0} tvl=${:.0}",
                                next_event_id, pool.chain, pool.project, pool.symbol, event_type,
                                cell(prev_pool.apy_reward, 2), cell(pool.apy_reward, 2),
                                prev_pool.tvl_usd, pool.tvl_usd);
                            last_event_ts.insert(prev_pool.pool_id.clone(), ts);
                            active.push(ActiveEvent {
                                id: next_event_id,
                                pool,
                                event_type,
                                detected_ts: ts,
                                prev_reward: prev_pool.apy_reward,
                                prev_tvl: prev_pool.tvl_usd,
                            });
                            next_event_id += 1;
                        }
                    } else {
                        println!("[{round}/{rounds}] ts={ts} yields初回スナップショット: 全{total}プール中 測定可能{}プール（基準のみ、イベントにしない）",
                            fresh.len());
                    }
                    prev_snapshots = Some(fresh.clone());
                    latest_snapshots = fresh;
                }
                Err(e) => {
                    // 失敗を「イベントなし」と読ませない。基準は更新せず ⚠️ を残す
                    yields_error = format!("⚠️{e}");
                    println!(
                        "[{round}/{rounds}] ts={ts} {yields_error}（基準スナップショット保持）"
                    );
                }
            }
        }

        // 窓を過ぎたイベントを外す
        active.retain(|e| ts <= e.detected_ts + event_window_sec);

        if active.is_empty() {
            // heartbeat: 「候補0件（取得成功）」と「データなし」を区別する行
            let mut row = blank_row(ts);
            row[10] = "none".to_string(); // event_type
            row[37] = SOURCE_TYPE.to_string();
            row[41] = clean(&yields_error);
            let _ = writeln!(file, "{}", row.join(","));
            println!(
                "[{round}/{rounds}] ts={ts} active_events=0 episodes={} overflow={}{}",
                tracker.total_episodes,
                overflow_events,
                if yields_error.is_empty() {
                    String::new()
                } else {
                    format!(" {yields_error}")
                }
            );
        } else {
            // 価格・桁数を一括取得（サイズ決め用）
            let mut coin_keys: Vec<String> = Vec::new();
            for e in &active {
                coin_keys.push(format!("{}:{}", e.pool.coins_slug, e.pool.token_a));
                coin_keys.push(format!("{}:{}", e.pool.coins_slug, e.pool.token_b));
            }
            let coins = match fetch_coins(&client, &coins_base, &coin_keys).await {
                Ok(c) => c,
                Err(e) => {
                    println!("[{round}/{rounds}] ts={ts} ⚠️coins取得失敗: {e}");
                    HashMap::new()
                }
            };

            for event in active.clone() {
                let pool = &event.pool;
                let latest = latest_snapshots.get(&pool.pool_id);
                let cur = latest.unwrap_or(pool);
                let in_window = ts <= event.detected_ts + event_window_sec;

                let mut quote_errors: Vec<String> = Vec::new();
                let mut errors: Vec<String> = Vec::new();
                if !yields_error.is_empty() {
                    errors.push(yields_error.clone());
                }
                if latest.is_none() && event.event_type != "pool_disappeared" {
                    errors.push("⚠️pool missing in latest yields".to_string());
                }

                let key_a = format!("{}:{}", pool.coins_slug, pool.token_a).to_lowercase();
                let key_b = format!("{}:{}", pool.coins_slug, pool.token_b).to_lowercase();
                let coin_a = coins.get(&key_a).copied();
                let coin_b = coins.get(&key_b).copied();

                let mut dir_a: Option<DirResult> = None; // A -> venue -> B -> agg -> A
                let mut dir_b: Option<DirResult> = None;
                match (coin_a, coin_b) {
                    (Some(a), Some(b))
                        if a.confidence >= MIN_COINS_CONFIDENCE
                            && b.confidence >= MIN_COINS_CONFIDENCE =>
                    {
                        let start_a = amount_raw(cfg.trade_usd, a.price_usd, a.decimals);
                        let start_b = amount_raw(cfg.trade_usd, b.price_usd, b.decimals);
                        match (start_a, start_b) {
                            (Some(sa), Some(sb)) => {
                                match measure_direction(
                                    &client,
                                    &paraswap_base,
                                    pool,
                                    &pool.token_a,
                                    a.decimals,
                                    &pool.token_b,
                                    b.decimals,
                                    sa,
                                    cfg.trade_usd,
                                    quote_interval_ms,
                                )
                                .await
                                {
                                    Ok(r) => dir_a = Some(r),
                                    Err(e) => {
                                        if e.contains("429") {
                                            tokio::time::sleep(Duration::from_secs(15)).await;
                                        }
                                        quote_errors.push(format!("a_to_b:{e}"));
                                    }
                                }
                                tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
                                match measure_direction(
                                    &client,
                                    &paraswap_base,
                                    pool,
                                    &pool.token_b,
                                    b.decimals,
                                    &pool.token_a,
                                    a.decimals,
                                    sb,
                                    cfg.trade_usd,
                                    quote_interval_ms,
                                )
                                .await
                                {
                                    Ok(r) => dir_b = Some(r),
                                    Err(e) => {
                                        if e.contains("429") {
                                            tokio::time::sleep(Duration::from_secs(15)).await;
                                        }
                                        quote_errors.push(format!("b_to_a:{e}"));
                                    }
                                }
                                tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
                            }
                            _ => errors.push("⚠️amount sizing failed (price/decimals)".to_string()),
                        }
                    }
                    _ => {
                        errors.push("⚠️coins price/decimals missing or low confidence".to_string())
                    }
                }

                // 良い方の方向を判定値にする（両方向とも出口込み）
                let (direction, chosen): (&str, Option<&DirResult>) = match (&dir_a, &dir_b) {
                    (Some(a), Some(b)) => {
                        if a.net_pct >= b.net_pct {
                            ("a_to_b", Some(a))
                        } else {
                            ("b_to_a", Some(b))
                        }
                    }
                    (Some(a), None) => ("a_to_b", Some(a)),
                    (None, Some(b)) => ("b_to_a", Some(b)),
                    (None, None) => ("", None),
                };
                let net = chosen.map(|c| c.net_pct);
                if net.is_none() {
                    errors.push("⚠️net missing (venue/agg quote不足)".to_string());
                }
                let candidate = in_window && net.map(|n| n >= cfg.candidate_pct).unwrap_or(false);
                let qualified = is_qualified(in_window, net, cfg.threshold_pct);

                // persist: qualified 時だけ60秒後に同方向を再測（stale 排除）
                let mut persist_net: Option<f64> = None;
                let mut persist_same_value = false;
                let mut is_episode = false;
                if qualified {
                    if let (Some(a), Some(b), Some(n)) = (coin_a, coin_b, net) {
                        tokio::time::sleep(Duration::from_secs(persist_sec)).await;
                        let (start_token, start_dec, other_token, other_dec, start_raw) =
                            if direction == "a_to_b" {
                                (
                                    &pool.token_a,
                                    a.decimals,
                                    &pool.token_b,
                                    b.decimals,
                                    amount_raw(cfg.trade_usd, a.price_usd, a.decimals),
                                )
                            } else {
                                (
                                    &pool.token_b,
                                    b.decimals,
                                    &pool.token_a,
                                    a.decimals,
                                    amount_raw(cfg.trade_usd, b.price_usd, b.decimals),
                                )
                            };
                        if let Some(sr) = start_raw {
                            match measure_direction(
                                &client,
                                &paraswap_base,
                                pool,
                                start_token,
                                start_dec,
                                other_token,
                                other_dec,
                                sr,
                                cfg.trade_usd,
                                quote_interval_ms,
                            )
                            .await
                            {
                                Ok(r) => {
                                    persist_net = Some(r.net_pct);
                                    persist_same_value = r.net_pct == n;
                                    persist_checks += 1;
                                    if persist_same_value {
                                        persist_same += 1;
                                    }
                                    if r.net_pct >= cfg.threshold_pct && !persist_same_value {
                                        is_episode = tracker.record(ts, &pool.pair_key());
                                    }
                                }
                                Err(e) => {
                                    quote_errors.push(format!("persist:{e}"));
                                    errors.push("⚠️persist quote failed".to_string());
                                }
                            }
                        }
                    }
                }

                let start_token = if direction == "a_to_b" {
                    pool.token_a.as_str()
                } else if direction == "b_to_a" {
                    pool.token_b.as_str()
                } else {
                    ""
                };
                let mut row = blank_row(ts);
                row[1] = event.id.to_string();
                row[2] = clean(&pool.pool_id);
                row[3] = clean(&pool.chain);
                row[4] = pool.network.to_string();
                row[5] = clean(&pool.project);
                row[6] = pool.venue_dex.to_string();
                row[7] = clean(&pool.symbol);
                row[8] = pool.token_a.clone();
                row[9] = pool.token_b.clone();
                row[10] = event.event_type.to_string();
                row[11] = event.detected_ts.to_string();
                row[12] = (ts.saturating_sub(event.detected_ts) / 60).to_string();
                row[13] = cell(event.prev_reward, 4);
                row[14] = cell(cur.apy_reward, 4);
                row[15] = cell(
                    match (event.prev_reward, cur.apy_reward) {
                        (Some(p), Some(c)) => Some(p - c),
                        _ => None,
                    },
                    4,
                );
                row[16] = format!("{:.0}", event.prev_tvl);
                row[17] = format!("{:.0}", cur.tvl_usd);
                row[18] = format!("{:.4}", tvl_drop_pct(event.prev_tvl, cur.tvl_usd));
                row[19] = cell(cur.apy, 4);
                row[20] = cell(cur.apy_pct_1d, 4);
                row[21] = format!("{:.2}", cfg.trade_usd);
                row[22] = start_token.to_string();
                row[23] = direction.to_string();
                row[24] = chosen.map(|c| c.venue_out.to_string()).unwrap_or_default();
                row[25] = chosen.map(|c| c.exit_back.to_string()).unwrap_or_default();
                row[26] = cell(chosen.map(|c| c.gross_pct), 4);
                row[27] = cell(chosen.map(|c| c.gas_usd), 6);
                row[28] = cell(chosen.map(|c| c.gas_usd / cfg.trade_usd * 100.0), 4);
                row[29] = cell(net, 4);
                row[30] = cell(dir_a.as_ref().map(|d| d.net_pct), 4);
                row[31] = cell(dir_b.as_ref().map(|d| d.net_pct), 4);
                row[32] = if candidate { "1".into() } else { "0".into() };
                row[33] = if qualified { "1".into() } else { "0".into() };
                row[34] = cell(persist_net, 4);
                row[35] = if persist_net.is_some() {
                    if persist_same_value {
                        "1".into()
                    } else {
                        "0".into()
                    }
                } else {
                    String::new()
                };
                row[36] = if is_episode { "1".into() } else { "0".into() };
                row[37] = SOURCE_TYPE.to_string();
                row[38] = clean(chosen.map(|c| c.venue_route.as_str()).unwrap_or(""));
                row[39] = clean(chosen.map(|c| c.exit_route.as_str()).unwrap_or(""));
                row[40] = clean(&quote_errors.join(";"));
                row[41] = clean(&errors.join(";"));
                let _ = writeln!(file, "{}", row.join(","));
                println!("[{round}/{rounds}] ts={ts} EVENT#{} {} {} {} dir={} raw_spread={}% net={}% candidate={} qualified={} persist={} episode={} 累積エピソード={}{}",
                    event.id, pool.chain, pool.symbol, event.event_type, direction,
                    cell(chosen.map(|c| c.gross_pct), 4), cell(net, 4),
                    if candidate { 1 } else { 0 }, if qualified { 1 } else { 0 },
                    cell(persist_net, 4), if is_episode { 1 } else { 0 },
                    tracker.total_episodes,
                    if errors.is_empty() { String::new() } else { format!(" {}", errors.join(";")) });
            }
        }
        let _ = file.flush();
        if round < rounds {
            // quote 取得・persist 待機の分だけ実間隔は伸びる（timestamp が正）
            tokio::time::sleep(Duration::from_secs(interval_sec)).await;
        }
    }
    let same_rate = if persist_checks > 0 {
        format!(
            "{:.1}%",
            persist_same as f64 / persist_checks as f64 * 100.0
        )
    } else {
        "n/a（persistチェック0件）".to_string()
    };
    println!("done episodes={} persist_checks={} persist_same={} same_rate={} overflow_events={} -> {path}",
        tracker.total_episodes, persist_checks, persist_same, same_rate, overflow_events);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg() -> Config {
        Config {
            threshold_pct: 0.40,
            candidate_pct: 0.10,
            trade_usd: 65.0,
            min_tvl_usd: 50_000.0,
            max_tvl_usd: 5_000_000.0,
            min_prev_reward_pp: 5.0,
            reward_end_pp: 1.0,
            reward_cut_drop_pp: 5.0,
            reward_cut_drop_rel: 0.5,
            tvl_drop_cut_pct: 10.0,
            tvl_drop_lp_exit_pct: 25.0,
        }
    }

    fn snap(reward: Option<f64>, tvl: f64) -> PoolSnapshot {
        PoolSnapshot {
            pool_id: "pool-1".to_string(),
            chain: "Base".to_string(),
            network: 8453,
            coins_slug: "base",
            project: "aero-slipstream".to_string(),
            venue_dex: "aerodromeslipstream|aerocl",
            symbol: "WETH-VVV".to_string(),
            token_a: "0x4200000000000000000000000000000000000006".to_string(),
            token_b: "0xacfE6019Ed1A7Dc6f7B508C02d1b04ec88cC21bf".to_string(),
            apy: reward,
            apy_reward: reward,
            apy_pct_1d: None,
            tvl_usd: tvl,
        }
    }

    #[test]
    fn event_detection_reward_end_and_lp_exit() {
        let cfg = test_cfg();
        // 報酬 40pp -> 0.5pp: 終了（TVL がまだ動いていなくても窓を開く）
        assert_eq!(
            detect_event(
                &snap(Some(40.0), 1_000_000.0),
                Some(&snap(Some(0.5), 990_000.0)),
                &cfg
            ),
            Some("reward_end")
        );
        // 報酬 40pp -> 15pp（-62.5%）＋ TVL -20%: カット+LP離脱
        assert_eq!(
            detect_event(
                &snap(Some(40.0), 1_000_000.0),
                Some(&snap(Some(15.0), 800_000.0)),
                &cfg
            ),
            Some("reward_cut_lp_exit")
        );
        // 報酬カットだけ（TVL 不変）はイベントにしない（APY の分母変動で誤発火させない）
        assert_eq!(
            detect_event(
                &snap(Some(40.0), 1_000_000.0),
                Some(&snap(Some(15.0), 1_000_000.0)),
                &cfg
            ),
            None
        );
        // 報酬維持でも TVL -30% は LP 離脱
        assert_eq!(
            detect_event(
                &snap(Some(40.0), 1_000_000.0),
                Some(&snap(Some(38.0), 700_000.0)),
                &cfg
            ),
            Some("lp_exit")
        );
        // プール消失
        assert_eq!(
            detect_event(&snap(Some(40.0), 1_000_000.0), None, &cfg),
            Some("pool_disappeared")
        );
        // 直前報酬が小さいプールは対象外
        assert_eq!(
            detect_event(
                &snap(Some(2.0), 1_000_000.0),
                Some(&snap(Some(0.0), 500_000.0)),
                &cfg
            ),
            None
        );
        // apyReward null は不明。終了と偽装しない（TVL も不変なら無イベント）
        assert_eq!(
            detect_event(
                &snap(Some(40.0), 1_000_000.0),
                Some(&snap(None, 1_000_000.0)),
                &cfg
            ),
            None
        );
        // 平常変動は無イベント
        assert_eq!(
            detect_event(
                &snap(Some(40.0), 1_000_000.0),
                Some(&snap(Some(39.0), 980_000.0)),
                &cfg
            ),
            None
        );
    }

    #[test]
    fn net_from_2026_12_20_base_snapshot() {
        // 実測: Base WETH-VVV、開始 0.0421 WETH -> aerodromeslipstream で
        // 2.177865 VVV -> アグリゲーター出口で 0.041688 WETH。
        // ガス合計 $0.002910 + $0.004581 = $0.007491（$65 建て）。
        let net = roundtrip_net_pct(
            42_100_000_000_000_000,
            41_688_289_121_645_017,
            0.007491,
            65.0,
        );
        assert!((net - (-0.9894)).abs() < 0.001, "net={net}");
        // 平常時は大きく負（合格ライン +0.40% には約1.39pp の乖離拡大が必要）
        assert!(net < -0.9);
    }

    #[test]
    fn qualified_requires_event_window() {
        assert!(is_qualified(true, Some(0.40), 0.40));
        // イベント窓外の大きな net は数えない（型②専用）
        assert!(!is_qualified(false, Some(0.80), 0.40));
        assert!(!is_qualified(true, Some(0.3999), 0.40));
        assert!(!is_qualified(true, None, 0.40));
    }

    #[test]
    fn episode_gap_prevents_row_inflation() {
        let mut tr = EpisodeTracker::default();
        let t0 = 1_797_743_000;
        assert!(tr.record(t0, "8453:a:b"));
        assert!(!tr.record(t0 + 180, "8453:a:b")); // 連続行は数えない
        assert!(!tr.record(t0 + 3600, "8453:a:b")); // 途切れ1時間ちょうどは同一
        assert!(tr.record(t0 + 3600 + 3601, "8453:a:b")); // 1時間超で再発 = 2件目
        assert!(tr.record(t0 + 7201, "8453:c:d")); // 別ペアは別件
        assert_eq!(tr.total_episodes, 3);
    }

    #[test]
    fn venue_mapping_only_verified() {
        assert_eq!(
            venue_dex_for("Base", "aero-slipstream"),
            Some("aerodromeslipstream|aerocl")
        );
        // OP/Arbitrum の aero-slipstream は solidlyv3 経路品質のため対象外
        assert_eq!(venue_dex_for("OP Mainnet", "aero-slipstream"), None);
        assert_eq!(venue_dex_for("Arbitrum", "aero-slipstream"), None);
        assert_eq!(venue_dex_for("Ethereum", "uniswap-v3"), Some("uniswapv3"));
        assert_eq!(venue_dex_for("Ethereum", "curve-dex"), None);
        assert_eq!(venue_dex_for("Base", "pendle-v2"), None);
        assert_eq!(chain_network("Sonic"), None);
        assert_eq!(chain_network("Base"), Some((8453, "base")));
    }

    #[test]
    fn parse_yields_filters_universe() {
        let cfg = test_cfg();
        let body: Value = serde_json::from_str(
            r#"{"status":"success","data":[
          {"chain":"Base","project":"aero-slipstream","symbol":"WETH-VVV","pool":"p1",
           "apy":200.1,"apyReward":197.8,"apyPct1D":50.9,"tvlUsd":2723148,
           "underlyingTokens":["0x4200000000000000000000000000000000000006",
                               "0xacfE6019Ed1A7Dc6f7B508C02d1b04ec88cC21bf"]},
          {"chain":"Base","project":"aero-slipstream","symbol":"THIN","pool":"p2",
           "apy":10.0,"apyReward":10.0,"apyPct1D":0.0,"tvlUsd":1000,
           "underlyingTokens":["0x4200000000000000000000000000000000000006",
                               "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"]},
          {"chain":"Ethereum","project":"curve-dex","symbol":"USDC-USDT","pool":"p3",
           "apy":1.3,"apyReward":1.19,"apyPct1D":0.0,"tvlUsd":4807162,
           "underlyingTokens":["0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48",
                               "0xdac17f958d2ee523a2206206994597c13d831ec7"]},
          {"chain":"Base","project":"aero-slipstream","symbol":"BADADDR","pool":"p4",
           "apy":10.0,"apyReward":10.0,"apyPct1D":0.0,"tvlUsd":500000,
           "underlyingTokens":["0x1234","0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"]}
        ]}"#,
        )
        .unwrap();
        let (pools, total) = parse_yields(&body, &cfg);
        assert_eq!(total, 4);
        assert_eq!(pools.len(), 1); // 薄い / curve / 不正アドレスは除外
        assert_eq!(pools["p1"].venue_dex, "aerodromeslipstream|aerocl");
        assert_eq!(pools["p1"].apy_reward, Some(197.8));
    }

    #[test]
    fn amount_sizing() {
        // $65 / $1543.77 の WETH（18桁）
        let v = amount_raw(65.0, 1543.77, 18).unwrap();
        assert!((v as f64 / 1e18 - 0.0421).abs() < 0.0001);
        // USDC 6桁
        assert_eq!(amount_raw(65.0, 1.0, 6), Some(65_000_000));
        // 不正な価格・桁数は測定しない
        assert_eq!(amount_raw(65.0, 0.0, 18), None);
        assert_eq!(amount_raw(65.0, -1.0, 18), None);
        assert_eq!(amount_raw(65.0, 1.0, 99), None);
    }

    #[test]
    fn csv_header_has_required_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 42);
        assert_eq!(blank_row(1).len(), 42);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
            "source_type",
            "event_type",
            "candidate",
            "qualified",
            "persist_60s_net_pct",
            "persist_same_value",
            "is_episode",
            "error",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
    }
}
