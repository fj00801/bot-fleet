// 実験032: LST/LRT ポイント付与終了直前の二次市場ディスカウント収束
//           （型② インセンティブ/ポイント乖離）
//
// ポイント付与の終了告知からスナップショット直前までの間、ポイント目的の
// 保有者が出口へ向かい、二次市場（DEX）価格が参照レートに対して割引に
// なる窓が出るのではないか、という型②の仮説。誰が損をするか: 終了告知後に
// ポイント期待を捨てて売る保有者。なぜ割引が残るか: スナップショット後の
// 収束（償還レート／正常化価格への戻り）が確実でなく、拘束と価格リスクを
// 買い手が負うため。
//
// exp-027（ポイント巻き戻し、事後リバーサル狙い）との分離:
//   exp-027 = 価格急落を検出してから6時間の「事後」窓。正常化想定 net。
//   exp-032 = 公式告知で事前宣言した「告知〜スナップショット直前」の窓だけ。
//             スナップショット以降（post_snapshot）は記録のみで合格に数えない。
// 両機で同じ割引を二重に合格へ数えないよう、窓の定義自体を分けてある。
//
// イベントは事前宣言が必須（exp-024 のメンテ窓と同じ後知恵防止）:
//   POINTS_END_EVENTS="label:token:announce_unix:snapshot_unix;..."
//   例: POINTS_END_EVENTS="etherfi_s5_end:weETH:1766000000:1766604800"
//   未宣言なら窓は開かず、全行 window_phase=no_event で記録される
//   （「窓なし」を「乖離なし」と誤読させない）。
//
//   raw_spread_pct        = 参照レート比の割安度（コスト控除前、併記義務）
//   roundtrip_net_pct     = 出口込み往復 net（判定値）
//                         = 収束出口評価の得 − ガス2tx% − 償還/スワップ
//                           手数料前提 − 保有コスト前提
//   exit_sellback_net_pct = 即時売り戻し quote の net（出口の床。参考）
// 参照レートは DefiLlama coins の市場価格比（償還レートではない）。
// 入口・売り戻し quote は Paraswap（アグリゲーター最良）のため
// source_type=aggregator_best。pool_quote（プール直接 quote）での再測を
// 通過するまでは、合格しても仮昇格（要再測）。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 4032回 × 300秒 = 14日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const LLAMA_COINS: &str = "https://coins.llama.fi/prices/current";
const TRADE_USD: f64 = 65.0;
const DEFAULT_THRESHOLD_PCT: f64 = 0.35; // 合格の形: 窓内 net +0.35%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.15;
const OBSERVE_DAYS: u64 = 14; // イベント前後14日を観測範囲として記録する
const DEFAULT_EXIT_FEE_PCT: f64 = 0.10; // 償還/スワップ手数料前提
const DEFAULT_HOLD_COST_PCT: f64 = 0.05; // 収束待ち保有コスト前提
const SANITY_RAW_MAX_PCT: f64 = 10.0; // |raw_spread| がこれ超は異常値として合格に数えない

const CSV_HEADER: &str = "timestamp,target,chain,network,token,event_label,window_phase,\
hrs_since_announce,hrs_to_snapshot,eth_usd,token_usd,ref_rate_eth,buy_rate_eth,lst_amount,\
start_weth,raw_spread_pct,gas_usd,exit_fee_pct,hold_cost_pct,roundtrip_net_pct,\
exit_sellback_net_pct,above_threshold,candidate,qualified,is_episode,episode_id,\
source_type,error,warn";

#[derive(Clone)]
struct Pair {
    id: String,
    chain: String,
    network: u64,
    weth: String,
    lst: String,
    llama_key: String,
    token: String, // イベント宣言の照合キー（例 weETH。id でも照合可）
}

// 既定対象は exp-011 でアドレス検証済みのポイント系 LRT 7ペア
// （exp-027 と同一。実在確認できる範囲に限定し、推測アドレスは入れない）。
fn default_pairs() -> Vec<Pair> {
    let weth_eth = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
    let weth_arb = "0x82af49447d8a07e3bd95bd0d56f35241523fbab1";
    let weth_base = "0x4200000000000000000000000000000000000006";
    let weeth = "0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee";
    let ezeth = "0xbf5495efe5db9ce00f80364c8b423567e58d2110";
    let rseth = "0xa1290d69c65a6fe4df752f95823fae25cb99e5a7";
    let mk = |id: &str, chain: &str, network: u64, weth: &str, lst: &str, llama: &str, token: &str| Pair {
        id: id.into(),
        chain: chain.into(),
        network,
        weth: weth.into(),
        lst: lst.into(),
        llama_key: llama.into(),
        token: token.into(),
    };
    vec![
        mk("eth-weeth", "ethereum", 1, weth_eth, weeth, &format!("ethereum:{weeth}"), "weETH"),
        mk("eth-ezeth", "ethereum", 1, weth_eth, ezeth, &format!("ethereum:{ezeth}"), "ezETH"),
        mk("eth-rseth", "ethereum", 1, weth_eth, rseth, &format!("ethereum:{rseth}"), "rsETH"),
        mk("arb-weeth", "arbitrum", 42161, weth_arb, "0x35751007a407ca6feffe80b3cb397736d2cf4dbe", &format!("ethereum:{weeth}"), "weETH"),
        mk("arb-ezeth", "arbitrum", 42161, weth_arb, "0x2416092f143378750bb29b79ed961ab195cceea5", &format!("ethereum:{ezeth}"), "ezETH"),
        mk("base-weeth", "base", 8453, weth_base, "0x04c0599ae5a44757c0af6f9ec3b93da8976c150a", &format!("ethereum:{weeth}"), "weETH"),
        mk("base-ezeth", "base", 8453, weth_base, "0x2416092f143378750bb29b79ed961ab195cceea5", &format!("ethereum:{ezeth}"), "ezETH"),
    ]
}

/// 対象の絞り込み・追加（設定可能化）。
/// TARGET_IDS="eth-weeth,arb-ezeth" で既定対象を絞る。
/// CUSTOM_TARGETS="id:chain:network:weth:lst:llama_key:token;..." で追加する
/// （全て18桁前提。アドレスの実在確認は宣言者の責任で、DESIGN に残すこと）。
/// 壊れた要素は数えて返し、呼び出し側が ⚠️ 表示する（黙って捨てない）。
fn build_pairs(target_ids: &str, custom: &str) -> (Vec<Pair>, usize) {
    let mut invalid = 0usize;
    let mut pairs = default_pairs();
    if !target_ids.trim().is_empty() {
        let want: HashSet<&str> = target_ids.split(',').map(|s| s.trim()).collect();
        pairs.retain(|p| want.contains(p.id.as_str()));
        invalid += want.len().saturating_sub(pairs.len());
    }
    for item in custom.split(';').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let f: Vec<&str> = item.split(':').collect();
        // llama_key 自体が "ethereum:0x..." とコロンを含むため 8 フィールド
        if f.len() != 8 {
            invalid += 1;
            continue;
        }
        match f[2].parse::<u64>() {
            Ok(network) if f.iter().all(|s| !s.is_empty()) => pairs.push(Pair {
                id: f[0].into(),
                chain: f[1].into(),
                network,
                weth: f[3].into(),
                lst: f[4].into(),
                llama_key: format!("{}:{}", f[5], f[6]),
                token: f[7].into(),
            }),
            _ => invalid += 1,
        }
    }
    (pairs, invalid)
}

#[derive(Clone, Debug, PartialEq)]
struct PointsEvent {
    label: String,
    token: String,
    announce_unix: u64,
    snapshot_unix: u64,
}

/// POINTS_END_EVENTS="label:token:announce_unix:snapshot_unix;..." を解釈。
/// announce < snapshot でない要素・壊れた要素は数えて返し ⚠️ 表示する。
fn parse_events(spec: &str) -> (Vec<PointsEvent>, usize) {
    let mut events = Vec::new();
    let mut invalid = 0usize;
    for item in spec.split(';').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let f: Vec<&str> = item.split(':').collect();
        if f.len() != 4 || f[0].is_empty() || f[1].is_empty() {
            invalid += 1;
            continue;
        }
        match (f[2].parse::<u64>(), f[3].parse::<u64>()) {
            (Ok(a), Ok(s)) if a < s => events.push(PointsEvent {
                label: f[0].into(),
                token: f[1].into(),
                announce_unix: a,
                snapshot_unix: s,
            }),
            _ => invalid += 1,
        }
    }
    (events, invalid)
}

#[derive(Clone, Debug, PartialEq)]
struct Window {
    phase: &'static str, // announce_to_snapshot / pre_announce / post_snapshot / outside / no_event
    label: String,
    hrs_since_announce: Option<f64>,
    hrs_to_snapshot: Option<f64>,
}
impl Window {
    fn eligible(&self) -> bool {
        self.phase == "announce_to_snapshot"
    }
}

/// 窓判定（exp-024/027 の窓判定パターン: 窓外も記録し、合格は窓内だけ）。
/// 対象イベント（token または pair id が一致）の中で優先順位
/// announce_to_snapshot > pre_announce / post_snapshot（近い方）> outside。
/// pre/post は告知14日前〜告知 / スナップショット〜14日後（観測範囲）。
/// スナップショット時刻ちょうど以降は post_snapshot（「直前」限定のため）。
fn classify_window(ts: u64, pair: &Pair, events: &[PointsEvent]) -> Window {
    let span = OBSERVE_DAYS * 24 * 3600;
    let mut best: Option<(u8, u64, &PointsEvent, &'static str)> = None;
    for ev in events.iter().filter(|e| e.token == pair.token || e.token == pair.id) {
        let (rank, dist, phase) = if ts >= ev.announce_unix && ts < ev.snapshot_unix {
            (0u8, 0u64, "announce_to_snapshot")
        } else if ts < ev.announce_unix && ev.announce_unix - ts <= span {
            (1, ev.announce_unix - ts, "pre_announce")
        } else if ts >= ev.snapshot_unix && ts - ev.snapshot_unix <= span {
            (1, ts - ev.snapshot_unix, "post_snapshot")
        } else {
            let d = if ts < ev.announce_unix {
                ev.announce_unix - ts
            } else {
                ts - ev.snapshot_unix
            };
            (2, d, "outside")
        };
        if best.map(|(r, d, _, _)| (rank, dist) < (r, d)).unwrap_or(true) {
            best = Some((rank, dist, ev, phase));
        }
    }
    match best {
        None => Window {
            phase: "no_event",
            label: String::new(),
            hrs_since_announce: None,
            hrs_to_snapshot: None,
        },
        Some((_, _, ev, phase)) => Window {
            phase,
            label: ev.label.clone(),
            hrs_since_announce: Some((ts as f64 - ev.announce_unix as f64) / 3600.0),
            hrs_to_snapshot: Some((ev.snapshot_unix as f64 - ts as f64) / 3600.0),
        },
    }
}

fn env_u64(k: &str, d: u64) -> u64 {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}
fn env_f64(k: &str, d: f64) -> f64 {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}
fn env_str(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}
fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
fn parse_f64(v: &Value) -> Option<f64> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64())
}
fn cell(v: Option<f64>, prec: usize) -> String {
    v.map(|x| format!("{x:.prec$}")).unwrap_or_default()
}
fn esc(s: &str) -> String {
    s.replace(',', ";").replace('\n', " ")
}

// ---- 純粋計算（テスト対象） ----

/// raw_spread: 参照レート比の割安度（正 = 割引、コスト控除前）
fn raw_spread_pct(ref_rate: f64, buy_rate: f64) -> f64 {
    (ref_rate - buy_rate) / ref_rate * 100.0
}
/// 出口込み往復 net（判定値）: 収束出口（参照レート評価）− ガス2tx%
/// − 償還/スワップ手数料前提 − 保有コスト前提。
/// スリッページ・プール手数料は入口 quote 自体に内包される。
fn roundtrip_net_pct(
    start_weth: f64,
    lst_amount: f64,
    ref_rate: f64,
    gas_usd: f64,
    exit_fee_pct: f64,
    hold_cost_pct: f64,
) -> f64 {
    (lst_amount * ref_rate / start_weth - 1.0) * 100.0
        - gas_usd / TRADE_USD * 100.0
        - exit_fee_pct
        - hold_cost_pct
}
/// 即時売り戻し net（出口の床、参考値）
fn sellback_net_pct(start_weth: f64, back_weth: f64, gas_usd: f64) -> f64 {
    (back_weth / start_weth - 1.0) * 100.0 - gas_usd / TRADE_USD * 100.0
}
/// 候補・合格判定: 窓内（告知〜スナップショット直前）かつ net 閾値以上
/// かつ raw_spread が sanity 範囲内。窓外 net は記録のみで数えない。
fn judge(window: &Window, net: Option<f64>, raw: Option<f64>, candidate_pct: f64, threshold: f64) -> (bool, bool, bool) {
    let above = net.map(|n| n >= threshold).unwrap_or(false);
    let sane = raw.map(|r| r.abs() <= SANITY_RAW_MAX_PCT).unwrap_or(false);
    let cand = window.eligible() && sane && net.map(|n| n >= candidate_pct).unwrap_or(false);
    let qual = window.eligible() && sane && above;
    (above, cand, qual)
}

/// 429 サーキットブレーカー（exp-011 / exp-027 形式）。停止中は skipped: で分離。
#[derive(Default)]
struct Circuit {
    consecutive_429: u64,
    skip_until_round: u64,
}
impl Circuit {
    fn should_skip(&self, round: u64) -> bool {
        round < self.skip_until_round
    }
    fn record(&mut self, round: u64, is_429: bool, trip: u64, cooldown: u64) {
        if is_429 {
            self.consecutive_429 += 1;
            if self.consecutive_429 >= trip {
                self.skip_until_round = round + cooldown;
                self.consecutive_429 = trip.saturating_sub(1);
            }
        } else {
            self.consecutive_429 = 0;
            self.skip_until_round = 0;
        }
    }
}
fn is_429(err: &str) -> bool {
    err.contains("429")
}

// ---- 取得 ----

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2 * attempt)).await;
        }
        match client.get(url).header("Accept", "application/json").send().await {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.map_err(|e| format!("body: {e}"))?;
                return serde_json::from_str(&text).map_err(|e| format!("json: {e}"));
            }
            Ok(resp) => {
                let s = resp.status();
                last = format!("http {s}");
                if s.as_u16() == 403 || s.as_u16() == 429 {
                    return Err(last); // 再試行せず error 列に即記録
                }
            }
            Err(e) => last = format!("request: {e}"),
        }
    }
    Err(last)
}

fn parse_llama_prices(body: &Value) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    if let Some(coins) = body["coins"].as_object() {
        for (k, v) in coins {
            if let Some(p) = parse_f64(&v["price"]) {
                out.insert(k.clone(), p);
            }
        }
    }
    out
}

async fn fetch_ref_prices(client: &reqwest::Client, pairs: &[Pair]) -> Result<HashMap<String, f64>, String> {
    let mut keys: Vec<&str> = vec!["coingecko:ethereum"];
    for p in pairs {
        if !keys.contains(&p.llama_key.as_str()) {
            keys.push(&p.llama_key);
        }
    }
    let url = format!("{}/{}", env_str("LLAMA_BASE_URL", LLAMA_COINS), keys.join(","));
    let body = get_json(client, &url).await?;
    let prices = parse_llama_prices(&body);
    if prices.is_empty() {
        return Err("llama: no prices".into());
    }
    Ok(prices)
}

struct Quote {
    dest_amount: f64,
    gas_usd: f64,
}
fn parse_paraswap(body: &Value) -> Result<Quote, String> {
    let route = &body["priceRoute"];
    let dest_raw = parse_f64(&route["destAmount"]).ok_or_else(|| {
        body["error"].as_str().unwrap_or("destAmount missing").to_string()
    })?;
    Ok(Quote {
        dest_amount: dest_raw / 1e18,
        gas_usd: parse_f64(&route["gasCostUSD"]).unwrap_or(0.0),
    })
}
async fn fetch_quote(client: &reqwest::Client, network: u64, src: &str, dest: &str, amount: f64) -> Result<Quote, String> {
    let amount_raw = (amount * 1e18) as u128;
    let base = env_str("PARASWAP_BASE_URL", PARASWAP_BASE);
    let url = format!(
        "{base}?srcToken={src}&destToken={dest}&amount={amount_raw}\
         &srcDecimals=18&destDecimals=18&side=SELL&network={network}"
    );
    let body = get_json(client, &url).await?;
    parse_paraswap(&body)
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 4032); // 14日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let exit_fee = env_f64("EXIT_FEE_PCT", DEFAULT_EXIT_FEE_PCT);
    let hold_cost = env_f64("HOLD_COST_PCT", DEFAULT_HOLD_COST_PCT);
    let quote_interval_ms = env_u64("QUOTE_INTERVAL_MS", 4000); // exp-011 の429教訓
    let trip = env_u64("PARASWAP_429_TRIP", 3).max(1);
    let cooldown = env_u64("PARASWAP_COOLDOWN_ROUNDS", 6);

    let (pairs, bad_targets) = build_pairs(&env_str("TARGET_IDS", ""), &env_str("CUSTOM_TARGETS", ""));
    if bad_targets > 0 {
        println!("⚠️ TARGET_IDS/CUSTOM_TARGETS の壊れた・未知の要素 {bad_targets} 件を無視した");
    }
    let (events, bad_events) = parse_events(&env_str("POINTS_END_EVENTS", ""));
    if bad_events > 0 {
        println!("⚠️ POINTS_END_EVENTS の壊れた要素 {bad_events} 件を無視した（label:token:announce_unix:snapshot_unix）");
    }
    if events.is_empty() {
        println!("⚠️ POINTS_END_EVENTS 未宣言: 窓は開かず全行 window_phase=no_event で記録する（合格は数えない）");
    } else {
        for ev in &events {
            println!(
                "  event {} token={} announce={} snapshot={}",
                ev.label, ev.token, ev.announce_unix, ev.snapshot_unix
            );
        }
    }
    if pairs.is_empty() {
        println!("⚠️ 対象ペアが0件。TARGET_IDS を確認すること");
        return;
    }

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new().create(true).append(true).open(&path).expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-032 lst-lrt-points-end-discount: pairs={} events={} rounds={rounds} \
         interval={interval_sec}s threshold={threshold}% -> {path}",
        pairs.len(),
        events.len()
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("lst-lrt-points-end-discount/0.1")
        .build()
        .expect("client");
    let mut circuits: HashMap<String, Circuit> = HashMap::new();
    let mut last_eth_usd: Option<f64> = None;
    // エピソード = イベント単位で最初に qualified になった行（1イベント1件。
    // 同一イベントの他チェーン行で水増ししない）
    let mut qualified_events: HashSet<String> = HashSet::new();
    let mut next_episode_id: u64 = 0;

    for round in 1..=rounds {
        let ts = now_unix();
        let (prices, ref_err) = match fetch_ref_prices(&client, &pairs).await {
            Ok(p) => (p, String::new()),
            Err(e) => (HashMap::new(), format!("ref: {e}")),
        };
        if !ref_err.is_empty() {
            println!("  ⚠️ 参照価格取得失敗: {ref_err}");
        }
        if let Some(p) = prices.get("coingecko:ethereum") {
            last_eth_usd = Some(*p);
        }
        let eth_usd = prices.get("coingecko:ethereum").copied().or(last_eth_usd);

        let mut errors = 0usize;
        let mut skipped = 0usize;
        let mut best = String::new();
        let mut best_net = f64::MIN;

        for pair in &pairs {
            let window = classify_window(ts, pair, &events);
            let token_usd = prices.get(&pair.llama_key).copied();
            let ref_rate = match (token_usd, prices.get("coingecko:ethereum").copied()) {
                (Some(t), Some(e)) if e > 0.0 => Some(t / e),
                _ => None,
            };
            let warn = if events.is_empty() {
                "no event declared; window never opens; ref is market price; aggregator_best only"
            } else if window.phase == "no_event" {
                "no declared event for this token; ref is market price; aggregator_best only"
            } else {
                "ref is market price not redemption rate; aggregator_best only; verify official announcement"
            };
            macro_rules! row {
                ($buy_rate:expr, $lst:expr, $start:expr, $raw:expr, $gas:expr,
                 $net:expr, $sellback:expr, $above:expr, $cand:expr, $qual:expr,
                 $is_ep:expr, $ep_id:expr, $error:expr) => {{
                    let _ = writeln!(
                        file,
                        "{ts},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{exit_fee:.4},\
                         {hold_cost:.4},{},{},{},{},{},{},{},aggregator_best,{},{}",
                        pair.id,
                        pair.chain,
                        pair.network,
                        pair.token,
                        esc(&window.label),
                        window.phase,
                        cell(window.hrs_since_announce, 2),
                        cell(window.hrs_to_snapshot, 2),
                        cell(eth_usd, 4),
                        cell(token_usd, 4),
                        cell(ref_rate, 8),
                        cell($buy_rate, 8),
                        cell($lst, 8),
                        cell($start, 8),
                        cell($raw, 4),
                        cell($gas, 4),
                        cell($net, 4),
                        cell($sellback, 4),
                        $above as u8,
                        $cand as u8,
                        $qual as u8,
                        $is_ep as u8,
                        $ep_id.map(|i: u64| i.to_string()).unwrap_or_default(),
                        esc($error),
                        esc(warn),
                    );
                }};
            }

            let Some(eth_price) = eth_usd else {
                errors += 1;
                row!(None, None, None, None, None, None, None, false, false, false, false, None,
                     &format!("⚠️ no eth price yet; {ref_err}"));
                continue;
            };
            let start_weth = TRADE_USD / eth_price;

            let circuit = circuits.entry(pair.id.clone()).or_default();
            if circuit.should_skip(round) {
                skipped += 1;
                row!(None, None, Some(start_weth), None, None, None, None, false, false, false, false, None,
                     &format!("skipped: paraswap circuit open (429; probe at round {})", circuit.skip_until_round));
                continue;
            }

            let buy = fetch_quote(&client, pair.network, &pair.weth, &pair.lst, start_weth).await;
            tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
            let buy_q = match buy {
                Ok(q) => {
                    circuits.entry(pair.id.clone()).or_default().record(round, false, trip, cooldown);
                    q
                }
                Err(e) => {
                    circuits.entry(pair.id.clone()).or_default().record(round, is_429(&e), trip, cooldown);
                    errors += 1;
                    println!("  ⚠️ {} buy quote: {e}", pair.id);
                    row!(None, None, Some(start_weth), None, None, None, None, false, false, false, false, None,
                         &format!("⚠️ buy quote: {e}"));
                    continue;
                }
            };
            if buy_q.dest_amount <= 0.0 {
                errors += 1;
                row!(None, Some(buy_q.dest_amount), Some(start_weth), None, Some(buy_q.gas_usd), None, None,
                     false, false, false, false, None, "⚠️ buy quote dest_amount <= 0");
                continue;
            }
            let buy_rate = start_weth / buy_q.dest_amount;

            let sell = fetch_quote(&client, pair.network, &pair.lst, &pair.weth, buy_q.dest_amount).await;
            tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
            let (sellback_net, gas_usd, sell_err) = match sell {
                Ok(q) => {
                    let g = buy_q.gas_usd + q.gas_usd;
                    (Some(sellback_net_pct(start_weth, q.dest_amount, g)), g, String::new())
                }
                Err(e) => {
                    circuits.entry(pair.id.clone()).or_default().record(round, is_429(&e), trip, cooldown);
                    println!("  ⚠️ {} sellback quote: {e}", pair.id);
                    (None, buy_q.gas_usd * 2.0, format!("⚠️ sellback quote: {e}"))
                }
            };

            let (raw, net) = match ref_rate {
                Some(r) => (
                    Some(raw_spread_pct(r, buy_rate)),
                    Some(roundtrip_net_pct(start_weth, buy_q.dest_amount, r, gas_usd, exit_fee, hold_cost)),
                ),
                None => (None, None),
            };
            let error = if net.is_none() {
                errors += 1;
                format!("⚠️ ref rate missing; {ref_err}")
            } else {
                sell_err
            };
            let (above, cand, qual) = judge(&window, net, raw, candidate_pct, threshold);
            let (is_ep, ep_id) = if qual && !qualified_events.contains(&window.label) {
                qualified_events.insert(window.label.clone());
                next_episode_id += 1;
                println!("  qualified event: {} {} net={:.4}%", window.label, pair.id, net.unwrap_or(0.0));
                (true, Some(next_episode_id))
            } else {
                (false, None)
            };
            if let Some(n) = net {
                if n > best_net {
                    best_net = n;
                    best = format!("{} net={n:.4}% phase={}", pair.id, window.phase);
                }
            }
            row!(Some(buy_rate), Some(buy_q.dest_amount), Some(start_weth), raw, Some(gas_usd), net,
                 sellback_net, above, cand, qual, is_ep, ep_id, &error);
        }
        println!(
            "[{round}/{rounds}] ts={ts} errors={errors} skipped={skipped} qualified_events={} | {}",
            qualified_events.len(),
            if best.is_empty() { "no quote".into() } else { best }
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

    fn pair(token: &str) -> Pair {
        default_pairs().into_iter().find(|p| p.token == token).unwrap()
    }
    fn ev() -> Vec<PointsEvent> {
        vec![PointsEvent {
            label: "test_end".into(),
            token: "weETH".into(),
            announce_unix: 10_000_000,
            snapshot_unix: 10_000_000 + 7 * 24 * 3600,
        }]
    }

    #[test]
    fn window_only_announce_to_snapshot_is_eligible() {
        let p = pair("weETH");
        let events = ev();
        let snap = events[0].snapshot_unix;
        // 告知前14日以内は pre_announce（記録のみ）
        let w = classify_window(10_000_000 - 3600, &p, &events);
        assert_eq!(w.phase, "pre_announce");
        assert!(!w.eligible());
        // 告知ちょうど〜スナップショット直前だけ eligible
        assert!(classify_window(10_000_000, &p, &events).eligible());
        assert!(classify_window(snap - 1, &p, &events).eligible());
        // スナップショット以降は post_snapshot（exp-027 の事後窓と分離）
        let w = classify_window(snap, &p, &events);
        assert_eq!(w.phase, "post_snapshot");
        assert!(!w.eligible());
        // 前後14日を超えたら outside、未宣言トークンは no_event
        assert_eq!(classify_window(10_000_000 - 15 * 24 * 3600, &p, &events).phase, "outside");
        assert_eq!(classify_window(snap + 15 * 24 * 3600, &p, &events).phase, "outside");
        assert_eq!(classify_window(10_000_000, &pair("ezETH"), &events).phase, "no_event");
        assert_eq!(classify_window(10_000_000, &p, &[]).phase, "no_event");
    }

    #[test]
    fn judge_requires_window_and_threshold() {
        let p = pair("weETH");
        let events = ev();
        let inside = classify_window(10_000_100, &p, &events);
        let after = classify_window(events[0].snapshot_unix + 100, &p, &events);
        // 窓内 net +0.40% は合格、窓外の同 net は above のみで合格に数えない
        assert_eq!(judge(&inside, Some(0.40), Some(0.60), 0.15, 0.35), (true, true, true));
        assert_eq!(judge(&after, Some(0.40), Some(0.60), 0.15, 0.35), (true, false, false));
        // 閾値未満は候補止まり / 候補未満はどちらでもない
        assert_eq!(judge(&inside, Some(0.20), Some(0.40), 0.15, 0.35), (false, true, false));
        assert_eq!(judge(&inside, Some(0.05), Some(0.25), 0.15, 0.35), (false, false, false));
        // 異常な raw_spread（stale・別トークン疑い）は合格に数えない
        assert_eq!(judge(&inside, Some(9.0), Some(20.0), 0.15, 0.35), (true, false, false));
        // net 欠損（取得失敗）はゼロ偽装せず全て false
        assert_eq!(judge(&inside, None, None, 0.15, 0.35), (false, false, false));
    }

    #[test]
    fn net_calculation_includes_all_costs() {
        assert!((raw_spread_pct(1.10, 1.089) - 1.0).abs() < 1e-9);
        // 開始0.0415 WETH で 0.0381 LRT、参照1.10、ガス計$0.04、
        // 償還/スワップ手数料0.10% + 保有0.05%
        // 得 = 0.0381*1.10/0.0415-1 = +0.988%、ガス0.062%・手数料・保有を引く
        let n = roundtrip_net_pct(0.0415, 0.0381, 1.10, 0.04, 0.10, 0.05);
        assert!((n - 0.776).abs() < 0.02, "net={n}");
        assert!(n >= DEFAULT_THRESHOLD_PCT);
        // コストを増やすと net は単調に下がる（手数料込み定義の確認）
        assert!(roundtrip_net_pct(0.0415, 0.0381, 1.10, 0.04, 0.60, 0.05) < DEFAULT_THRESHOLD_PCT);
        assert!(sellback_net_pct(0.0415, 0.0414, 0.04) < 0.0);
    }

    #[test]
    fn parse_events_and_targets() {
        let (events, bad) = parse_events("a_end:weETH:100:200;b_end:ezETH:300:200;broken");
        assert_eq!(events.len(), 1);
        assert_eq!(bad, 2); // announce>=snapshot と壊れた要素
        let (events, bad) = parse_events("");
        assert!(events.is_empty() && bad == 0);
        // 既定7ペア、絞り込みとカスタム追加
        let (pairs, bad) = build_pairs("", "");
        assert_eq!(pairs.len(), 7);
        assert_eq!(bad, 0);
        let (pairs, bad) = build_pairs("eth-weeth,unknown-id", "");
        assert_eq!(pairs.len(), 1);
        assert_eq!(bad, 1);
        let (pairs, bad) = build_pairs(
            "eth-weeth",
            "eth-foo:ethereum:1:0xweth:0xfoo:ethereum:0xfoo:FOO;broken",
        );
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[1].llama_key, "ethereum:0xfoo");
        assert_eq!(bad, 1);
    }

    #[test]
    fn circuit_trips_and_probes() {
        let mut c = Circuit::default();
        c.record(1, true, 3, 6);
        c.record(2, true, 3, 6);
        assert!(!c.should_skip(3));
        c.record(3, true, 3, 6);
        assert!(c.should_skip(4) && !c.should_skip(9));
        c.record(9, true, 3, 6);
        assert!(c.should_skip(10));
        assert!(is_429("http 429 Too Many Requests") && !is_429("http 403 Forbidden"));
    }

    #[test]
    fn parse_samples() {
        let q: Value = serde_json::json!({"priceRoute": {
            "destAmount": "38100000000000000", "gasCostUSD": "0.02"}});
        let parsed = parse_paraswap(&q).unwrap();
        assert!((parsed.dest_amount - 0.0381).abs() < 1e-12);
        let err: Value = serde_json::json!({"error": "Rate limit reached"});
        assert_eq!(parse_paraswap(&err).err().unwrap(), "Rate limit reached");
    }

    #[test]
    fn csv_header_has_mandatory_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 29);
        for col in [
            "event_label",
            "window_phase",
            "raw_spread_pct",
            "roundtrip_net_pct",
            "above_threshold",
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
