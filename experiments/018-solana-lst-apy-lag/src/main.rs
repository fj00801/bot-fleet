// 実験018: Solana LST/DeFi報酬APY急変後の価格追随遅れモニター（型②専用）
// 仮説: LST のステーキング/報酬 APY が急変すると、需要（APY上昇時）または
// 売り圧（APY低下時）が先に一部の DEX プールへ入り、追随の遅いプールとの間に
// venue 間価格差が一時的に開く。遅いプールで買い、速いプールで売る
// クロス venue 往復（出口込み net）でその差が取れるかを測る。
//
// 測り方（1ラウンド = 対象6 LST × 1行、既定300秒間隔）:
//   1. DefiLlama yields（無料・鍵なし、既定30分ごとに更新）で各 LST の
//      ステーキング APY と apyPct1D（24h変化、pp）を取得し、APY急変
//      イベント窓（event_active）を判定する。あわせて同 mint 単独預入の
//      DeFi プール（TVL $500k以上）の最大 apyReward も記録する。
//   2. Jupiter quote を venue 指定（dexes= + onlyDirectRoutes=true）で取り、
//      1.1 SOL（≒$65）で各 venue の買い outAmount を比べる。
//      raw_spread_pct = (最良買い / 最悪買い - 1) * 100（venue 間分散、併記義務）
//   3. 最良買いの受取量をそのまま各 venue で売り戻し、最良の出口で
//      roundtrip_net_pct = (売り戻し SOL / 開始 SOL - 1) * 100 - ガス前提%
//      を計算する（判定値・出口込み）。買い・売りとも venue 指定の
//      直接プール quote なので source_type=pool_quote。
//
// 合格の形: event_active かつ roundtrip_net_pct >= +0.25% のエピソードが
// 14日で3件以上。エピソードは同一 LST で qualified が1時間以上途切れて
// 再発した場合に別件として数える（行数で水増ししない）。
// 終了条件: 開始7日時点で qualified エピソード0件なら終了。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 4032回 × 300秒 = 14日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_YIELDS_URL: &str = "https://yields.llama.fi/pools";
const DEFAULT_QUOTE_URL: &str = "https://lite-api.jup.ag/swap/v1/quote";
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
const SOURCE_TYPE: &str = "pool_quote";

// ---- 前提値・閾値（env で上書き可。DESIGN.md に根拠）----
const DEFAULT_START_LAMPORTS: u64 = 1_100_000_000; // 1.1 SOL（2026-12-20 実測 SOL $59.36 で ≒$65）
const DEFAULT_THRESHOLD_PCT: f64 = 0.25; // 合格の形: 出口込み net +0.25%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.10; // 候補（candidate）水準
const DEFAULT_GAS_PCT: f64 = 0.02; // 往復2txのガス前提（$65想定。実測でなく前提）
const DEFAULT_EVENT_APY_1D_PP: f64 = 0.10; // |apyPct1D| がこの pp 以上で急変イベント
const DEFAULT_EVENT_DELTA_PP: f64 = 0.05; // 前回 yields 更新からの APY 変化がこの pp 以上でも急変
const DEFAULT_EVENT_WINDOW_SEC: u64 = 6 * 3600; // 検出後6時間はイベント窓
const APY_STALE_LIMIT_SEC: u64 = 2 * 3600; // yields が2時間以上古ければイベント無効＋⚠️
const EPISODE_GAP_SEC: u64 = 3600; // 同一LSTの再発を別エピソードと数える最小の途切れ
const REWARD_MIN_TVL_USD: f64 = 500_000.0; // DeFi報酬プールの流動性フィルター

const CSV_HEADER: &str = "timestamp,target,mint,apy_pct,apy_base_pct,apy_reward_pct,\
defi_reward_apy_pct,defi_reward_project,apy_pct_1d_pp,apy_pct_7d_pp,\
apy_delta_refresh_pp,apy_tvl_usd,apy_age_min,event_active,event_direction,\
start_sol_lamports,best_buy_venue,best_buy_out,worst_buy_venue,worst_buy_out,\
raw_spread_pct,best_sell_venue,best_sell_back_lamports,roundtrip_net_pct,\
gas_pct_premise,candidate,qualified,net_ge_threshold,is_episode,source_type,\
quote_errors,error";

struct Target {
    name: &'static str,
    mint: &'static str,
    // DefiLlama yields のステーキングプール特定（project, symbol）
    yields_project: &'static str,
    yields_symbol: &'static str,
    // 2026-12-20 実測で直接ルートが取れた venue（Jupiter dexes ラベル）
    venues: &'static [&'static str],
}

// mint は DefiLlama yields の underlyingTokens / kamino-lend 行で確認済み
// （2026-12-20）。venue は同日 Jupiter quote 実測でルート有りを確認したもの。
const TARGETS: &[Target] = &[
    Target {
        name: "jitoSOL",
        mint: "J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn",
        yields_project: "jito-liquid-staking",
        yields_symbol: "JITOSOL",
        venues: &["Raydium CLMM", "Meteora DLMM", "Meteora", "Sanctum"],
    },
    Target {
        name: "mSOL",
        mint: "mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So",
        yields_project: "marinade-liquid-staking",
        yields_symbol: "MSOL",
        venues: &["Orca V2", "Raydium CLMM", "Meteora", "Sanctum"],
    },
    Target {
        name: "bSOL",
        mint: "bSo13r4TkiE4KumL71LsHTPpL2euBYLFx6h9HP3piy1",
        yields_project: "blazestake",
        yields_symbol: "BSOL",
        venues: &["Meteora", "Sanctum"],
    },
    Target {
        name: "INF",
        mint: "5oVNBeEEQvYi1cX3ir8Dx5n1P7pdxydbGF2X4TxVusJm",
        yields_project: "sanctum-infinity",
        yields_symbol: "INF",
        venues: &["Meteora DLMM", "Meteora", "Sanctum Infinity"],
    },
    Target {
        name: "JupSOL",
        mint: "jupSoLaHXQiZZTSfEWMTRRgpnyFm8f6sZdosWBjx93v",
        yields_project: "jupiter-staked-sol",
        yields_symbol: "JUPSOL",
        venues: &["Whirlpool", "Meteora DLMM", "Sanctum", "Sanctum Infinity"],
    },
    Target {
        name: "dSOL",
        mint: "Dso1bDeDjCQxTrWHqUUi63oBvV7Mdm6WaobLbQ7gnPQ",
        yields_project: "drift-staked-sol",
        yields_symbol: "DSOL",
        venues: &["Sanctum", "Sanctum Infinity"],
    },
];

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

/// venue 間分散（買い outAmount の最良/最悪）。コスト控除前の raw_spread。
fn raw_spread_pct(best_buy_out: u64, worst_buy_out: u64) -> f64 {
    (best_buy_out as f64 / worst_buy_out as f64 - 1.0) * 100.0
}

/// 出口込み往復 net。売り戻し quote にはプール手数料・価格影響が内包される。
/// ガスだけ前提%を控除する。
fn roundtrip_net_pct(start_lamports: u64, sell_back_lamports: u64, gas_pct: f64) -> f64 {
    (sell_back_lamports as f64 / start_lamports as f64 - 1.0) * 100.0 - gas_pct
}

/// APY急変イベントの判定。戻り値は方向（"up"/"down"）。急変でなければ None。
/// apy_pct_1d_pp は DefiLlama の24h変化（pp）、delta_refresh_pp は前回更新比。
fn event_direction(
    apy_pct_1d_pp: Option<f64>,
    delta_refresh_pp: Option<f64>,
    event_1d_pp: f64,
    event_delta_pp: f64,
) -> Option<&'static str> {
    // 両方発火したら変化量の大きい方の符号を方向とする
    let mut best: Option<(f64, &'static str)> = None;
    if let Some(v) = apy_pct_1d_pp {
        if v.abs() >= event_1d_pp {
            best = Some((v.abs(), if v >= 0.0 { "up" } else { "down" }));
        }
    }
    if let Some(v) = delta_refresh_pp {
        if v.abs() >= event_delta_pp && best.map(|(m, _)| v.abs() > m).unwrap_or(true) {
            best = Some((v.abs(), if v >= 0.0 { "up" } else { "down" }));
        }
    }
    best.map(|(_, d)| d)
}

/// 合格行の判定: APY急変イベント窓の中でのみ数える（型②専用）。
/// イベント外の net は net_ge_threshold 列に残し、再集計できるようにする。
fn is_qualified(event_active: bool, net_pct: Option<f64>, threshold_pct: f64) -> bool {
    event_active && net_pct.map(|n| n >= threshold_pct).unwrap_or(false)
}

/// エピソード追跡: 同一 LST で qualified が EPISODE_GAP_SEC 以上途切れて
/// 再発したら別エピソード。連続行・短い途切れの再発は二重に数えない。
#[derive(Default)]
struct EpisodeTracker {
    last_qualified_ts: HashMap<String, u64>,
    total_episodes: u64,
}

impl EpisodeTracker {
    /// qualified 行を記録し、新規エピソードなら true を返す。
    fn record(&mut self, ts: u64, target: &str) -> bool {
        let is_new = match self.last_qualified_ts.get(target) {
            None => true,
            Some(&last) => ts.saturating_sub(last) > EPISODE_GAP_SEC,
        };
        self.last_qualified_ts.insert(target.to_string(), ts);
        if is_new {
            self.total_episodes += 1;
        }
        is_new
    }
}

#[derive(Clone, Default)]
struct ApyInfo {
    apy: Option<f64>,
    apy_base: Option<f64>,
    apy_reward: Option<f64>,
    apy_pct_1d: Option<f64>,
    apy_pct_7d: Option<f64>,
    tvl_usd: Option<f64>,
    defi_reward_apy: Option<f64>,
    defi_reward_project: String,
}

/// DefiLlama yields /pools の JSON から対象 LST の APY 情報を抜く。
/// 見つからない対象は空の ApyInfo（呼び出し側で ⚠️ 表示。ゼロで偽装しない）。
fn parse_yields(body: &Value) -> HashMap<&'static str, ApyInfo> {
    let mut out: HashMap<&'static str, ApyInfo> = HashMap::new();
    let rows = match body["data"].as_array() {
        Some(r) => r,
        None => return out,
    };
    for t in TARGETS {
        let mut info = ApyInfo::default();
        for r in rows {
            if r["chain"].as_str() != Some("Solana") {
                continue;
            }
            // ステーキングプール本体
            if r["project"].as_str() == Some(t.yields_project)
                && r["symbol"].as_str() == Some(t.yields_symbol)
            {
                info.apy = r["apy"].as_f64();
                info.apy_base = r["apyBase"].as_f64();
                info.apy_reward = r["apyReward"].as_f64();
                info.apy_pct_1d = r["apyPct1D"].as_f64();
                info.apy_pct_7d = r["apyPct7D"].as_f64();
                info.tvl_usd = r["tvlUsd"].as_f64();
                continue;
            }
            // DeFi報酬: 同 mint 単独預入・TVL フィルター通過プールの最大 apyReward
            let underlying = r["underlyingTokens"].as_array();
            let single = underlying
                .map(|u| u.len() == 1 && u[0].as_str() == Some(t.mint))
                .unwrap_or(false);
            if single {
                if let (Some(reward), Some(tvl)) = (r["apyReward"].as_f64(), r["tvlUsd"].as_f64()) {
                    if tvl >= REWARD_MIN_TVL_USD
                        && reward > 0.0
                        && reward > info.defi_reward_apy.unwrap_or(f64::MIN)
                    {
                        info.defi_reward_apy = Some(reward);
                        info.defi_reward_project = r["project"].as_str().unwrap_or("").to_string();
                    }
                }
            }
        }
        out.insert(t.name, info);
    }
    out
}

async fn fetch_yields(
    client: &reqwest::Client,
    url: &str,
) -> Result<HashMap<&'static str, ApyInfo>, String> {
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
    let parsed = parse_yields(&body);
    if parsed.values().all(|i| i.apy.is_none()) {
        return Err("yields: no target pools found".to_string());
    }
    Ok(parsed)
}

/// venue 指定の直接プール quote。成功時は outAmount（最小単位）。
async fn fetch_quote(
    client: &reqwest::Client,
    url: &str,
    input_mint: &str,
    output_mint: &str,
    amount: u64,
    venue: &str,
) -> Result<u64, String> {
    let amount_s = amount.to_string();
    let resp = client
        .get(url)
        .query(&[
            ("inputMint", input_mint),
            ("outputMint", output_mint),
            ("amount", amount_s.as_str()),
            ("slippageBps", "50"),
            ("onlyDirectRoutes", "true"),
            ("dexes", venue),
        ])
        .send()
        .await
        .map_err(|e| format!("request: {e}"))?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| format!("body: {e}"))?;
    if !status.is_success() {
        // NO_ROUTES_FOUND（その venue に直接プールが無い）は想定内。
        // 呼び出し側で quote_errors 列に残し、error 列とは分ける。
        if body.contains("NO_ROUTES_FOUND") {
            return Err("no_route".to_string());
        }
        return Err(format!("http {}", status.as_u16()));
    }
    let v: Value = serde_json::from_str(&body).map_err(|e| format!("json: {e}"))?;
    let out: u64 = v["outAmount"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "outAmount missing".to_string())?;
    if out == 0 {
        return Err("outAmount 0".to_string());
    }
    Ok(out)
}

struct TargetState {
    apy: ApyInfo,
    apy_fetched_ts: Option<u64>,
    apy_delta_refresh_pp: Option<f64>,
    event_until_ts: u64,
    event_direction: &'static str,
    yields_error: String,
}

impl Default for TargetState {
    fn default() -> Self {
        TargetState {
            apy: ApyInfo::default(),
            apy_fetched_ts: None,
            apy_delta_refresh_pp: None,
            event_until_ts: 0,
            event_direction: "none",
            yields_error: String::new(),
        }
    }
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 4032); // 14日 × 288回/日（300秒間隔）
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let gas_pct = env_f64("GAS_PCT", DEFAULT_GAS_PCT);
    let start_lamports = env_u64("START_SOL_LAMPORTS", DEFAULT_START_LAMPORTS);
    let event_1d_pp = env_f64("EVENT_APY_1D_PP", DEFAULT_EVENT_APY_1D_PP);
    let event_delta_pp = env_f64("EVENT_DELTA_PP", DEFAULT_EVENT_DELTA_PP);
    let event_window_sec = env_u64("EVENT_WINDOW_SEC", DEFAULT_EVENT_WINDOW_SEC);
    let yields_every = env_u64("YIELDS_EVERY_ROUNDS", 6).max(1); // 既定30分ごと
    let quote_interval_ms = env_u64("QUOTE_INTERVAL_MS", 1200);
    let yields_url = env_string("YIELDS_URL", DEFAULT_YIELDS_URL);
    let quote_url = env_string("JUP_QUOTE_URL", DEFAULT_QUOTE_URL);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!("exp-018 solana-lst-apy-lag: rounds={rounds} interval={interval_sec}s threshold(出口込みnet)={threshold}% start={}SOL gas前提={gas_pct}% event: |apyPct1D|>={event_1d_pp}pp or |Δrefresh|>={event_delta_pp}pp 窓{}h -> {path}",
        start_lamports as f64 / 1e9, event_window_sec / 3600);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60)) // yields /pools は約10MB・実測約11秒
        .user_agent("solana-lst-apy-lag/0.1")
        .build()
        .expect("client");

    let mut states: HashMap<&'static str, TargetState> = HashMap::new();
    let mut tracker = EpisodeTracker::default();

    for round in 1..=rounds {
        let ts = now_unix();

        // --- APY 更新（既定30分ごと。失敗しても quote 測定は止めない）---
        if (round - 1) % yields_every == 0 {
            match fetch_yields(&client, &yields_url).await {
                Ok(fresh) => {
                    for t in TARGETS {
                        let st = states.entry(t.name).or_default();
                        let info = fresh.get(t.name).cloned().unwrap_or_default();
                        if info.apy.is_none() {
                            // 対象プールが yields から消えた/改名した可能性。⚠️可視化
                            st.yields_error = format!(
                                "⚠️yields pool missing: {}/{}",
                                t.yields_project, t.yields_symbol
                            );
                            println!("[{round}/{rounds}] ts={ts} {} {}", t.name, st.yields_error);
                            continue;
                        }
                        st.apy_delta_refresh_pp = match (info.apy, st.apy.apy) {
                            (Some(new), Some(old)) => Some(new - old),
                            _ => None,
                        };
                        if let Some(dir) = event_direction(
                            info.apy_pct_1d,
                            st.apy_delta_refresh_pp,
                            event_1d_pp,
                            event_delta_pp,
                        ) {
                            if ts > st.event_until_ts {
                                println!("[{round}/{rounds}] ts={ts} APY急変イベント {} 方向={dir} apy={} apyPct1D={}pp Δrefresh={}pp",
                                    t.name, cell(info.apy, 3), cell(info.apy_pct_1d, 3), cell(st.apy_delta_refresh_pp, 3));
                            }
                            st.event_until_ts = ts + event_window_sec;
                            st.event_direction = dir;
                        }
                        st.apy = info;
                        st.apy_fetched_ts = Some(ts);
                        st.yields_error = String::new();
                    }
                }
                Err(e) => {
                    // 失敗を「APY変化なし」と読ませない。直近値を使い続け、
                    // 古さ（apy_age_min）と ⚠️ を全行に残す。
                    println!("[{round}/{rounds}] ts={ts} ⚠️ yields取得失敗: {e}（直近APYで継続）");
                    for t in TARGETS {
                        states.entry(t.name).or_default().yields_error = format!("⚠️{e}");
                    }
                }
            }
        }

        // --- quote 測定（対象ごと: 全venue買い → 最良買い量を全venueで売り戻し）---
        for t in TARGETS {
            let st = states.entry(t.name).or_default();
            let apy_age_sec = st.apy_fetched_ts.map(|f| ts.saturating_sub(f));
            let apy_stale = apy_age_sec.map(|a| a > APY_STALE_LIMIT_SEC).unwrap_or(true);
            let event_active = !apy_stale && ts <= st.event_until_ts;
            let direction = if event_active {
                st.event_direction
            } else {
                "none"
            };

            let mut quote_errors: Vec<String> = Vec::new();
            let mut buys: Vec<(&str, u64)> = Vec::new();
            for venue in t.venues {
                match fetch_quote(&client, &quote_url, SOL_MINT, t.mint, start_lamports, venue)
                    .await
                {
                    Ok(out) => buys.push((venue, out)),
                    Err(e) => {
                        if e.contains("429") {
                            // rate limit 直後は追加バックオフ（exp-011 の教訓）
                            tokio::time::sleep(Duration::from_secs(15)).await;
                        }
                        quote_errors.push(format!("buy:{venue}:{e}"));
                    }
                }
                tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
            }

            let mut best_buy: Option<(&str, u64)> = None;
            let mut worst_buy: Option<(&str, u64)> = None;
            let mut best_sell: Option<(&str, u64)> = None;
            if let (Some(&b), Some(&w)) = (
                buys.iter().max_by_key(|(_, o)| *o),
                buys.iter().min_by_key(|(_, o)| *o),
            ) {
                best_buy = Some(b);
                worst_buy = Some(w);
                for venue in t.venues {
                    match fetch_quote(&client, &quote_url, t.mint, SOL_MINT, b.1, venue).await {
                        Ok(back) => {
                            if best_sell.map(|(_, x)| back > x).unwrap_or(true) {
                                best_sell = Some((venue, back));
                            }
                        }
                        Err(e) => {
                            if e.contains("429") {
                                tokio::time::sleep(Duration::from_secs(15)).await;
                            }
                            quote_errors.push(format!("sell:{venue}:{e}"));
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
                }
            }

            let raw = match (best_buy, worst_buy) {
                (Some((_, b)), Some((_, w))) if buys.len() >= 2 => Some(raw_spread_pct(b, w)),
                _ => None,
            };
            let net = best_sell.map(|(_, back)| roundtrip_net_pct(start_lamports, back, gas_pct));
            let qualified = is_qualified(event_active, net, threshold);
            let is_episode = qualified && tracker.record(ts, t.name);
            let candidate = event_active && net.map(|n| n >= candidate_pct).unwrap_or(false);
            let net_ge = net.map(|n| n >= threshold).unwrap_or(false);

            // error 列: 測定不能・APY陳腐化だけ（venue個別の no_route は quote_errors 側）
            let mut errors: Vec<String> = Vec::new();
            if net.is_none() {
                errors.push("⚠️net missing (buy/sell quote不足)".to_string());
            }
            if apy_stale {
                errors.push("⚠️apy stale/missing".to_string());
            }
            if !st.yields_error.is_empty() {
                errors.push(st.yields_error.clone());
            }

            let _ = writeln!(
                file,
                "{ts},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:.4},{},{},{},{},{SOURCE_TYPE},{},{}",
                t.name,
                t.mint,
                cell(st.apy.apy, 5),
                cell(st.apy.apy_base, 5),
                cell(st.apy.apy_reward, 5),
                cell(st.apy.defi_reward_apy, 5),
                st.apy.defi_reward_project,
                cell(st.apy.apy_pct_1d, 5),
                cell(st.apy.apy_pct_7d, 5),
                cell(st.apy_delta_refresh_pp, 5),
                cell(st.apy.tvl_usd, 0),
                apy_age_sec.map(|a| (a / 60).to_string()).unwrap_or_default(),
                if event_active { 1 } else { 0 },
                direction,
                start_lamports,
                best_buy.map(|(v, _)| v).unwrap_or(""),
                best_buy.map(|(_, o)| o.to_string()).unwrap_or_default(),
                worst_buy.map(|(v, _)| v).unwrap_or(""),
                worst_buy.map(|(_, o)| o.to_string()).unwrap_or_default(),
                cell(raw, 4),
                best_sell.map(|(v, _)| v).unwrap_or(""),
                best_sell.map(|(_, o)| o.to_string()).unwrap_or_default(),
                cell(net, 4),
                gas_pct,
                if candidate { 1 } else { 0 },
                if qualified { 1 } else { 0 },
                if net_ge { 1 } else { 0 },
                if is_episode { 1 } else { 0 },
                quote_errors.join(";").replace(',', " "),
                errors.join(";").replace(',', " "),
            );
            println!(
                "[{round}/{rounds}] ts={ts} {} apy={}% pct1d={}pp event={}({}) raw_spread={}% net={}% buy={} sell={} qualified={} 累積エピソード={}{}",
                t.name,
                cell(st.apy.apy, 3),
                cell(st.apy.apy_pct_1d, 3),
                if event_active { 1 } else { 0 },
                direction,
                cell(raw, 4),
                cell(net, 4),
                best_buy.map(|(v, _)| v).unwrap_or("-"),
                best_sell.map(|(v, _)| v).unwrap_or("-"),
                if qualified { 1 } else { 0 },
                tracker.total_episodes,
                if errors.is_empty() { String::new() } else { format!(" {}", errors.join(";")) },
            );
            if is_episode {
                println!(
                    "  EPISODE {} 出口込みnet {}%（累積{}件、合格の形は14日で3件以上）",
                    t.name,
                    cell(net, 4),
                    tracker.total_episodes
                );
            }
        }
        let _ = file.flush();
        if round < rounds {
            // quote 取得に要した時間は間隔から差し引かない（単純化。実間隔は
            // INTERVAL_SEC + 取得時間。timestamp が正なので集計に影響しない）
            tokio::time::sleep(Duration::from_secs(interval_sec)).await;
        }
    }
    println!("done episodes={} -> {path}", tracker.total_episodes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_and_net_from_2026_12_20_snapshot() {
        // 実測: INF 買い最良 748,951,365（Meteora DLMM）/ 最悪 746,400,042（Meteora）
        let raw = raw_spread_pct(748_951_365, 746_400_042);
        assert!((raw - 0.3418).abs() < 0.0001, "raw={raw}");
        // 実測: jitoSOL 最良買い→Meteora 売り戻し 1,099,827,474 / 開始 1.1 SOL
        // ガス前提 0.02% を引いて net は約 -0.036%
        let net = roundtrip_net_pct(1_100_000_000, 1_099_827_474, 0.02);
        assert!((net - (-0.0357)).abs() < 0.0001, "net={net}");
        // 平常時は負（合格ライン +0.25% には遠い）ことの固定
        assert!(net < 0.0);
    }

    #[test]
    fn event_thresholds_and_direction() {
        // 2026-12-20 実測: jitoSOL apyPct1D +0.12pp は急変（up）
        assert_eq!(event_direction(Some(0.12), None, 0.10, 0.05), Some("up"));
        // mSOL -0.124pp は急変（down）
        assert_eq!(
            event_direction(Some(-0.124), None, 0.10, 0.05),
            Some("down")
        );
        // INF -0.035pp / JupSOL -0.008pp は平常
        assert_eq!(event_direction(Some(-0.035), Some(0.01), 0.10, 0.05), None);
        // 境界: ちょうど閾値は急変
        assert_eq!(event_direction(Some(0.10), None, 0.10, 0.05), Some("up"));
        assert_eq!(event_direction(None, Some(-0.05), 0.10, 0.05), Some("down"));
        // 両方発火したら大きい方の符号
        assert_eq!(
            event_direction(Some(0.11), Some(-0.20), 0.10, 0.05),
            Some("down")
        );
        // データ無しは急変にしない（⚠️側で可視化する）
        assert_eq!(event_direction(None, None, 0.10, 0.05), None);
    }

    #[test]
    fn qualified_requires_event_window() {
        assert!(is_qualified(true, Some(0.25), 0.25));
        assert!(is_qualified(true, Some(0.40), 0.25));
        // イベント外の大きな net は qualified に数えない（型②専用）
        assert!(!is_qualified(false, Some(0.40), 0.25));
        assert!(!is_qualified(true, Some(0.2499), 0.25));
        // net 欠測は合格にしない
        assert!(!is_qualified(true, None, 0.25));
    }

    #[test]
    fn episode_gap_prevents_row_inflation() {
        let mut tr = EpisodeTracker::default();
        let t0 = 1_797_739_798;
        assert!(tr.record(t0, "INF")); // 1件目
        assert!(!tr.record(t0 + 300, "INF")); // 連続行は数えない
        assert!(!tr.record(t0 + 3600, "INF")); // 途切れ1時間ちょうどはまだ同一
        assert!(tr.record(t0 + 3600 + 3601, "INF")); // 1時間超の途切れで再発 = 2件目
        assert!(tr.record(t0 + 7201, "mSOL")); // 別LSTは別件
        assert_eq!(tr.total_episodes, 3);
    }

    #[test]
    fn parse_yields_picks_staking_and_defi_reward() {
        let body: Value = serde_json::from_str(
            r#"{"status":"success","data":[
          {"chain":"Solana","project":"jito-liquid-staking","symbol":"JITOSOL",
           "apy":5.21,"apyBase":5.21,"apyReward":null,"apyPct1D":0.12,
           "apyPct7D":0.22,"tvlUsd":582071538,
           "underlyingTokens":["So11111111111111111111111111111111111111112"]},
          {"chain":"Solana","project":"kamino-lend","symbol":"JITOSOL",
           "apy":0.5,"apyBase":0.1,"apyReward":0.4,"apyPct1D":0.0,
           "apyPct7D":0.0,"tvlUsd":1000000,
           "underlyingTokens":["J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn"]},
          {"chain":"Solana","project":"thin-dex","symbol":"JITOSOL",
           "apy":9.9,"apyBase":0.0,"apyReward":9.9,"apyPct1D":0.0,
           "apyPct7D":0.0,"tvlUsd":1000,
           "underlyingTokens":["J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn"]},
          {"chain":"Ethereum","project":"jito-liquid-staking","symbol":"JITOSOL",
           "apy":99.0,"apyBase":99.0,"apyReward":null,"apyPct1D":9.9,
           "apyPct7D":9.9,"tvlUsd":1,"underlyingTokens":[]}
        ]}"#,
        )
        .unwrap();
        let parsed = parse_yields(&body);
        let jito = &parsed["jitoSOL"];
        assert_eq!(jito.apy, Some(5.21));
        assert_eq!(jito.apy_pct_1d, Some(0.12));
        // TVL $500k未満の薄いプールの報酬APYは拾わない
        assert_eq!(jito.defi_reward_apy, Some(0.4));
        assert_eq!(jito.defi_reward_project, "kamino-lend");
        // yields に無い対象は空（ゼロ偽装しない）
        assert_eq!(parsed["mSOL"].apy, None);
    }

    #[test]
    fn csv_header_has_required_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 32);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
            "source_type",
            "event_active",
            "qualified",
            "is_episode",
            "error",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
    }
}
