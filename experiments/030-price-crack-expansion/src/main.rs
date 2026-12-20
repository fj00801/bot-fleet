// 実験030: 価格の割れ拡張（型④、weak-evm / lead-scanner と exp-007/012 の
// ターゲット拡張）
//
// weak-evm-scanner が拾う「弱小チェーンの薄いプール価格歪み」を、
// exp-007（Sonic/Unichain 限定）・exp-025（初週プール限定）の外側、
// Optimism / Polygon / Ink / Soneium / Katana / Linea / Mantle へ広げて
// 出口込み net で測る。対象は固定リストでなく毎ラウンド自動発見する
// （GeckoTerminal top pools、片側メジャー・薄いプール）。
//   raw_gap_pct    = プール価格比 / DefiLlama coins 参照比 - 1（符号付き）
//   raw_spread_pct = 割安側を買って参照価格で売る場合の gross（正確な逆数換算）
//   model_net_pct  = raw_spread - プール手数料 - impact近似 - 出口手数料想定 - ガス
//   exit_net_pct   = 入口はプール spot（手数料・impact控除後数量）、出口は
//                    Relay 同チェーン swap quote の実測で売り戻した net
//                    （model_net >= 合格水準、または raw > 5% のときだけ測る）
//   roundtrip_net_pct = exit_net があればそれ、無ければ model_net（判定値）
// raw_spread > 5% は stale / 詐欺 / 別トークンの疑いが強いため、出口確認
// （exit quote 2回とも合格水準以上）が取れるまで qualified にしない。
// 合格の形（7日）: net 中央値 >= +0.25% が5分持続するエピソード1件以上、
// または net >= +0.25% のエピソード10件以上。行数では数えない。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 10080回 x 60秒 = 7日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GT_BASE: &str = "https://api.geckoterminal.com/api/v2";
const COINS_BASE: &str = "https://coins.llama.fi/prices/current";
const RELAY_QUOTE: &str = "https://api.relay.link/quote";
const DUMMY_USER: &str = "0x000000000000000000000000000000000000dEaD";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DEFAULT_THRESHOLD_PCT: f64 = 0.25; // 合格水準（net 中央値 / エピソード）
const DEFAULT_CANDIDATE_PCT: f64 = 0.10; // 候補帯
const RAW_EXIT_CHECK_PCT: f64 = 5.0; // これを超えたら出口確認必須
const MEDIAN_WINDOW_SEC: u64 = 300; // 持続5分
const MEDIAN_MIN_SPAN_SEC: u64 = 270; // 60秒間隔で5〜6サンプルの span
const MEDIAN_MIN_SAMPLES: usize = 5;
const EPISODE_GAP_SEC: u64 = 3600;

const CSV_HEADER: &str = "timestamp,round,network,pool_address,dex_id,pair_name,\
base_symbol,quote_symbol,direction,source_type,reserve_usd,vol24_usd,txns24,\
pool_ratio,ref_ratio,raw_gap_pct,raw_spread_pct,fee_pct,fee_known,impact_cost_pct,\
gas_pct,model_net_pct,exit_out_usd,exit_net_pct,exit_confirm_net_pct,\
exit_check_required,exit_confirmed,roundtrip_net_pct,median_5m_pct,median_samples,\
median_span_sec,candidate,qualified,qualified_persist,is_episode,episode_id,\
is_persist_episode,error,warn";

struct Network {
    gt: &'static str,   // GeckoTerminal network id
    slug: &'static str, // DefiLlama coins slug
    chain_id: u64,      // Relay 出口 quote 用
}

// 拡張対象（exp-007 の Sonic/Unichain、exp-025 の Base/Arbitrum/Solana の外側）。
// 2026-12-20 実測: GT pools 全て HTTP 200、coins 参照価格も全チェーン取得可、
// Relay 同チェーン swap quote は Ink/Soneium/Katana/Linea で取得可（DESIGN 参照）。
// Paraswap は 10/137 以外の拡張チェーン未対応のため出口確認は Relay に統一。
const NETWORKS: &[Network] = &[
    Network {
        gt: "optimism",
        slug: "optimism",
        chain_id: 10,
    },
    Network {
        gt: "polygon_pos",
        slug: "polygon",
        chain_id: 137,
    },
    Network {
        gt: "ink",
        slug: "ink",
        chain_id: 57073,
    },
    Network {
        gt: "soneium",
        slug: "soneium",
        chain_id: 1868,
    },
    Network {
        gt: "katana",
        slug: "katana",
        chain_id: 747474,
    },
    Network {
        gt: "linea",
        slug: "linea",
        chain_id: 59144,
    },
    Network {
        gt: "mantle",
        slug: "mantle",
        chain_id: 5000,
    },
];

const MAJOR_SYMBOLS: &[&str] = &[
    "USDC", "USDC.E", "USDT", "USDT0", "USD₮0", "USDBC", "VBUSDC", "DAI", "WETH", "ETH", "VBETH",
    "WBTC", "BTC", "SOL", "OP", "ARB", "POL", "WMATIC", "MATIC", "MNT", "WMNT",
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
fn clean(s: &str) -> String {
    s.replace(',', ";").replace('\n', " ")
}
fn fmt(v: Option<f64>, prec: usize) -> String {
    match v {
        Some(x) => format!("{x:.prec$}"),
        None => String::new(),
    }
}

/// プール価格比と参照比から、割安側を買って参照価格で売る gross%（正確換算）。
/// base が割安（gap<0）: $65 分の quote で base を買い、参照価値は 65/(1+gap)。
/// base が割高（gap>0）: $65 分の base を売り、参照価値比で (1+gap) 倍の quote。
/// 戻り値 (raw_gap_pct 符号付き, raw_spread_pct 正, direction)
fn raw_spread(pool_ratio: f64, ref_ratio: f64) -> (f64, f64, &'static str) {
    let ratio = pool_ratio / ref_ratio;
    let gap_pct = (ratio - 1.0) * 100.0;
    if ratio < 1.0 {
        (gap_pct, (1.0 / ratio - 1.0) * 100.0, "buy_base_sell_ref")
    } else {
        (gap_pct, gap_pct, "sell_base_buy_ref")
    }
}

/// model net%: gross から手数料・impact・出口手数料想定・ガスを引く（exp-007 型）。
fn model_net(
    raw_spread_pct: f64,
    fee_pct: f64,
    impact_pct: f64,
    exit_fee_pct: f64,
    gas_pct: f64,
) -> f64 {
    raw_spread_pct - fee_pct - impact_pct - exit_fee_pct - gas_pct
}

fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = sorted.len();
    Some(if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    })
}

/// raw > 5% の行が qualified になれるか。出口確認（exit quote 2回とも
/// 合格水準以上）が取れていない行は、net が大きくても合格にしない。
fn qualified_gate(net: f64, raw_spread_pct: f64, exit_confirmed: bool, threshold: f64) -> bool {
    net >= threshold && (raw_spread_pct <= RAW_EXIT_CHECK_PCT || exit_confirmed)
}

/// プール名末尾の手数料%（例 "USDC / WETH 0.05%"）を読む。無ければ None。
fn fee_from_name(name: &str) -> Option<f64> {
    let last = name.rsplit(' ').next()?;
    last.strip_suffix('%')?.parse().ok()
}

#[derive(Default)]
struct EpisodeTracker {
    state: HashMap<String, (u64, u64, bool)>,
    total: u64,
}

impl EpisodeTracker {
    fn record(&mut self, key: &str, ts: u64, qualified: bool) -> (bool, u64) {
        if !qualified {
            if let Some(s) = self.state.get_mut(key) {
                s.2 = false;
            }
            return (false, 0);
        }
        let entry = self.state.entry(key.to_string()).or_insert((0, 0, false));
        if entry.2 && ts.saturating_sub(entry.1) <= EPISODE_GAP_SEC {
            entry.1 = ts;
            return (false, entry.0);
        }
        self.total += 1;
        *entry = (self.total, ts, true);
        (true, self.total)
    }
}

async fn send_json(req: reqwest::RequestBuilder) -> Result<Value, String> {
    // 403/429 と未対応（400/404）は再試行せず即記録する（exp-010/022 と同じ）
    let req = req.try_clone().ok_or("request clone failed")?;
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
        }
        let attempt_req = match req.try_clone() {
            Some(r) => r,
            None => return Err("request clone failed".into()),
        };
        match attempt_req
            .header("Accept", "application/json")
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.map_err(|e| format!("body: {e}"))?;
                return serde_json::from_str(&text).map_err(|e| format!("json: {e}"));
            }
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                let snippet: String = text.chars().take(160).collect();
                last_err = format!("http {status}: {snippet}");
                let code = status.as_u16();
                if code == 403 || code == 429 || code == 400 || code == 404 {
                    return Err(last_err);
                }
            }
            Err(e) => last_err = format!("request: {e:?}"),
        }
    }
    Err(last_err)
}

#[derive(Clone)]
struct Pool {
    network: &'static Network,
    address: String,
    dex_id: String,
    name: String,
    base_symbol: String,
    quote_symbol: String,
    base_addr: String,
    quote_addr: String,
    ratio: f64, // base 価格（quote 建て）
    reserve_usd: f64,
    vol24_usd: f64,
    txns24: u64,
    fee_pct: Option<f64>,
}

impl Pool {
    fn key(&self) -> String {
        format!("{}|{}", self.network.gt, self.address.to_lowercase())
    }
}

fn parse_pool(
    network: &'static Network,
    item: &Value,
    included: &HashMap<String, Value>,
) -> Option<Pool> {
    let a = &item["attributes"];
    let rel = &item["relationships"];
    let token = |side: &str| -> Option<(String, String)> {
        let id = rel[side]["data"]["id"].as_str()?;
        let t = included.get(id)?;
        Some((
            t["symbol"].as_str().unwrap_or("?").to_string(),
            t["address"].as_str()?.to_lowercase(),
        ))
    };
    let (base_symbol, base_addr) = token("base_token")?;
    let (quote_symbol, quote_addr) = token("quote_token")?;
    let ratio = parse_f64(&a["base_token_price_quote_token"])?;
    if ratio <= 0.0 {
        return None;
    }
    let txns = &a["transactions"]["h24"];
    let txns24 = parse_f64(&txns["buys"]).unwrap_or(0.0) as u64
        + parse_f64(&txns["sells"]).unwrap_or(0.0) as u64;
    let name = a["name"].as_str().unwrap_or("").to_string();
    Some(Pool {
        network,
        address: a["address"].as_str()?.to_lowercase(),
        dex_id: rel["dex"]["data"]["id"].as_str().unwrap_or("").to_string(),
        fee_pct: parse_f64(&a["pool_fee_percentage"]).or_else(|| fee_from_name(&name)),
        name,
        base_symbol,
        quote_symbol,
        base_addr,
        quote_addr,
        ratio,
        reserve_usd: parse_f64(&a["reserve_in_usd"]).unwrap_or(0.0),
        vol24_usd: parse_f64(&a["volume_usd"]["h24"]).unwrap_or(0.0),
        txns24,
    })
}

fn parse_pools(network: &'static Network, body: &Value) -> Vec<Pool> {
    let mut included: HashMap<String, Value> = HashMap::new();
    if let Some(arr) = body["included"].as_array() {
        for item in arr {
            if let Some(id) = item["id"].as_str() {
                included.insert(id.to_string(), item["attributes"].clone());
            }
        }
    }
    // 単一プール応答（data が object）と一覧応答（data が array）の両対応
    let items: Vec<Value> = match &body["data"] {
        Value::Array(arr) => arr.clone(),
        Value::Object(_) => vec![body["data"].clone()],
        _ => Vec::new(),
    };
    items
        .iter()
        .filter_map(|i| parse_pool(network, i, &included))
        .collect()
}

fn is_major(symbol: &str) -> bool {
    MAJOR_SYMBOLS.contains(&symbol.to_uppercase().as_str())
}

#[derive(Clone)]
struct RefPrice {
    price: f64,
    decimals: u32,
}

/// DefiLlama coins で参照価格を一括取得。キー slug:address（小文字）。
/// confidence 0.5 未満・価格欠落は「不明」として返さない（ゼロ偽装禁止）。
async fn fetch_refs(
    client: &reqwest::Client,
    keys: &[String],
) -> Result<HashMap<String, RefPrice>, String> {
    let mut out = HashMap::new();
    for chunk in keys.chunks(50) {
        let url = format!("{COINS_BASE}/{}", chunk.join(","));
        let body = send_json(client.get(&url)).await?;
        if let Some(coins) = body["coins"].as_object() {
            for (k, v) in coins {
                let price = parse_f64(&v["price"]).unwrap_or(0.0);
                let confidence = parse_f64(&v["confidence"]).unwrap_or(0.0);
                let decimals = parse_f64(&v["decimals"]).unwrap_or(18.0) as u32;
                if price > 0.0 && confidence >= 0.5 {
                    out.insert(k.to_lowercase(), RefPrice { price, decimals });
                }
            }
        }
    }
    Ok(out)
}

/// Relay 同チェーン swap quote: 出口レグの実測。受取数量とガスUSDを返す。
async fn fetch_relay_exit(
    client: &reqwest::Client,
    chain_id: u64,
    src: &str,
    dst: &str,
    amount_raw: f64,
) -> Result<(f64, f64), String> {
    if !(amount_raw > 0.0) || amount_raw > 1e30 {
        return Err("exit amount out of range".into());
    }
    let payload = serde_json::json!({
        "user": DUMMY_USER,
        "originChainId": chain_id,
        "destinationChainId": chain_id,
        "originCurrency": src,
        "destinationCurrency": dst,
        "amount": format!("{amount_raw:.0}"),
        "tradeType": "EXACT_INPUT",
    })
    .to_string();
    let body = send_json(
        client
            .post(RELAY_QUOTE)
            .header("Content-Type", "application/json")
            .body(payload),
    )
    .await?;
    parse_relay(&body)
}

fn parse_relay(body: &Value) -> Result<(f64, f64), String> {
    let out = parse_f64(&body["details"]["currencyOut"]["amountFormatted"]).ok_or_else(|| {
        body["message"]
            .as_str()
            .unwrap_or("currencyOut missing")
            .to_string()
    })?;
    Ok((
        out,
        parse_f64(&body["fees"]["gas"]["amountUsd"]).unwrap_or(0.0),
    ))
}

struct Config {
    threshold: f64,
    candidate_pct: f64,
    exit_fee_pct: f64,
    gas_usd_2tx: f64,
    min_reserve: f64,
    max_reserve: f64,
    min_vol24: f64,
    min_txns24: u64,
    max_targets: usize,
    gt_interval_ms: u64,
    relay_interval_ms: u64,
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 10080); // 7日 x 1440回/日
    let interval_sec = env_u64("INTERVAL_SEC", 60);
    let cfg = Config {
        threshold: env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT),
        candidate_pct: env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT),
        exit_fee_pct: env_f64("EXIT_FEE_PCT", 0.05),
        gas_usd_2tx: env_f64("GAS_USD_2TX", 0.10),
        min_reserve: env_f64("MIN_RESERVE_USD", 5_000.0),
        max_reserve: env_f64("MAX_RESERVE_USD", 1_000_000.0),
        min_vol24: env_f64("MIN_VOL24_USD", 1_000.0),
        min_txns24: env_u64("MIN_TXNS24", 20),
        max_targets: env_u64("MAX_TARGETS", 12) as usize,
        gt_interval_ms: env_u64("GT_INTERVAL_MS", 1200),
        relay_interval_ms: env_u64("RELAY_INTERVAL_MS", 1500),
    };
    let networks: Vec<&'static Network> = match std::env::var("NETWORKS") {
        Ok(list) => NETWORKS
            .iter()
            .filter(|n| list.split(',').any(|s| s.trim() == n.gt))
            .collect(),
        Err(_) => NETWORKS.iter().collect(),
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
        "exp-030 price-crack-expansion: rounds={rounds} interval={interval_sec}s \
         threshold={}% candidate={}% networks={} -> {path}",
        cfg.threshold,
        cfg.candidate_pct,
        networks.iter().map(|n| n.gt).collect::<Vec<_>>().join(",")
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("price-crack-expansion/0.1")
        .build()
        .expect("client");

    let mut tracker = EpisodeTracker::default();
    let mut persist_tracker = EpisodeTracker::default();
    // key -> 直近5分の (ts, net) 窓。中央値の持続判定に使う
    let mut windows: HashMap<String, VecDeque<(u64, f64)>> = HashMap::new();
    // 前ラウンドで測ったプール。中央値の連続性のため優先して残す
    let mut prev_keys: HashSet<String> = HashSet::new();
    let mut prev_pools: HashMap<String, Pool> = HashMap::new();

    for round in 1..=rounds {
        let ts = now_unix();
        let mut errors = 0usize;
        let mut discovered: Vec<Pool> = Vec::new();

        // ---- 発見: 各ネットワーク top pools（page1）
        for network in &networks {
            tokio::time::sleep(Duration::from_millis(cfg.gt_interval_ms)).await;
            let url = format!(
                "{GT_BASE}/networks/{}/pools?page=1&include=base_token%2Cquote_token",
                network.gt
            );
            match send_json(client.get(&url)).await {
                Ok(body) => discovered.extend(parse_pools(network, &body)),
                Err(e) => {
                    errors += 1;
                    write_error_row(&mut file, ts, round, network.gt, &format!("gt pools: {e}"));
                }
            }
        }

        // ---- フィルター: 薄いプール・片側メジャー・出来高/取引数
        let mut pools: Vec<Pool> = discovered
            .into_iter()
            .filter(|p| {
                p.reserve_usd >= cfg.min_reserve
                    && p.reserve_usd <= cfg.max_reserve
                    && p.vol24_usd >= cfg.min_vol24
                    && p.txns24 >= cfg.min_txns24
                    && (is_major(&p.base_symbol) || is_major(&p.quote_symbol))
            })
            .collect();

        // 前ラウンド対象が top pools から落ちたら個別取得で追う（最大4件）。
        // 中央値5分持続は同一プールの連続サンプルが前提のため。
        let present: HashSet<String> = pools.iter().map(|p| p.key()).collect();
        let mut refetch = 0usize;
        for key in prev_keys.iter() {
            if present.contains(key) || refetch >= 4 {
                continue;
            }
            if let Some(prev) = prev_pools.get(key) {
                tokio::time::sleep(Duration::from_millis(cfg.gt_interval_ms)).await;
                let url = format!(
                    "{GT_BASE}/networks/{}/pools/{}?include=base_token%2Cquote_token",
                    prev.network.gt, prev.address
                );
                match send_json(client.get(&url)).await {
                    Ok(body) => {
                        refetch += 1;
                        pools.extend(parse_pools(prev.network, &body));
                    }
                    Err(e) => {
                        errors += 1;
                        write_error_row(
                            &mut file,
                            ts,
                            round,
                            prev.network.gt,
                            &format!("gt pool refetch {}: {e}", prev.address),
                        );
                    }
                }
            }
        }

        // ---- 参照価格（coins 一括）
        let mut ref_keys: Vec<String> = Vec::new();
        let mut seen_keys: HashSet<String> = HashSet::new();
        for p in &pools {
            for addr in [&p.base_addr, &p.quote_addr] {
                let k = format!("{}:{}", p.network.slug, addr);
                if seen_keys.insert(k.clone()) {
                    ref_keys.push(k);
                }
            }
        }
        let refs = if ref_keys.is_empty() {
            HashMap::new()
        } else {
            match fetch_refs(&client, &ref_keys).await {
                Ok(r) => r,
                Err(e) => {
                    errors += 1;
                    write_error_row(&mut file, ts, round, "", &format!("coins refs: {e}"));
                    HashMap::new()
                }
            }
        };

        // ---- raw_spread を計算し、割れの大きい順に選抜（前回対象は優先残留）
        struct Scored {
            pool: Pool,
            ref_ratio: f64,
            raw_gap: f64,
            raw_spread: f64,
            direction: &'static str,
            base_ref: RefPrice,
            quote_ref: RefPrice,
        }
        let mut scored: Vec<Scored> = Vec::new();
        let mut no_ref = 0usize;
        for p in pools {
            let base_ref = refs.get(&format!("{}:{}", p.network.slug, p.base_addr));
            let quote_ref = refs.get(&format!("{}:{}", p.network.slug, p.quote_addr));
            match (base_ref, quote_ref) {
                (Some(b), Some(q)) => {
                    let ref_ratio = b.price / q.price;
                    let (raw_gap, raw_spread, direction) = raw_spread(p.ratio, ref_ratio);
                    scored.push(Scored {
                        pool: p,
                        ref_ratio,
                        raw_gap,
                        raw_spread,
                        direction,
                        base_ref: b.clone(),
                        quote_ref: q.clone(),
                    });
                }
                _ => no_ref += 1,
            }
        }
        scored.sort_by(|a, b| {
            b.raw_spread
                .partial_cmp(&a.raw_spread)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut selected: Vec<Scored> = Vec::new();
        let mut rest: Vec<Scored> = Vec::new();
        for s in scored {
            if selected.len() < cfg.max_targets || prev_keys.contains(&s.pool.key()) {
                if selected.len() < cfg.max_targets + 4 {
                    selected.push(s);
                    continue;
                }
            }
            rest.push(s);
        }
        drop(rest);

        if selected.is_empty() {
            // 「候補なし（取得成功で0件）」と「取得失敗」を区別する heartbeat
            let warn = format!("no_target_pools; no_ref={no_ref}; errors={errors}");
            write_warn_row(&mut file, ts, round, &warn);
            println!("[{round}/{rounds}] ts={ts} 対象0件 no_ref={no_ref} errors={errors}");
            prev_keys.clear();
            prev_pools.clear();
            let _ = file.flush();
            if round < rounds {
                tokio::time::sleep(Duration::from_secs(interval_sec)).await;
            }
            continue;
        }

        let gas_pct = cfg.gas_usd_2tx / TRADE_USD * 100.0;
        let mut best_line = String::new();
        let mut best_net = f64::MIN;
        let mut new_prev_keys: HashSet<String> = HashSet::new();
        let mut new_prev_pools: HashMap<String, Pool> = HashMap::new();

        for s in &selected {
            let p = &s.pool;
            new_prev_keys.insert(p.key());
            new_prev_pools.insert(p.key(), p.clone());

            let (fee_pct, fee_known) = match p.fee_pct {
                Some(f) => (f, 1),
                None => (0.30, 0), // 不明時は前提0.30%（fee_known=0 で区別）
            };
            let impact_pct = TRADE_USD / p.reserve_usd * 100.0;
            let model = model_net(s.raw_spread, fee_pct, impact_pct, cfg.exit_fee_pct, gas_pct);
            let exit_check_required = s.raw_spread > RAW_EXIT_CHECK_PCT;

            // ---- 出口確認: model が合格水準、または raw > 5% のとき実測する
            let mut exit_out_usd: Option<f64> = None;
            let mut exit_net: Option<f64> = None;
            let mut exit_confirm_net: Option<f64> = None;
            let mut exit_confirmed = false;
            let mut warn = String::new();
            if model >= cfg.threshold || exit_check_required {
                // 入口で受け取る数量（プール spot、手数料・impact 控除後）
                let entry_cost_factor = 1.0 - (fee_pct + impact_pct) / 100.0;
                let (src, dst, amount_tokens, out_ref_price, out_decimals) = if s.direction
                    == "buy_base_sell_ref"
                {
                    // quote $65 分 -> base を受け取り、base を売って quote へ戻す
                    let base_amt = (TRADE_USD / s.quote_ref.price) / p.ratio * entry_cost_factor;
                    (
                        p.base_addr.as_str(),
                        p.quote_addr.as_str(),
                        base_amt,
                        s.quote_ref.price,
                        s.base_ref.decimals,
                    )
                } else {
                    // base $65 分を売って quote を受け取り、quote で base へ戻す
                    let quote_amt = (TRADE_USD / s.base_ref.price) * p.ratio * entry_cost_factor;
                    (
                        p.quote_addr.as_str(),
                        p.base_addr.as_str(),
                        quote_amt,
                        s.base_ref.price,
                        s.quote_ref.decimals,
                    )
                };
                let amount_raw = amount_tokens * 10f64.powi(out_decimals as i32);
                tokio::time::sleep(Duration::from_millis(cfg.relay_interval_ms)).await;
                match fetch_relay_exit(&client, p.network.chain_id, src, dst, amount_raw).await {
                    Ok((out_tokens, relay_gas)) => {
                        let out_usd = out_tokens * out_ref_price;
                        // ガス: Relay 出口ガス実測 + 入口ガス想定（2tx前提の半分）
                        let gas = relay_gas + cfg.gas_usd_2tx / 2.0;
                        let net = (out_usd / TRADE_USD - 1.0) * 100.0 - gas / TRADE_USD * 100.0;
                        exit_out_usd = Some(out_usd);
                        exit_net = Some(net);
                        if exit_check_required {
                            if net >= cfg.threshold {
                                // raw > 5% は出口 quote をもう1回取り、2回とも
                                // 合格水準以上で初めて「出口確認済み」とする
                                tokio::time::sleep(Duration::from_millis(cfg.relay_interval_ms))
                                    .await;
                                match fetch_relay_exit(
                                    &client,
                                    p.network.chain_id,
                                    src,
                                    dst,
                                    amount_raw,
                                )
                                .await
                                {
                                    Ok((out2, gas2)) => {
                                        let out2_usd = out2 * out_ref_price;
                                        let net2 = (out2_usd / TRADE_USD - 1.0) * 100.0
                                            - (gas2 + cfg.gas_usd_2tx / 2.0) / TRADE_USD * 100.0;
                                        exit_confirm_net = Some(net2);
                                        exit_confirmed = net2 >= cfg.threshold;
                                        if !exit_confirmed {
                                            warn = "exit_unconfirmed: second exit quote below threshold"
                                                .to_string();
                                        }
                                    }
                                    Err(e) => {
                                        warn = format!("exit_unconfirmed: confirm quote: {e}");
                                    }
                                }
                            } else {
                                warn = "exit_unconfirmed: exit net below threshold".to_string();
                            }
                        }
                    }
                    Err(e) => {
                        warn = if exit_check_required {
                            format!("exit_unconfirmed: exit quote: {e}")
                        } else {
                            format!("exit quote: {e}")
                        };
                    }
                }
            }

            let net = exit_net.unwrap_or(model);
            let source_type = if exit_net.is_some() {
                "pool_quote+exec_exit"
            } else {
                "pool_quote"
            };
            let candidate = net >= cfg.candidate_pct;
            let qualified = qualified_gate(net, s.raw_spread, exit_confirmed, cfg.threshold);
            let key = format!("{}|{}", p.key(), s.direction);
            let (is_episode, episode_id) = tracker.record(&key, ts, qualified);

            // ---- 中央値5分持続
            let window = windows.entry(key.clone()).or_default();
            if let Some(&(last_ts, _)) = window.back() {
                if ts.saturating_sub(last_ts) > 180 {
                    window.clear(); // 空白が大きい窓は持続と数えない
                }
            }
            window.push_back((ts, net));
            while let Some(&(old_ts, _)) = window.front() {
                if ts.saturating_sub(old_ts) > MEDIAN_WINDOW_SEC {
                    window.pop_front();
                } else {
                    break;
                }
            }
            let values: Vec<f64> = window.iter().map(|&(_, n)| n).collect();
            let median_5m = median(&values);
            let span = match (window.front(), window.back()) {
                (Some(&(first, _)), Some(&(last, _))) => last.saturating_sub(first),
                _ => 0,
            };
            let qualified_persist = median_5m.map(|m| m >= cfg.threshold).unwrap_or(false)
                && span >= MEDIAN_MIN_SPAN_SEC
                && values.len() >= MEDIAN_MIN_SAMPLES
                && (!exit_check_required || exit_confirmed);
            let (is_persist_episode, _) = persist_tracker.record(&key, ts, qualified_persist);

            if net > best_net {
                best_net = net;
                best_line = format!(
                    "top {}/{} {} net {:+.3}% raw {:.3}% median5m {}",
                    p.network.gt,
                    p.name,
                    s.direction,
                    net,
                    s.raw_spread,
                    fmt(median_5m, 3)
                );
            }

            let _ = writeln!(
                file,
                "{ts},{round},{},{},{},{},{},{},{},{},{:.0},{:.0},{},{:.8},{:.8},{:.4},\
                 {:.4},{:.4},{fee_known},{:.4},{:.4},{:.4},{},{},{},{},{},{:.4},{},{},{},\
                 {},{},{},{},{},{},,{}",
                p.network.gt,
                p.address,
                clean(&p.dex_id),
                clean(&p.name),
                clean(&p.base_symbol),
                clean(&p.quote_symbol),
                s.direction,
                source_type,
                p.reserve_usd,
                p.vol24_usd,
                p.txns24,
                p.ratio,
                s.ref_ratio,
                s.raw_gap,
                s.raw_spread,
                fee_pct,
                impact_pct,
                gas_pct,
                model,
                fmt(exit_out_usd, 4),
                fmt(exit_net, 4),
                fmt(exit_confirm_net, 4),
                if exit_check_required { 1 } else { 0 },
                if exit_confirmed { 1 } else { 0 },
                net,
                fmt(median_5m, 4),
                values.len(),
                span,
                if candidate { 1 } else { 0 },
                if qualified { 1 } else { 0 },
                if qualified_persist { 1 } else { 0 },
                if is_episode { 1 } else { 0 },
                if episode_id > 0 {
                    episode_id.to_string()
                } else {
                    String::new()
                },
                if is_persist_episode { 1 } else { 0 },
                clean(&warn),
            );
        }

        prev_keys = new_prev_keys;
        prev_pools = new_prev_pools;
        println!(
            "[{round}/{rounds}] ts={ts} 対象{}件 no_ref={no_ref} errors={errors} \
             episodes={} persist_episodes={} | {}",
            selected.len(),
            tracker.total,
            persist_tracker.total,
            if best_line.is_empty() {
                "no target".into()
            } else {
                best_line
            }
        );
        let _ = file.flush();
        if round < rounds {
            tokio::time::sleep(Duration::from_secs(interval_sec)).await;
        }
    }
    println!(
        "done episodes={} persist_episodes={} -> {path}",
        tracker.total, persist_tracker.total
    );
}

fn write_error_row(file: &mut std::fs::File, ts: u64, round: u64, network: &str, error: &str) {
    // error 列（38列目）にだけ値を入れる。列数は CSV_HEADER と一致させる
    let mut fields = vec![String::new(); CSV_HEADER.split(',').count()];
    fields[0] = ts.to_string();
    fields[1] = round.to_string();
    fields[2] = network.to_string();
    fields[37] = clean(error);
    let _ = writeln!(file, "{}", fields.join(","));
}

fn write_warn_row(file: &mut std::fs::File, ts: u64, round: u64, warn: &str) {
    let mut fields = vec![String::new(); CSV_HEADER.split(',').count()];
    fields[0] = ts.to_string();
    fields[1] = round.to_string();
    fields[38] = clean(warn);
    let _ = writeln!(file, "{}", fields.join(","));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_spread_exact_reciprocal() {
        // base が参照比 -10%（pool/ref = 0.9）: gross は +11.11%（逆数）
        let (gap, spread, dir) = raw_spread(0.9, 1.0);
        assert!((gap - (-10.0)).abs() < 1e-9);
        assert!((spread - 11.1111).abs() < 0.001);
        assert_eq!(dir, "buy_base_sell_ref");
        // base が +10% 割高: gross は +10%
        let (gap, spread, dir) = raw_spread(1.1, 1.0);
        assert!((gap - 10.0).abs() < 1e-9);
        assert!((spread - 10.0).abs() < 1e-9);
        assert_eq!(dir, "sell_base_buy_ref");
        // 割れなし
        let (_, spread, _) = raw_spread(1540.0, 1540.0);
        assert!(spread.abs() < 1e-9);
    }

    #[test]
    fn model_net_subtracts_all_costs() {
        // raw 0.50 - fee 0.05 - impact 0.10 - exit 0.05 - gas 0.154 = 0.146
        let net = model_net(0.50, 0.05, 0.10, 0.05, 0.154);
        assert!((net - 0.146).abs() < 1e-9);
    }

    #[test]
    fn median_odd_and_even() {
        assert_eq!(median(&[0.3, 0.1, 0.2]), Some(0.2));
        assert_eq!(median(&[0.1, 0.2, 0.3, 0.4]), Some(0.25));
        assert_eq!(median(&[]), None);
        // 外れ値1件では中央値は合格水準に届かない（持続判定の要）
        assert!(median(&[0.0, 0.0, 0.0, 0.0, 5.0]).unwrap() < 0.25);
    }

    #[test]
    fn raw_over_5pct_requires_exit_confirmation() {
        // raw 6%・net 5% でも出口未確認なら qualified にならない
        assert!(!qualified_gate(5.0, 6.0, false, 0.25));
        assert!(qualified_gate(5.0, 6.0, true, 0.25));
        // raw 5% 以下は通常判定
        assert!(qualified_gate(0.30, 5.0, false, 0.25));
        assert!(!qualified_gate(0.20, 1.0, true, 0.25));
    }

    #[test]
    fn fee_from_pool_name() {
        assert_eq!(fee_from_name("USDC / WETH 0.05%"), Some(0.05));
        assert_eq!(fee_from_name("USDSC / USDC.e"), None);
        assert_eq!(fee_from_name("LINEA / WETH 0.339%"), Some(0.339));
    }

    #[test]
    fn episode_counts_starts_not_rows() {
        let mut tr = EpisodeTracker::default();
        assert_eq!(tr.record("a", 0, true), (true, 1));
        assert_eq!(tr.record("a", 60, true), (false, 1));
        assert_eq!(tr.record("a", 120, false), (false, 0));
        assert_eq!(tr.record("a", 180, true), (true, 2));
        assert_eq!(tr.total, 2);
    }

    #[test]
    fn parse_gt_pools_sample() {
        // 2026-12-20 実測の形（Ink WETH/USD₮0）
        let body: Value = serde_json::json!({
            "data": [{
                "attributes": {
                    "address": "0xABC0000000000000000000000000000000000001",
                    "name": "WETH / USD₮0 0.085%",
                    "base_token_price_quote_token": "1543.54",
                    "reserve_in_usd": "163849.8461",
                    "volume_usd": {"h24": "50000"},
                    "transactions": {"h24": {"buys": 30, "sells": 25}}
                },
                "relationships": {
                    "base_token": {"data": {"id": "ink_0x4200"}},
                    "quote_token": {"data": {"id": "ink_0x0200"}},
                    "dex": {"data": {"id": "ink-dex"}}
                }
            }],
            "included": [
                {"id": "ink_0x4200", "attributes": {"symbol": "WETH",
                    "address": "0x4200000000000000000000000000000000000006"}},
                {"id": "ink_0x0200", "attributes": {"symbol": "USD₮0",
                    "address": "0x0200c29006150606b650577bbe7b6248f58470c1"}}
            ]
        });
        let pools = parse_pools(&NETWORKS[2], &body);
        assert_eq!(pools.len(), 1);
        assert_eq!(pools[0].base_symbol, "WETH");
        assert_eq!(pools[0].fee_pct, Some(0.085));
        assert_eq!(pools[0].txns24, 55);
        assert!(is_major(&pools[0].base_symbol));
    }

    #[test]
    fn parse_relay_sample() {
        // 2026-12-20 実測: Ink USDC -> WETH $65 -> 0.0420786...
        let body: Value = serde_json::json!({
            "details": {"currencyOut": {"amountFormatted": "0.042078602053443568"}},
            "fees": {"gas": {"amountUsd": "0.002"}}
        });
        let (out, gas) = parse_relay(&body).unwrap();
        assert!((out - 0.0420786).abs() < 1e-7);
        assert!((gas - 0.002).abs() < 1e-9);
    }

    #[test]
    fn header_shape() {
        assert_eq!(CSV_HEADER.split(',').count(), 39);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
            "median_5m_pct",
            "qualified_persist",
            "is_episode",
            "is_persist_episode",
            "exit_check_required",
            "exit_confirmed",
            "source_type",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
    }

    #[test]
    fn networks_are_expansion_set() {
        assert_eq!(NETWORKS.len(), 7);
        // exp-007/025 の既存対象チェーンは含めない（拡張の範囲を固定）
        for gt in ["sonic", "unichain", "base", "arbitrum", "solana"] {
            assert!(
                NETWORKS.iter().all(|n| n.gt != gt),
                "{gt} should not be included"
            );
        }
    }
}
