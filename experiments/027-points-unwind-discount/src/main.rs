// 実験027: ポイント巻き戻し（points unwind）割引（型② インセンティブ/ポイント乖離）
// ポイント期待で買われていた LRT が、ポイント終了・スナップショット・
// 条件変更などで巻き戻されると、ETH 比で相対的に急落し、DEX 価格が
// 市場参照レートに対しても割引になる窓が出るのではないか、という型②の
// 仮説。誰が損をするか: ポイント目的で保有し、巻き戻しで投げる売り手。
// イベント検出は価格ベースの代理指標: 対象トークンの対ETH相対リターンが
// 基準時点（12〜25時間前）比で -3pp 以下になったら巻き戻しイベントと
// みなし、検出後6時間の窓内だけ合格に数える。公式発表の裏取りは
// 昇格前の必須条件（価格急落だけではポイント要因と断定しない）。
//   raw_spread_pct    = 参照レート比の割安度（コスト控除前、併記義務）
//   roundtrip_net_pct = 正常化想定 net（判定値）
//                     = 参照レート評価の得 − ガス2tx% − 保有コスト前提
//   exit_sellback_net_pct = 即時売り戻し quote の net（出口の床。参考）
// 参照レートは DefiLlama coins の市場価格比（償還レートではない）。
// source_type=market_ref のため合格しても仮昇格（要再測）。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 4032回 × 300秒 = 14日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5。イベント検出には
//         12時間以上の価格履歴が要るため、開始直後は窓が開かない）
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const LLAMA_COINS: &str = "https://coins.llama.fi/prices/current";
const TRADE_USD: f64 = 65.0;
const DEFAULT_THRESHOLD_PCT: f64 = 0.30; // 合格の形: 窓内 net +0.30%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.10;
const DEFAULT_EVENT_DROP_PP: f64 = -3.0; // 対ETH相対リターンがこれ以下でイベント
const DEFAULT_EVENT_WINDOW_SEC: u64 = 6 * 3600;
const BASELINE_MIN_AGE_SEC: u64 = 12 * 3600; // 基準時点は12〜25時間前
const BASELINE_MAX_AGE_SEC: u64 = 25 * 3600;
const DEFAULT_HOLD_COST_PCT: f64 = 0.05; // 正常化待ち保有コスト前提

const CSV_HEADER: &str = "timestamp,target,chain,network,token,eth_usd,token_usd,\
ref_rate_eth,buy_rate_eth,lst_amount,start_weth,rel_return_pp,baseline_age_h,\
event_id,event_active,raw_spread_pct,gas_usd,hold_cost_pct,roundtrip_net_pct,\
exit_sellback_net_pct,candidate,qualified,is_episode,episode_id,source_type,error,warn";

struct Pair {
    id: &'static str,
    chain: &'static str,
    network: u64,
    weth: &'static str,
    lst: &'static str,
    llama_key: &'static str,
    token: &'static str, // 相対リターン履歴のキー（同一トークンはチェーン横断で共有）
}

// 対象は exp-011 でアドレス検証済みの weETH / ezETH / rsETH（ポイント系 LRT）
const PAIRS: &[Pair] = &[
    Pair {
        id: "eth-weeth",
        chain: "ethereum",
        network: 1,
        weth: "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        lst: "0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
        llama_key: "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
        token: "weETH",
    },
    Pair {
        id: "eth-ezeth",
        chain: "ethereum",
        network: 1,
        weth: "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        lst: "0xbf5495efe5db9ce00f80364c8b423567e58d2110",
        llama_key: "ethereum:0xbf5495efe5db9ce00f80364c8b423567e58d2110",
        token: "ezETH",
    },
    Pair {
        id: "eth-rseth",
        chain: "ethereum",
        network: 1,
        weth: "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        lst: "0xa1290d69c65a6fe4df752f95823fae25cb99e5a7",
        llama_key: "ethereum:0xa1290d69c65a6fe4df752f95823fae25cb99e5a7",
        token: "rsETH",
    },
    Pair {
        id: "arb-weeth",
        chain: "arbitrum",
        network: 42161,
        weth: "0x82af49447d8a07e3bd95bd0d56f35241523fbab1",
        lst: "0x35751007a407ca6feffe80b3cb397736d2cf4dbe",
        llama_key: "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
        token: "weETH",
    },
    Pair {
        id: "arb-ezeth",
        chain: "arbitrum",
        network: 42161,
        weth: "0x82af49447d8a07e3bd95bd0d56f35241523fbab1",
        lst: "0x2416092f143378750bb29b79ed961ab195cceea5",
        llama_key: "ethereum:0xbf5495efe5db9ce00f80364c8b423567e58d2110",
        token: "ezETH",
    },
    Pair {
        id: "base-weeth",
        chain: "base",
        network: 8453,
        weth: "0x4200000000000000000000000000000000000006",
        lst: "0x04c0599ae5a44757c0af6f9ec3b93da8976c150a",
        llama_key: "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
        token: "weETH",
    },
    Pair {
        id: "base-ezeth",
        chain: "base",
        network: 8453,
        weth: "0x4200000000000000000000000000000000000006",
        lst: "0x2416092f143378750bb29b79ed961ab195cceea5",
        llama_key: "ethereum:0xbf5495efe5db9ce00f80364c8b423567e58d2110",
        token: "ezETH",
    },
];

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

/// 対ETH相対リターン（pp）: トークン変化率 − ETH変化率
fn rel_return_pp(token_now: f64, token_base: f64, eth_now: f64, eth_base: f64) -> f64 {
    ((token_now / token_base - 1.0) - (eth_now / eth_base - 1.0)) * 100.0
}
/// raw_spread: 参照レート比の割安度（正 = 割引）
fn raw_spread_pct(ref_rate: f64, buy_rate: f64) -> f64 {
    (ref_rate - buy_rate) / ref_rate * 100.0
}
/// 正常化想定 net（判定値）: 参照レート評価の得 − ガス2tx% − 保有コスト
fn normalization_net_pct(
    start_weth: f64,
    lst_amount: f64,
    ref_rate: f64,
    gas_usd: f64,
    hold_cost_pct: f64,
) -> f64 {
    (lst_amount * ref_rate / start_weth - 1.0) * 100.0 - gas_usd / TRADE_USD * 100.0 - hold_cost_pct
}
/// 即時売り戻し net（出口の床、参考値）
fn sellback_net_pct(start_weth: f64, back_weth: f64, gas_usd: f64) -> f64 {
    (back_weth / start_weth - 1.0) * 100.0 - gas_usd / TRADE_USD * 100.0
}
/// 基準時点の選択: 12〜25時間前のうち最も古い履歴点。無ければ None
/// （履歴不足でイベントを名乗らない）。
fn pick_baseline<'a>(hist: &'a VecDeque<(u64, f64, f64)>, ts: u64) -> Option<&'a (u64, f64, f64)> {
    hist.iter()
        .filter(|(t, _, _)| {
            let age = ts.saturating_sub(*t);
            (BASELINE_MIN_AGE_SEC..=BASELINE_MAX_AGE_SEC).contains(&age)
        })
        .min_by_key(|(t, _, _)| *t)
}

/// 429 サーキットブレーカー（exp-011 形式）。停止中は skipped: で分離。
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

async fn fetch_ref_prices(client: &reqwest::Client) -> Result<HashMap<String, f64>, String> {
    let mut keys: Vec<&str> = vec!["coingecko:ethereum"];
    for p in PAIRS {
        if !keys.contains(&p.llama_key) {
            keys.push(p.llama_key);
        }
    }
    let url = format!(
        "{}/{}",
        env_str("LLAMA_BASE_URL", LLAMA_COINS),
        keys.join(",")
    );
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
        body["error"]
            .as_str()
            .unwrap_or("destAmount missing")
            .to_string()
    })?;
    Ok(Quote {
        dest_amount: dest_raw / 1e18,
        gas_usd: parse_f64(&route["gasCostUSD"]).unwrap_or(0.0),
    })
}
async fn fetch_quote(
    client: &reqwest::Client,
    network: u64,
    src: &str,
    dest: &str,
    amount: f64,
) -> Result<Quote, String> {
    let amount_raw = (amount * 1e18) as u128;
    let base = env_str("PARASWAP_BASE_URL", PARASWAP_BASE);
    let url = format!(
        "{base}?srcToken={src}&destToken={dest}&amount={amount_raw}\
         &srcDecimals=18&destDecimals=18&side=SELL&network={network}"
    );
    let body = get_json(client, &url).await?;
    parse_paraswap(&body)
}

#[derive(Default)]
struct TokenState {
    hist: VecDeque<(u64, f64, f64)>, // (ts, token_usd, eth_usd)
    event_id: u64,
    event_until: u64,
    qualified_in_event: bool,
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 4032); // 14日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let event_drop_pp = env_f64("EVENT_DROP_PP", DEFAULT_EVENT_DROP_PP);
    let event_window = env_u64("EVENT_WINDOW_SEC", DEFAULT_EVENT_WINDOW_SEC);
    let hold_cost = env_f64("HOLD_COST_PCT", DEFAULT_HOLD_COST_PCT);
    let quote_interval_ms = env_u64("QUOTE_INTERVAL_MS", 4000); // exp-011 の429教訓
    let trip = env_u64("PARASWAP_429_TRIP", 3).max(1);
    let cooldown = env_u64("PARASWAP_COOLDOWN_ROUNDS", 6);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-027 points-unwind-discount: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% event_drop={event_drop_pp}pp window={event_window}s -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("points-unwind-discount/0.1")
        .build()
        .expect("client");
    let mut tokens: HashMap<&str, TokenState> = HashMap::new();
    let mut circuits: HashMap<&str, Circuit> = HashMap::new();
    let mut last_eth_usd: Option<f64> = None;
    let mut next_episode_id: u64 = 0;

    for round in 1..=rounds {
        let ts = now_unix();
        let (prices, ref_err) = match fetch_ref_prices(&client).await {
            Ok(p) => (p, String::new()),
            Err(e) => (HashMap::new(), format!("ref: {e}")),
        };
        if let Some(p) = prices.get("coingecko:ethereum") {
            last_eth_usd = Some(*p);
        }
        let eth_usd = prices.get("coingecko:ethereum").copied().or(last_eth_usd);

        // トークン別: 履歴更新とイベント検出（チェーン横断で共有）
        // token -> (rel_return_pp, baseline_age_h, event_id, event_active)
        let mut token_info: HashMap<&str, (Option<f64>, Option<f64>, u64, bool)> = HashMap::new();
        for pair in PAIRS {
            if token_info.contains_key(pair.token) {
                continue;
            }
            let st = tokens.entry(pair.token).or_default();
            let token_usd = prices.get(pair.llama_key).copied();
            let (mut rel, mut age_h) = (None, None);
            if let (Some(tu), Some(eu)) = (token_usd, prices.get("coingecko:ethereum").copied()) {
                if let Some(&(bt, btu, beu)) = pick_baseline(&st.hist, ts) {
                    rel = Some(rel_return_pp(tu, btu, eu, beu));
                    age_h = Some((ts - bt) as f64 / 3600.0);
                }
                st.hist.push_back((ts, tu, eu));
                while st
                    .hist
                    .front()
                    .map(|(t, _, _)| ts.saturating_sub(*t) > BASELINE_MAX_AGE_SEC + 3600)
                    .unwrap_or(false)
                {
                    st.hist.pop_front();
                }
            }
            // イベント発火: 窓が開いていないときに相対急落を検出したら新規イベント
            if ts >= st.event_until {
                if let Some(r) = rel {
                    if r <= event_drop_pp {
                        st.event_id += 1;
                        st.event_until = ts + event_window;
                        st.qualified_in_event = false;
                        println!(
                            "  ⚠️ event: {} rel={r:.2}pp event_id={}",
                            pair.token, st.event_id
                        );
                    }
                }
            }
            let active = ts < st.event_until;
            token_info.insert(pair.token, (rel, age_h, st.event_id, active));
        }

        let mut errors = 0usize;
        let mut skipped = 0usize;
        let mut best = String::new();
        let mut best_net = f64::MIN;

        for pair in PAIRS {
            let (rel, age_h, event_id, event_active) = token_info
                .get(pair.token)
                .copied()
                .unwrap_or((None, None, 0, false));
            let token_usd = prices.get(pair.llama_key).copied();
            let ref_rate = match (token_usd, prices.get("coingecko:ethereum").copied()) {
                (Some(t), Some(e)) if e > 0.0 => Some(t / e),
                _ => None,
            };
            let warn = if age_h.is_none() {
                "baseline history <12h; event detection inactive; ref is market price"
            } else {
                "event is price-based proxy; verify points announcement; ref is market price"
            };
            // 行書き出し（列順は CSV_HEADER と一致させる）
            macro_rules! row {
                ($buy_rate:expr, $lst:expr, $start:expr, $raw:expr, $gas:expr,
                 $net:expr, $sellback:expr, $cand:expr, $qual:expr, $is_ep:expr,
                 $ep_id:expr, $error:expr) => {{
                    let _ = writeln!(
                        file,
                        "{ts},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{hold_cost:.4},\
                         {},{},{},{},{},{},market_ref,{},{}",
                        pair.id,
                        pair.chain,
                        pair.network,
                        pair.token,
                        cell(eth_usd, 4),
                        cell(token_usd, 4),
                        cell(ref_rate, 8),
                        cell($buy_rate, 8),
                        cell($lst, 8),
                        cell($start, 8),
                        cell(rel, 4),
                        cell(age_h, 2),
                        if event_id > 0 {
                            event_id.to_string()
                        } else {
                            String::new()
                        },
                        event_active as u8,
                        cell($raw, 4),
                        cell($gas, 4),
                        cell($net, 4),
                        cell($sellback, 4),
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
                row!(
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    false,
                    false,
                    false,
                    None,
                    &format!("no eth price yet; {ref_err}")
                );
                continue;
            };
            let start_weth = TRADE_USD / eth_price;

            let circuit = circuits.entry(pair.id).or_default();
            if circuit.should_skip(round) {
                skipped += 1;
                row!(
                    None,
                    None,
                    Some(start_weth),
                    None,
                    None,
                    None,
                    None,
                    false,
                    false,
                    false,
                    None,
                    &format!(
                        "skipped: paraswap circuit open (429; probe at round {})",
                        circuit.skip_until_round
                    )
                );
                continue;
            }

            let buy = fetch_quote(&client, pair.network, pair.weth, pair.lst, start_weth).await;
            tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
            let buy_q = match buy {
                Ok(q) => {
                    circuits
                        .entry(pair.id)
                        .or_default()
                        .record(round, false, trip, cooldown);
                    q
                }
                Err(e) => {
                    circuits
                        .entry(pair.id)
                        .or_default()
                        .record(round, is_429(&e), trip, cooldown);
                    errors += 1;
                    row!(
                        None,
                        None,
                        Some(start_weth),
                        None,
                        None,
                        None,
                        None,
                        false,
                        false,
                        false,
                        None,
                        &format!("buy quote: {e}")
                    );
                    continue;
                }
            };
            let buy_rate = start_weth / buy_q.dest_amount;

            let sell = fetch_quote(
                &client,
                pair.network,
                pair.lst,
                pair.weth,
                buy_q.dest_amount,
            )
            .await;
            tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
            let (sellback_net, gas_usd, sell_err) = match sell {
                Ok(q) => {
                    let g = buy_q.gas_usd + q.gas_usd;
                    (
                        Some(sellback_net_pct(start_weth, q.dest_amount, g)),
                        g,
                        String::new(),
                    )
                }
                Err(e) => {
                    circuits
                        .entry(pair.id)
                        .or_default()
                        .record(round, is_429(&e), trip, cooldown);
                    (None, buy_q.gas_usd * 2.0, format!("sellback quote: {e}"))
                }
            };

            let (raw, net) = match ref_rate {
                Some(r) => (
                    Some(raw_spread_pct(r, buy_rate)),
                    Some(normalization_net_pct(
                        start_weth,
                        buy_q.dest_amount,
                        r,
                        gas_usd,
                        hold_cost,
                    )),
                ),
                None => (None, None),
            };
            let error = if net.is_none() {
                errors += 1;
                format!("ref rate missing; {ref_err}")
            } else {
                sell_err
            };
            // 候補・合格はイベント窓内だけ数える（窓外 net は記録のみ）
            let cand = event_active && net.map(|n| n >= candidate_pct).unwrap_or(false);
            let qual = event_active && net.map(|n| n >= threshold).unwrap_or(false);
            // エピソード = イベント内で最初に qualified になった行（1イベント1件）
            let (is_ep, ep_id) = if qual {
                let st = tokens.entry(pair.token).or_default();
                if st.qualified_in_event {
                    (false, None)
                } else {
                    st.qualified_in_event = true;
                    next_episode_id += 1;
                    (true, Some(next_episode_id))
                }
            } else {
                (false, None)
            };
            if let Some(n) = net {
                if n > best_net {
                    best_net = n;
                    best = format!(
                        "{} net={n:.4}% event_active={}",
                        pair.id, event_active as u8
                    );
                }
            }
            row!(
                Some(buy_rate),
                Some(buy_q.dest_amount),
                Some(start_weth),
                raw,
                Some(gas_usd),
                net,
                sellback_net,
                cand,
                qual,
                is_ep,
                ep_id,
                &error
            );
        }
        println!(
            "[{round}/{rounds}] ts={ts} errors={errors} skipped={skipped} | {}",
            if best.is_empty() {
                "no quote".into()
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
    fn rel_return_and_event_threshold() {
        // トークン -5%、ETH -1% なら相対 -4pp でイベント帯
        let r = rel_return_pp(95.0, 100.0, 99.0, 100.0);
        assert!((r - (-4.0)).abs() < 1e-9);
        assert!(r <= DEFAULT_EVENT_DROP_PP);
        // 市場全体の下落（同率）では発火しない
        let flat = rel_return_pp(95.0, 100.0, 95.0, 100.0);
        assert!(flat.abs() < 1e-9 && flat > DEFAULT_EVENT_DROP_PP);
    }

    #[test]
    fn baseline_needs_12h_history() {
        let mut hist: VecDeque<(u64, f64, f64)> = VecDeque::new();
        let ts = 1_000_000;
        hist.push_back((ts - 3600, 100.0, 100.0)); // 1時間前は基準にしない
        assert!(pick_baseline(&hist, ts).is_none());
        hist.push_back((ts - 20 * 3600, 100.0, 100.0));
        hist.push_back((ts - 13 * 3600, 99.0, 100.0));
        // 12〜25時間前のうち最も古い点
        assert_eq!(pick_baseline(&hist, ts).unwrap().0, ts - 20 * 3600);
    }

    #[test]
    fn net_calculation() {
        assert!((raw_spread_pct(1.10, 1.089) - 1.0).abs() < 1e-9);
        // 開始0.0415 WETH で 0.0381 LRT、参照1.10、ガス計$0.04、保有0.05%
        // 得 = 0.0381*1.10/0.0415-1 = +0.988%、ガス0.062%と保有0.05%を引く
        let n = normalization_net_pct(0.0415, 0.0381, 1.10, 0.04, 0.05);
        assert!((n - 0.876).abs() < 0.02, "net={n}");
        assert!(n >= DEFAULT_THRESHOLD_PCT);
        // 即時売り戻しは床として負になりうる
        assert!(sellback_net_pct(0.0415, 0.0414, 0.04) < 0.0);
    }

    #[test]
    fn circuit_trips_and_probes() {
        let mut c = Circuit::default();
        c.record(1, true, 3, 6);
        c.record(2, true, 3, 6);
        assert!(!c.should_skip(3));
        c.record(3, true, 3, 6);
        assert!(c.should_skip(4) && !c.should_skip(9));
        c.record(9, true, 3, 6); // プローブ再429で即再停止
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
        assert_eq!(CSV_HEADER.split(',').count(), 27);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
            "event_active",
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
