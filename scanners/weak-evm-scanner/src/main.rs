// weak-evm-scanner: 弱小EVMチェーンのネタ供給源（idea-panel 提案 #4、2026-12-15 FJ 承認）
// DefiLlama で TVL $1M〜$50M の弱小EVMチェーンを絞り、GeckoTerminal で各チェーンの
// プールを取得して、回転率（出来高/流動性）と価格変動の大きい候補を
// digests/YYYY-MM-DD.md に表で出す。panel で候補を選ぶ材料にする。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run（DIGEST_DATE=YYYY-MM-DD / MAX_CHAINS=N で変更可）
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LLAMA_CHAINS: &str = "https://api.llama.fi/v2/chains";
const LLAMA_HIST_TVL: &str = "https://api.llama.fi/v2/historicalChainTvl";
const LLAMA_DEXS: &str = "https://api.llama.fi/overview/dexs";
const LLAMA_YIELDS: &str = "https://yields.llama.fi/pools";

// Yields APY異常フィルタ（突出しすぎる値はデータ異常が多いので上限も置く）
const MIN_YIELD_TVL_USD: f64 = 100_000.0;
const MIN_APY: f64 = 30.0;
const MAX_APY: f64 = 1_000.0;
const YIELD_TOP_N: usize = 15;
const GT_BASE: &str = "https://api.geckoterminal.com/api/v2";

// チェーン選定（弱小 = 大手が入れない薄さ。ただし死んでいない規模）
const MIN_TVL_USD: f64 = 1_000_000.0;
const MAX_TVL_USD: f64 = 50_000_000.0;
const DEFAULT_MAX_CHAINS: usize = 15; // レート制限配慮。TVL 降順に巡回

// プール候補フィルタ
const MIN_RESERVE_USD: f64 = 5_000.0;
const MAX_RESERVE_USD: f64 = 500_000.0;
const MIN_TXNS_H24: u64 = 20;
const TOP_N: usize = 20; // ダイジェスト掲載上限（全チェーン横断）

// DefiLlama 名 → GeckoTerminal network id の別名表（名前照合で外れるもの）
const ALIASES: [(&str, &str); 7] = [
    ("zksyncera", "zksync"),
    ("manta", "manta-pacific"),
    ("boba", "boba"),
    ("bob", "bob-network"),
    ("hedera", "hedera-hashgraph"),
    ("flow", "flow-evm"),
    ("somniatokyo", "somnia"),
];

#[derive(Deserialize)]
struct LlamaChain {
    name: String,
    tvl: Option<f64>,
    #[serde(rename = "chainId")]
    chain_id: Option<u64>,
}

#[derive(Deserialize)]
struct GtNetworks {
    data: Vec<GtNetwork>,
}

#[derive(Deserialize)]
struct GtNetwork {
    id: String,
    attributes: GtNetworkAttrs,
}

#[derive(Deserialize)]
struct GtNetworkAttrs {
    name: String,
}

#[derive(Deserialize)]
struct GtPools {
    data: Vec<Pool>,
}

#[derive(Deserialize)]
struct Pool {
    attributes: Attributes,
}

#[derive(Deserialize)]
struct Attributes {
    name: String,
    address: String,
    reserve_in_usd: Option<String>,
    volume_usd: Option<Volume>,
    transactions: Option<Transactions>,
    price_change_percentage: Option<PriceChange>,
}

#[derive(Deserialize)]
struct Volume {
    h24: Option<String>,
}

#[derive(Deserialize)]
struct Transactions {
    h24: Option<TxnCount>,
}

#[derive(Deserialize)]
struct TxnCount {
    buys: u64,
    sells: u64,
}

#[derive(Deserialize)]
struct PriceChange {
    h24: Option<String>,
}

#[derive(Deserialize)]
struct HistTvlPoint {
    tvl: f64,
}

#[derive(Deserialize)]
struct DexOverview {
    #[serde(rename = "total24h")]
    total_24h: Option<f64>,
}

#[derive(Deserialize)]
struct YieldsResponse {
    data: Vec<YieldPool>,
}

#[derive(Deserialize)]
struct YieldPool {
    chain: String,
    project: String,
    symbol: String,
    apy: Option<f64>,
    #[serde(rename = "apyBase")]
    apy_base: Option<f64>,
    #[serde(rename = "apyReward")]
    apy_reward: Option<f64>,
    #[serde(rename = "tvlUsd")]
    tvl_usd: Option<f64>,
    stablecoin: Option<bool>,
    outlier: Option<bool>,
}

struct ChainStats {
    name: String,
    tvl_usd: f64,
    tvl_change_1d_pct: Option<f64>,
    tvl_change_7d_pct: Option<f64>,
    dex_volume_24h_usd: Option<f64>,
    volume_tvl_ratio: Option<f64>,
}

struct ChainTarget {
    name: String,
    tvl_usd: f64,
    gt_id: String,
}

struct Candidate {
    chain: String,
    chain_tvl_usd: f64,
    name: String,
    address: String,
    reserve_usd: f64,
    volume_h24_usd: f64,
    turnover: f64,
    txns_h24: u64,
    price_change_h24: Option<f64>,
    score: f64, // 回転率 + |価格変動%|/10（歪みの目立ちやすさの目安）
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// unix 秒 → "YYYY-MM-DD"（UTC）
fn date_string(unix: u64) -> String {
    let days = (unix / 86400) as i64 + 719468;
    let era = if days >= 0 { days } else { days - 146096 } / 146097;
    let doe = days - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}", y, mo, d)
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

async fn get_json<T: for<'de> Deserialize<'de>>(
    client: &reqwest::Client,
    url: &str,
) -> Result<T, String> {
    let resp = client
        .get(url)
        .header("Accept", "application/json")
        .header("User-Agent", "weak-evm-scanner/0.1 (bot-fleet, dry-run)")
        .send()
        .await
        .map_err(|e| format!("HTTP取得に失敗: {}", e))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("本文の取得に失敗: {}", e))?;
    if !status.is_success() {
        let head: String = body.chars().take(100).collect();
        return Err(format!("HTTP {}: {}", status.as_u16(), head));
    }
    serde_json::from_str(&body).map_err(|e| format!("JSONの解釈に失敗: {}", e))
}

// 一時的な失敗（429 レート制限・5xx・接続エラー）は間隔を空けて再試行する。
// 2026-12-15 初回実行で 15チェーン中9件がプール0件になった対策
// （network id とエンドポイントは curl 実測で全件正常。間欠的な取得失敗だった）。
async fn get_json_retry<T: for<'de> Deserialize<'de>>(
    client: &reqwest::Client,
    url: &str,
    label: &str,
) -> Result<T, String> {
    let mut last_err = String::new();
    for (attempt, wait_secs) in [0u64, 5, 15, 30].iter().enumerate() {
        if *wait_secs > 0 {
            eprintln!(
                "{} 取得失敗（{}回目）: {} — {}秒待って再試行",
                label, attempt, last_err, wait_secs
            );
            tokio::time::sleep(Duration::from_secs(*wait_secs)).await;
        }
        match get_json(client, url).await {
            Ok(v) => return Ok(v),
            Err(e) => last_err = e,
        }
    }
    Err(format!("再試行4回とも失敗: {}", last_err))
}

fn to_candidate(chain: &ChainTarget, pool: &Pool) -> Option<Candidate> {
    let a = &pool.attributes;
    let reserve: f64 = a.reserve_in_usd.as_ref()?.parse().ok()?;
    if !(MIN_RESERVE_USD..=MAX_RESERVE_USD).contains(&reserve) {
        return None;
    }
    let txns = a
        .transactions
        .as_ref()
        .and_then(|t| t.h24.as_ref())
        .map(|c| c.buys + c.sells)
        .unwrap_or(0);
    if txns < MIN_TXNS_H24 {
        return None;
    }
    let volume: f64 = a
        .volume_usd
        .as_ref()
        .and_then(|v| v.h24.as_ref())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let price_change: Option<f64> = a
        .price_change_percentage
        .as_ref()
        .and_then(|p| p.h24.as_ref())
        .and_then(|s| s.parse().ok());
    let turnover = volume / reserve;
    let score = turnover + price_change.map(|v| v.abs() / 10.0).unwrap_or(0.0);
    Some(Candidate {
        chain: chain.name.clone(),
        chain_tvl_usd: chain.tvl_usd,
        name: a.name.clone(),
        address: a.address.clone(),
        reserve_usd: reserve,
        volume_h24_usd: volume,
        turnover,
        txns_h24: txns,
        price_change_h24: price_change,
        score,
    })
}

#[tokio::main]
async fn main() {
    let date = std::env::var("DIGEST_DATE").unwrap_or_else(|_| date_string(now_unix()));
    let max_chains: usize = std::env::var("MAX_CHAINS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_MAX_CHAINS);

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("HTTP クライアントを作れませんでした: {}", e);
            std::process::exit(1);
        }
    };

    // 1) DefiLlama で弱小EVMチェーン候補を絞る
    let llama: Vec<LlamaChain> = match get_json(&client, LLAMA_CHAINS).await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("DefiLlama 取得失敗: {}", e);
            std::process::exit(1);
        }
    };
    let mut weak: Vec<&LlamaChain> = llama
        .iter()
        .filter(|c| {
            c.chain_id.is_some()
                && c.tvl
                    .map(|t| (MIN_TVL_USD..=MAX_TVL_USD).contains(&t))
                    .unwrap_or(false)
        })
        .collect();
    weak.sort_by(|a, b| b.tvl.unwrap().partial_cmp(&a.tvl.unwrap()).unwrap());

    // 2) GeckoTerminal の network 一覧と名前照合
    let mut gt_by_norm: HashMap<String, String> = HashMap::new();
    for page in 1..=3 {
        let url = format!("{}/networks?page={}", GT_BASE, page);
        match get_json_retry::<GtNetworks>(&client, &url, &format!("networks page{}", page)).await {
            Ok(nets) => {
                for n in nets.data {
                    gt_by_norm.insert(normalize(&n.attributes.name), n.id);
                }
            }
            Err(e) => eprintln!("GeckoTerminal networks page{} 取得失敗: {}", page, e),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let alias: HashMap<&str, &str> = ALIASES.iter().cloned().collect();

    let mut targets: Vec<ChainTarget> = Vec::new();
    let mut unmatched: Vec<String> = Vec::new();
    for c in &weak {
        let key = normalize(&c.name);
        let gt_id = alias
            .get(key.as_str())
            .map(|s| s.to_string())
            .or_else(|| gt_by_norm.get(&key).cloned());
        match gt_id {
            Some(id) => targets.push(ChainTarget {
                name: c.name.clone(),
                tvl_usd: c.tvl.unwrap(),
                gt_id: id,
            }),
            None => unmatched.push(c.name.clone()),
        }
    }

    // 3) 各チェーンのプールを取得して候補を集める
    let mut cands: Vec<Candidate> = Vec::new();
    let mut chain_stats: Vec<ChainStats> = Vec::new();
    // 名前, TVL, プール数, 通過数, 取得エラー（あれば。0件と失敗を区別する）
    let mut scanned: Vec<(String, f64, usize, usize, Option<String>)> = Vec::new();
    for chain in targets.iter().take(max_chains) {
        let url = format!("{}/networks/{}/pools?page=1", GT_BASE, chain.gt_id);
        let label = format!("{} ({}) プール", chain.name, chain.gt_id);
        match get_json_retry::<GtPools>(&client, &url, &label).await {
            Ok(pools) => {
                let total = pools.data.len();
                let mut mine: Vec<Candidate> = pools
                    .data
                    .iter()
                    .filter_map(|p| to_candidate(chain, p))
                    .collect();
                scanned.push((chain.name.clone(), chain.tvl_usd, total, mine.len(), None));
                cands.append(&mut mine);
            }
            Err(e) => {
                eprintln!("{} 取得失敗: {}", label, e);
                scanned.push((chain.name.clone(), chain.tvl_usd, 0, 0, Some(e)));
            }
        }
        // DefiLlama: TVL急変（1日/7日）と DEX出来高/TVL比
        let hist_url = format!("{}/{}", LLAMA_HIST_TVL, chain.name.replace(' ', "%20"));
        let hist: Result<Vec<HistTvlPoint>, String> = get_json(&client, &hist_url).await;
        let (chg1, chg7) = match &hist {
            Ok(h) if h.len() >= 8 => {
                let last = h[h.len() - 1].tvl;
                let pct = |prev: f64| {
                    if prev > 0.0 {
                        Some((last - prev) / prev * 100.0)
                    } else {
                        None
                    }
                };
                (pct(h[h.len() - 2].tvl), pct(h[h.len() - 8].tvl))
            }
            _ => (None, None),
        };
        let dex_url = format!(
            "{}/{}?excludeTotalDataChart=true&excludeTotalDataChartBreakdown=true",
            LLAMA_DEXS,
            chain.name.replace(' ', "%20")
        );
        let dex: Result<DexOverview, String> = get_json(&client, &dex_url).await;
        let dex_vol = dex.ok().and_then(|d| d.total_24h);
        chain_stats.push(ChainStats {
            name: chain.name.clone(),
            tvl_usd: chain.tvl_usd,
            tvl_change_1d_pct: chg1,
            tvl_change_7d_pct: chg7,
            dex_volume_24h_usd: dex_vol,
            volume_tvl_ratio: dex_vol.map(|v| v / chain.tvl_usd),
        });

        // 無料 API のレート制限に配慮して間隔を空ける
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    cands.sort_by(|x, y| y.score.partial_cmp(&x.score).unwrap());

    // 3.5) DefiLlama Yields: APY異常
    let weak_names: std::collections::HashSet<String> =
        weak.iter().map(|c| normalize(&c.name)).collect();
    let mut yield_cands: Vec<YieldPool> = Vec::new();
    match get_json::<YieldsResponse>(&client, LLAMA_YIELDS).await {
        Ok(y) => {
            yield_cands = y
                .data
                .into_iter()
                .filter(|p| {
                    p.tvl_usd.map(|t| t >= MIN_YIELD_TVL_USD).unwrap_or(false)
                        && p.apy
                            .map(|a| (MIN_APY..=MAX_APY).contains(&a))
                            .unwrap_or(false)
                        && p.outlier != Some(true)
                })
                .collect();
            // 弱小チェーンのものを先に、その中で APY 降順
            yield_cands.sort_by(|a, b| {
                let aw = weak_names.contains(&normalize(&a.chain));
                let bw = weak_names.contains(&normalize(&b.chain));
                bw.cmp(&aw).then(
                    b.apy
                        .unwrap_or(0.0)
                        .partial_cmp(&a.apy.unwrap_or(0.0))
                        .unwrap(),
                )
            });
        }
        Err(e) => eprintln!("Yields 取得失敗: {}", e),
    }

    // 4) ダイジェストを書く
    let mut out = String::new();
    out.push_str(&format!("# weak-evm-scanner ダイジェスト {}\n\n", date));
    out.push_str(&format!(
        "チェーン選定: DefiLlama TVL ${}M〜${}M・chainIdあり {}件中、GeckoTerminal照合 {}件、巡回 {}件。\n",
        MIN_TVL_USD as u64 / 1_000_000,
        MAX_TVL_USD as u64 / 1_000_000,
        weak.len(),
        targets.len(),
        scanned.len()
    ));
    out.push_str(&format!(
        "プール候補フィルター: 流動性 ${}〜${} / 24h取引 {}件以上。score（回転率+|価格変動%|/10）順に上位{}件。\n",
        MIN_RESERVE_USD as u64, MAX_RESERVE_USD as u64, MIN_TXNS_H24, TOP_N
    ));
    out.push_str("注意: ダイジェストは「見る価値」まで。素性チェックなしに実験化しない。\n\n");

    let failed: Vec<&str> = scanned
        .iter()
        .filter(|s| s.4.is_some())
        .map(|s| s.0.as_str())
        .collect();
    if !failed.is_empty() {
        out.push_str(&format!(
            "⚠️ プール取得に失敗したチェーン {}件: {}（再試行4回とも失敗。ランキングは取得できた範囲のみ）\n\n",
            failed.len(),
            failed.join(", ")
        ));
    }
    out.push_str("## 巡回チェーン\n\n");
    out.push_str("| チェーン | TVL $M | プール数 | フィルター通過 | 取得エラー |\n|---|---|---|---|---|\n");
    for (name, tvl, total, passed, err) in &scanned {
        out.push_str(&format!(
            "| {} | {:.2} | {} | {} | {} |\n",
            name,
            tvl / 1_000_000.0,
            total,
            passed,
            err.as_deref().unwrap_or("")
        ));
    }
    if !unmatched.is_empty() {
        out.push_str(&format!(
            "\n照合できなかったチェーン: {}\n",
            unmatched.join(", ")
        ));
    }

    // チェーンTVL急変（変化率の絶対値順）＋ DEX出来高/TVL比
    let mut stats_sorted: Vec<&ChainStats> = chain_stats.iter().collect();
    stats_sorted.sort_by(|a, b| {
        b.tvl_change_7d_pct
            .map(|v| v.abs())
            .unwrap_or(0.0)
            .partial_cmp(&a.tvl_change_7d_pct.map(|v| v.abs()).unwrap_or(0.0))
            .unwrap()
    });
    out.push_str("\n## チェーンTVL急変 / DEX出来高比\n\n");
    out.push_str("| チェーン | TVL $M | TVL変化1日% | TVL変化7日% | DEX出来高24h$ | 出来高/TVL比 |\n|---|---|---|---|---|---|\n");
    for s in &stats_sorted {
        let fmt = |v: Option<f64>| v.map(|x| format!("{:.2}", x)).unwrap_or_default();
        out.push_str(&format!(
            "| {} | {:.2} | {} | {} | {} | {} |\n",
            s.name,
            s.tvl_usd / 1_000_000.0,
            fmt(s.tvl_change_1d_pct),
            fmt(s.tvl_change_7d_pct),
            s.dex_volume_24h_usd
                .map(|v| format!("{:.0}", v))
                .unwrap_or_default(),
            fmt(s.volume_tvl_ratio)
        ));
    }

    out.push_str("\n## APY異常（DefiLlama Yields）\n\n");
    out.push_str(&format!(
        "フィルター: TVL ${}以上 / APY {}〜{}% / outlier除外。弱小チェーン優先・APY降順に上位{}件。\n\n",
        MIN_YIELD_TVL_USD as u64, MIN_APY as u64, MAX_APY as u64, YIELD_TOP_N
    ));
    if yield_cands.is_empty() {
        out.push_str("フィルター通過なし（または取得失敗）。\n");
    } else {
        out.push_str("| チェーン | プロジェクト | シンボル | APY% | 基礎% | 報酬% | TVL$ | ステーブル |\n|---|---|---|---|---|---|---|---|\n");
        for p in yield_cands.iter().take(YIELD_TOP_N) {
            let fmt = |v: Option<f64>| v.map(|x| format!("{:.1}", x)).unwrap_or_default();
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {:.0} | {} |\n",
                p.chain,
                p.project,
                p.symbol,
                fmt(p.apy),
                fmt(p.apy_base),
                fmt(p.apy_reward),
                p.tvl_usd.unwrap_or(0.0),
                if p.stablecoin == Some(true) { "はい" } else { "" }
            ));
        }
    }

    out.push_str("\n## プール歪み候補\n\n");
    if cands.is_empty() {
        out.push_str("フィルター通過なし。\n");
    } else {
        out.push_str("| チェーン | プール | 流動性$ | 出来高24h$ | 回転率 | 取引24h | 価格変化24h% | score |\n");
        out.push_str("|---|---|---|---|---|---|---|---|\n");
        for c in cands.iter().take(TOP_N) {
            out.push_str(&format!(
                "| {} (TVL ${:.1}M) | {} (`{}`) | {:.0} | {:.0} | {:.2} | {} | {} | {:.2} |\n",
                c.chain,
                c.chain_tvl_usd / 1_000_000.0,
                c.name,
                c.address,
                c.reserve_usd,
                c.volume_h24_usd,
                c.turnover,
                c.txns_h24,
                c.price_change_h24
                    .map(|v| format!("{:.1}", v))
                    .unwrap_or_default(),
                c.score
            ));
        }
    }

    if let Err(e) = fs::create_dir_all("digests") {
        eprintln!("digests/ を作れませんでした: {}", e);
        std::process::exit(1);
    }
    let path = format!("digests/{}.md", date);
    if let Err(e) = fs::write(&path, &out) {
        eprintln!("{} 書き込み失敗: {}", path, e);
        std::process::exit(1);
    }
    println!("完了。{} に書いた。", path);
    print!("{}", out);
}
