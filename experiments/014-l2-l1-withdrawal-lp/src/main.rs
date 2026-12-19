// 実験014: L2→L1出金遅延中のLP乖離（型④、2026-12-19 panel 新ネタ）
// Optimistic rollup の公式ブリッジ出金は約7日かかる。その間、即時出金を
// 前倒しする LP（Across / Relay 等のリレイヤー）が資本を立て替えるため、
// 出金側（L2→L1）見積もりには LP の在庫・資本コストがプレミアムとして
// 織り込まれる。逆に LP が L2 側在庫を戻したい局面では入金側が甘くなり、
// 往復で取れる乖離が生じうる。Ethereum をハブに成熟L2 3チェーン
// （Arbitrum / Optimism / Base）との USDC 両方向見積もりをポーリングし、
// あわせて Paraswap の ETH 実行価格（L2 vs L1）の乖離を参照列に記録する。
// exp-010（成熟L2間）/ exp-012（新興L2⇔Base）との違いは、公式出金に
// 7日遅延がある L2→L1 方向そのものを対象にすること。
//   oneway_net_pct         = (着金額/65 - 1)*100 - 起点ガス%
//   roundtrip_best_net_pct = 往路 quote × 復路 quote（最良プロバイダ）- ガス2tx%
//   lp_asymmetry_pct       = 逆方向最良 raw_spread - この方向 raw_spread
//                            （正 = この方向が逆方向より割高。出金行で正に
//                            大きければ出金プレミアム）
//   l2_eth_discount_pct    = (1 - L2のETH価格/L1のETH価格)*100
//                            （正 = L2 の ETH が L1 より割安。参照値、判定には使わない）
// 教訓（2026-12-16 判定）: 合格の形は quote 差ではなく手数料後往復 net で書く。
// exp-009 の教訓: 出口込みでないと数えない（往復 net が判定値）。
// panel 改善（2026-12-19）: source_type 列を必須化。本実験の見積もりは
// 全て aggregator_best（ブリッジLP/アグリゲーター最良 quote）であり、
// pool_quote ではないため、合格しても「仮昇格（要再測）」扱いになる。
// 合格の形: roundtrip net +0.50%以上が15分持続するエピソードが14日で2回以上。
// 終了条件: 候補（+0.25%以上）0件、またはエラー率20%超。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし（見積もり取得のみ）。
// Relay 429 対策は exp-010/012 と同じ（呼び出し間隔1500ms＋経路別
// サーキットブレーカー）。停止中の行は error 列に skipped と明記し、
// 実APIエラー率の分母から除く。
// 使い方: cargo run --release（ROUNDS / INTERVAL_SEC は環境変数で変更可。
//         既定 20160回 × 60秒 = 14日分。動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ACROSS_BASE: &str = "https://app.across.to/api/suggested-fees";
const RELAY_QUOTE: &str = "https://api.relay.link/quote";
const PARASWAP_PRICES: &str = "https://api.paraswap.io/prices/";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DECIMALS: u32 = 6; // 全対象 USDC 6桁
const DEFAULT_THRESHOLD_PCT: f64 = 0.50; // 合格の形: 往復 net +0.50%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.25; // 候補帯（Fail Fast 判定用）
const PERSIST_SEC: u64 = 900; // 合格の形: 15分持続
                              // Across は起点 tx ガスを見積もりに含めない（relayGasFee は着金額から控除済み）。
                              // 起点ガスは仮定し環境変数で上書き可（DESIGN の留保参照）。
                              // L1 起点はガス変動が大きいため L2 起点と分けて持つ。
const DEFAULT_ORIGIN_GAS_USD: f64 = 0.01; // L2 起点
const DEFAULT_L1_ORIGIN_GAS_USD: f64 = 0.02; // L1 起点（2026-12-19 Relay 実測 $0.012 が根拠）
                                             // Relay 対策（exp-010/012 と同じ）: 呼び出し前間隔と経路別サーキットブレーカー。
                                             // env で上書き可: RELAY_INTERVAL_MS / RELAY_429_TRIP / RELAY_COOLDOWN_ROUNDS
const DEFAULT_RELAY_INTERVAL_MS: u64 = 1500;
const DEFAULT_RELAY_429_TRIP: u64 = 3; // 連続429この回数で経路を一時停止
const DEFAULT_RELAY_COOLDOWN_ROUNDS: u64 = 30; // 停止ラウンド数（約30分）後に1回プローブ
                                               // Relay quote は user アドレス必須だが見積もりのみで署名・残高は不要（実測確認済み）
const DUMMY_USER: &str = "0x0000000000000000000000000000000000000001";
// panel 改善（2026-12-19）: 判定ゲート提出時の参照源種別タグ。
// 本実験は全行 aggregator_best（pool_quote / market_ref ではない）。
const SOURCE_TYPE: &str = "aggregator_best";

const CSV_HEADER: &str = "timestamp,provider,source_type,from_chain,to_chain,amount_in_usd,\
amount_out_usd,raw_spread_pct,oneway_net_pct,gas_usd,fill_time_sec,\
roundtrip_best_net_pct,roundtrip_via,lp_asymmetry_pct,l2_eth_discount_pct,\
above_candidate,qualified_persist,error";

struct Chain {
    id: &'static str,
    chain_id: u64,
    usdc: &'static str,
    weth: &'static str,
}

// ハブ（L1）: Ethereum。公式ブリッジ出金の着地点
const HUB: Chain = Chain {
    id: "ethereum",
    chain_id: 1,
    usdc: "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48",
    weth: "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2",
};

// 成熟L2 3チェーン（2026-12-19 curl 実測: 全て Across / Relay 両方向
// quote 可、Paraswap ETH 価格も取得可。USDC は全て正規・6桁。
// いずれも公式ブリッジ出金に約7日のチャレンジ期間がある）
const SPOKES: &[Chain] = &[
    Chain {
        id: "arbitrum",
        chain_id: 42161,
        usdc: "0xaf88d065e77c8cC2239327C5EDb3A432268e5831",
        weth: "0x82aF49447D8a07e3bd95BD0d56f35241523fBab1",
    },
    Chain {
        id: "optimism",
        chain_id: 10,
        usdc: "0x0b2C639c533813f4Aa9D7837CAf62653d097Ff85",
        weth: "0x4200000000000000000000000000000000000006",
    },
    Chain {
        id: "base",
        chain_id: 8453,
        usdc: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        weth: "0x4200000000000000000000000000000000000006",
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

/// 片道 net%: 着金額の乖離から起点ガス%を引く（ブリッジ手数料は着金額に控除済み）
fn oneway_net_pct(amount_out_usd: f64, gas_usd: f64) -> f64 {
    (amount_out_usd / TRADE_USD - 1.0) * 100.0 - gas_usd / TRADE_USD * 100.0
}

/// raw_spread%: ガス控除前の純粋な着金額乖離（panel 改善: 推計値を含む
/// 実験は集計表に raw_spread 併記。oneway との差がガス仮定の寄与）
fn raw_spread_pct(amount_out_usd: f64) -> f64 {
    (amount_out_usd / TRADE_USD - 1.0) * 100.0
}

/// 往復 net%: 往路・復路とも $65 quote の着金額比を掛け、ガス2tx分を引く
fn roundtrip_net_pct(out_fwd: f64, out_rev: f64, gas_fwd: f64, gas_rev: f64) -> f64 {
    ((out_fwd / TRADE_USD) * (out_rev / TRADE_USD) - 1.0) * 100.0
        - (gas_fwd + gas_rev) / TRADE_USD * 100.0
}

/// LP非対称%: 逆方向最良 raw − この方向 raw。
/// 出金行（L2→L1）で正に大きいほど出金プレミアムが入金より重い。
fn lp_asymmetry_pct(this_raw: f64, reverse_best_raw: f64) -> f64 {
    reverse_best_raw - this_raw
}

/// L2 ETH 割引%: (1 − L2価格/L1価格)×100。正 = L2 の ETH が割安。
fn eth_discount_pct(l2_price: f64, l1_price: f64) -> f64 {
    (1.0 - l2_price / l1_price) * 100.0
}

/// 合格判定: 往復 net が閾値以上で PERSIST_SEC 以上続いているか
fn is_qualified(net_pct: f64, threshold: f64, since: Option<u64>, now: u64) -> bool {
    net_pct >= threshold
        && since
            .map(|s| now.saturating_sub(s) >= PERSIST_SEC)
            .unwrap_or(false)
}

/// 経路別サーキットブレーカー（Relay 429 対策、exp-010/012 と同じ）。
/// 連続429が trip 回に達した経路は cooldown ラウンド停止し、その後
/// 1回だけプローブする。プローブ成功で通常復帰、再び429なら再停止。
#[derive(Default)]
struct RouteCircuit {
    consecutive_429: u64,
    skip_until_round: u64, // このラウンド未満はスキップ（0 = 停止なし）
}

impl RouteCircuit {
    fn should_skip(&self, round: u64) -> bool {
        round < self.skip_until_round
    }
    /// 結果を記録する。is_429 のときだけ連続カウントを進める。
    fn record(&mut self, round: u64, is_429: bool, trip: u64, cooldown_rounds: u64) {
        if is_429 {
            self.consecutive_429 += 1;
            if self.consecutive_429 >= trip {
                self.skip_until_round = round + cooldown_rounds;
                // プローブで再び429なら即再停止できるよう、カウントは trip-1 に戻す
                self.consecutive_429 = trip.saturating_sub(1);
            }
        } else {
            self.consecutive_429 = 0;
            self.skip_until_round = 0;
        }
    }
}

fn is_http_429(err: &str) -> bool {
    err.contains("429")
}

struct Quote {
    amount_out_usd: f64,
    gas_usd: f64,
    fill_time_sec: Option<f64>,
}

fn parse_across(body: &Value, origin_gas_usd: f64) -> Result<Quote, String> {
    let out_raw = parse_f64(&body["outputAmount"]).ok_or_else(|| {
        body["message"]
            .as_str()
            .unwrap_or("outputAmount missing")
            .to_string()
    })?;
    Ok(Quote {
        amount_out_usd: out_raw / 10f64.powi(DECIMALS as i32),
        gas_usd: origin_gas_usd,
        fill_time_sec: parse_f64(&body["estimatedFillTimeSec"]),
    })
}

fn parse_relay(body: &Value) -> Result<Quote, String> {
    let out = parse_f64(&body["details"]["currencyOut"]["amountFormatted"]).ok_or_else(|| {
        body["message"]
            .as_str()
            .unwrap_or("currencyOut missing")
            .to_string()
    })?;
    Ok(Quote {
        amount_out_usd: out,
        gas_usd: parse_f64(&body["fees"]["gas"]["amountUsd"]).unwrap_or(0.0),
        fill_time_sec: parse_f64(&body["details"]["timeEstimate"]),
    })
}

/// Paraswap USDC→WETH $65 quote から ETH 実行価格（USD/ETH）を出す。
/// destAmount は WETH 18桁。価格 = 65 / 受取ETH量。
fn parse_paraswap_eth_price(body: &Value) -> Result<f64, String> {
    let dest_raw = parse_f64(&body["priceRoute"]["destAmount"]).ok_or_else(|| {
        body["error"]
            .as_str()
            .unwrap_or("destAmount missing")
            .to_string()
    })?;
    let eth_out = dest_raw / 1e18;
    if eth_out <= 0.0 {
        return Err("destAmount zero".into());
    }
    Ok(TRADE_USD / eth_out)
}

async fn send_json(req: reqwest::RequestBuilder) -> Result<Value, String> {
    // 取得失敗は最大3回再試行。ただし 403/429 は再試行せず即 error に残す
    // （レート制限を叩き続けず、「測定不能」を Fail Fast 材料として可視化する）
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
                last_err = format!("http {status}");
                if status.as_u16() == 403 || status.as_u16() == 429 {
                    return Err(last_err);
                }
            }
            Err(e) => last_err = format!("request: {e}"),
        }
    }
    Err(last_err)
}

async fn fetch_across(
    client: &reqwest::Client,
    from: &Chain,
    to: &Chain,
    origin_gas_usd: f64,
) -> Result<Quote, String> {
    let amount = (TRADE_USD * 10f64.powi(DECIMALS as i32)) as u64;
    let url = format!(
        "{ACROSS_BASE}?inputToken={}&outputToken={}&originChainId={}\
         &destinationChainId={}&amount={amount}",
        from.usdc, to.usdc, from.chain_id, to.chain_id
    );
    let body = send_json(client.get(&url)).await?;
    parse_across(&body, origin_gas_usd)
}

async fn fetch_relay(client: &reqwest::Client, from: &Chain, to: &Chain) -> Result<Quote, String> {
    let amount = ((TRADE_USD * 10f64.powi(DECIMALS as i32)) as u64).to_string();
    let payload = serde_json::json!({
        "user": DUMMY_USER,
        "originChainId": from.chain_id,
        "destinationChainId": to.chain_id,
        "originCurrency": from.usdc,
        "destinationCurrency": to.usdc,
        "amount": amount,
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

async fn fetch_eth_price(client: &reqwest::Client, chain: &Chain) -> Result<f64, String> {
    let amount = (TRADE_USD * 10f64.powi(DECIMALS as i32)) as u64;
    let url = format!(
        "{PARASWAP_PRICES}?srcToken={}&destToken={}&amount={amount}\
         &srcDecimals=6&destDecimals=18&side=SELL&network={}",
        chain.usdc, chain.weth, chain.chain_id
    );
    let body = send_json(client.get(&url)).await?;
    parse_paraswap_eth_price(&body)
}

struct Row {
    provider: &'static str,
    from: &'static Chain,
    to: &'static Chain,
    quote: Result<Quote, String>,
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 20160); // 14日 × 1440回/日
    let interval_sec = env_u64("INTERVAL_SEC", 60);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let origin_gas = env_f64("ORIGIN_GAS_USD", DEFAULT_ORIGIN_GAS_USD);
    let l1_origin_gas = env_f64("L1_ORIGIN_GAS_USD", DEFAULT_L1_ORIGIN_GAS_USD);
    let relay_interval_ms = env_u64("RELAY_INTERVAL_MS", DEFAULT_RELAY_INTERVAL_MS);
    let relay_429_trip = env_u64("RELAY_429_TRIP", DEFAULT_RELAY_429_TRIP).max(1);
    let relay_cooldown = env_u64("RELAY_COOLDOWN_ROUNDS", DEFAULT_RELAY_COOLDOWN_ROUNDS);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-014 l2-l1-withdrawal-lp: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% candidate={candidate}% trade=${TRADE_USD} \
         relay_interval={relay_interval_ms}ms relay_429_trip={relay_429_trip} \
         relay_cooldown={relay_cooldown}rounds -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("l2-l1-withdrawal-lp/0.1")
        .build()
        .expect("client");

    // 持続追跡: "provider:from->to" -> 往復 net が閾値超えを続けている開始時刻
    let mut above_since: HashMap<String, u64> = HashMap::new();
    // Relay 経路別サーキットブレーカー: "from->to" -> 状態（Across には適用しない）
    let mut relay_circuits: HashMap<String, RouteCircuit> = HashMap::new();

    for round in 1..=rounds {
        let ts = now_unix();

        // 参照値: Paraswap ETH 実行価格（L1 + L2×3）。取得失敗は割引列を
        // 空欄にして件数だけ表示する（0 で偽装しない。判定値ではないため
        // 行の error にはしない）
        let mut eth_prices: HashMap<&str, f64> = HashMap::new();
        let mut ref_errors = 0usize;
        for chain in std::iter::once(&HUB).chain(SPOKES.iter()) {
            tokio::time::sleep(Duration::from_millis(300)).await;
            match fetch_eth_price(&client, chain).await {
                Ok(p) => {
                    eth_prices.insert(chain.id, p);
                }
                Err(_) => ref_errors += 1,
            }
        }
        let discount_of = |spoke_id: &str| -> Option<f64> {
            match (eth_prices.get(spoke_id), eth_prices.get(HUB.id)) {
                (Some(&l2), Some(&l1)) => Some(eth_discount_pct(l2, l1)),
                _ => None,
            }
        };

        // 全方向 × 2プロバイダの quote を先に集める（往復計算に復路が要る）
        let mut rows: Vec<Row> = Vec::new();
        // ハブ Ethereum <-> 成熟L2 3チェーンの両方向のみ（L2同士は測らない。
        // 出金遅延プレミアムは「L2→L1」で見るのが仮説の核）
        let mut routes: Vec<(&Chain, &Chain)> = Vec::new();
        for spoke in SPOKES {
            routes.push((spoke, &HUB)); // 出金方向を先に
            routes.push((&HUB, spoke)); // 入金方向
        }
        for (from, to) in routes {
            for provider in ["across", "relay"] {
                let quote = if provider == "across" {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    // Across 起点ガス仮定は起点が L1 か L2 かで分ける
                    let gas = if from.chain_id == HUB.chain_id {
                        l1_origin_gas
                    } else {
                        origin_gas
                    };
                    fetch_across(&client, from, to, gas).await
                } else {
                    let route = format!("{}->{}", from.id, to.id);
                    let circuit = relay_circuits.entry(route).or_default();
                    if circuit.should_skip(round) {
                        Err(format!(
                            "skipped: relay circuit open (429 x{relay_429_trip}; probe at round {})",
                            circuit.skip_until_round
                        ))
                    } else {
                        tokio::time::sleep(Duration::from_millis(relay_interval_ms)).await;
                        let q = fetch_relay(&client, from, to).await;
                        let is_429 = q.as_ref().err().map(|e| is_http_429(e)).unwrap_or(false);
                        circuit.record(round, is_429, relay_429_trip, relay_cooldown);
                        q
                    }
                };
                rows.push(Row {
                    provider,
                    from,
                    to,
                    quote,
                });
            }
        }

        // 復路 quote の索引: (from_id, to_id, provider) -> (着金額, ガス)
        let mut index: HashMap<(&str, &str, &str), (f64, f64)> = HashMap::new();
        for r in &rows {
            if let Ok(q) = &r.quote {
                index.insert(
                    (r.from.id, r.to.id, r.provider),
                    (q.amount_out_usd, q.gas_usd),
                );
            }
        }

        let mut above_now: Vec<String> = Vec::new();
        let mut best_line = String::new();
        let mut best_net = f64::MIN;
        let mut errors = 0usize;
        let mut skipped = 0usize;

        for r in &rows {
            let key = format!("{}:{}->{}", r.provider, r.from.id, r.to.id);
            // この行の L2（ハブでない側）の ETH 割引参照値
            let spoke_id = if r.from.id == HUB.id {
                r.to.id
            } else {
                r.from.id
            };
            let discount = discount_of(spoke_id);
            match &r.quote {
                Ok(q) => {
                    let raw = raw_spread_pct(q.amount_out_usd);
                    let oneway = oneway_net_pct(q.amount_out_usd, q.gas_usd);
                    // 復路は最良プロバイダ（同一でも別でも可）で往復 net を出す。
                    // あわせて逆方向最良 raw から LP非対称を出す
                    let mut rt_best: Option<(f64, &'static str)> = None;
                    let mut rev_best_raw: Option<f64> = None;
                    for rev_provider in ["across", "relay"] {
                        if let Some(&(out_rev, gas_rev)) =
                            index.get(&(r.to.id, r.from.id, rev_provider))
                        {
                            let rt =
                                roundtrip_net_pct(q.amount_out_usd, out_rev, q.gas_usd, gas_rev);
                            if rt_best.map(|(b, _)| rt > b).unwrap_or(true) {
                                rt_best = Some((rt, rev_provider));
                            }
                            let rev_raw = raw_spread_pct(out_rev);
                            if rev_best_raw.map(|b| rev_raw > b).unwrap_or(true) {
                                rev_best_raw = Some(rev_raw);
                            }
                        }
                    }
                    let (rt_net, rt_via) = match rt_best {
                        Some((v, p)) => (Some(v), p),
                        None => (None, ""),
                    };
                    let asymmetry = rev_best_raw.map(|rev| lp_asymmetry_pct(raw, rev));
                    let above_candidate = rt_net.map(|n| n >= candidate).unwrap_or(false);
                    if rt_net.map(|n| n >= threshold).unwrap_or(false) {
                        above_now.push(key.clone());
                    }
                    let qualified = rt_net
                        .map(|n| is_qualified(n, threshold, above_since.get(&key).copied(), ts))
                        .unwrap_or(false);
                    if let Some(n) = rt_net {
                        if n > best_net {
                            best_net = n;
                            best_line = format!(
                                "top {key} roundtrip {:+.3}% (via {rt_via}) oneway {:+.3}% asymmetry {}",
                                n,
                                oneway,
                                asymmetry
                                    .map(|a| format!("{a:+.3}%"))
                                    .unwrap_or_else(|| "n/a".into())
                            );
                        }
                    }
                    let fmt = |v: Option<f64>, prec: usize| match v {
                        Some(x) => format!("{x:.prec$}"),
                        None => String::new(),
                    };
                    let _ = writeln!(
                        file,
                        "{ts},{},{SOURCE_TYPE},{},{},{:.2},{:.6},{:.4},{:.4},{:.4},{},{},{},{},{},{},{},",
                        r.provider,
                        r.from.id,
                        r.to.id,
                        TRADE_USD,
                        q.amount_out_usd,
                        raw,
                        oneway,
                        q.gas_usd,
                        fmt(q.fill_time_sec, 0),
                        fmt(rt_net, 4),
                        rt_via,
                        fmt(asymmetry, 4),
                        fmt(discount, 4),
                        if above_candidate { 1 } else { 0 },
                        if qualified { 1 } else { 0 }
                    );
                }
                Err(e) => {
                    if e.starts_with("skipped:") {
                        skipped += 1;
                    } else {
                        errors += 1;
                    }
                    // 失敗を空欄でなく error 列に残す（「緑なのにデータなし」防止。
                    // 列数18を保つ: 数値列は空欄、above/qualified は 0。
                    // 参照値の割引だけは取得できていれば残す）
                    let discount_str = discount.map(|d| format!("{d:.4}")).unwrap_or_default();
                    let _ = writeln!(
                        file,
                        "{ts},{},{SOURCE_TYPE},{},{},{:.2},,,,,,,,,{discount_str},0,0,{}",
                        r.provider,
                        r.from.id,
                        r.to.id,
                        TRADE_USD,
                        e.replace(',', ";")
                    );
                }
            }
        }

        // 持続追跡の更新（合格の形は15分持続）
        above_since.retain(|k, _| above_now.contains(k));
        for key in &above_now {
            above_since.entry(key.clone()).or_insert(ts);
        }
        let sustained: Vec<String> = above_since
            .iter()
            .filter(|(_, &since)| ts.saturating_sub(since) >= PERSIST_SEC)
            .map(|(k, since)| format!("{k}({}分)", (ts - since) / 60))
            .collect();
        println!(
            "[{round}/{rounds}] ts={ts} 閾値超え{}件 15分持続{:?} errors={errors} skipped={skipped} ref_errors={ref_errors} | {}",
            above_now.len(),
            sustained,
            if best_line.is_empty() {
                "no quote".into()
            } else {
                best_line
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
    fn oneway_and_roundtrip_net() {
        // 着金 $65.30・ガス $0.01: 片道 +0.446%
        assert!((oneway_net_pct(65.30, 0.01) - 0.4462).abs() < 0.001);
        // 往路 65.30 / 復路 64.95 / ガス計 $0.03: 往復 約 +0.338%
        let rt = roundtrip_net_pct(65.30, 64.95, 0.01, 0.02);
        assert!((rt - 0.3377).abs() < 0.001, "rt={rt}");
        // 平常時（2026-12-19 実測水準: 出金64.983/入金64.993）はマイナス
        assert!(roundtrip_net_pct(64.982733, 64.993299, 0.01, 0.02) < 0.0);
    }

    #[test]
    fn qualified_needs_threshold_and_persist() {
        // 閾値超えでも持続不足なら不合格（15分未満）
        assert!(!is_qualified(0.55, 0.50, Some(1000), 1000 + 899));
        // 15分持続で合格
        assert!(is_qualified(0.55, 0.50, Some(1000), 1000 + 900));
        // 持続しても閾値未満は不合格
        assert!(!is_qualified(0.49, 0.50, Some(1000), 1000 + 1800));
        // 開始時刻なし（初回検知ラウンド）は不合格
        assert!(!is_qualified(0.55, 0.50, None, 2000));
    }

    #[test]
    fn parse_across_sample() {
        // 2026-12-19 実測レスポンス（Arbitrum->Ethereum）の抜粋
        let body: Value = serde_json::json!({
            "estimatedFillTimeSec": 7,
            "outputAmount": "64982733"
        });
        let q = parse_across(&body, 0.01).unwrap();
        assert!((q.amount_out_usd - 64.982733).abs() < 1e-9);
        assert_eq!(q.gas_usd, 0.01);
        // エラー応答は message を返す
        let err: Value = serde_json::json!({"message": "Unsupported token"});
        assert_eq!(parse_across(&err, 0.01).err().unwrap(), "Unsupported token");
    }

    #[test]
    fn parse_relay_sample() {
        // 2026-12-19 実測レスポンス（Arbitrum->Ethereum）の抜粋
        let body: Value = serde_json::json!({
            "details": {
                "currencyOut": {"amountFormatted": "64.965054"},
                "timeEstimate": 6
            },
            "fees": {"gas": {"amountUsd": "0.002624"}}
        });
        let q = parse_relay(&body).unwrap();
        assert!((q.amount_out_usd - 64.965054).abs() < 1e-9);
        assert!((q.gas_usd - 0.002624).abs() < 1e-9);
        assert_eq!(q.fill_time_sec, Some(6.0));
    }

    #[test]
    fn parse_paraswap_eth_price_sample() {
        // 2026-12-19 実測: Ethereum で $65 -> 0.0415715... ETH（価格 $1563.57）
        let body: Value = serde_json::json!({
            "priceRoute": {"destAmount": "41571527952810806", "gasCostUSD": "0.015800"}
        });
        let price = parse_paraswap_eth_price(&body).unwrap();
        assert!((price - 1563.57).abs() < 0.01, "price={price}");
        // エラー応答は error を返す
        let err: Value = serde_json::json!({"error": "Invalid network"});
        assert_eq!(
            parse_paraswap_eth_price(&err).err().unwrap(),
            "Invalid network"
        );
    }

    #[test]
    fn asymmetry_and_discount_signs() {
        // 出金 raw -0.054% / 入金最良 raw -0.010%: 出金行の非対称は +0.044pp
        let a = lp_asymmetry_pct(-0.0538, -0.0103);
        assert!((a - 0.0435).abs() < 0.001, "a={a}");
        // 逆（入金行）は負になる
        assert!(lp_asymmetry_pct(-0.0103, -0.0538) < 0.0);
        // L2価格が L1 より安ければ割引は正（2026-12-19 実測: arb 1563.90 / eth 1563.57 は割高で負）
        assert!(eth_discount_pct(1563.90, 1563.57) < 0.0);
        assert!(eth_discount_pct(1550.0, 1563.57) > 0.0);
        assert!((eth_discount_pct(1563.57, 1563.57)).abs() < 1e-12);
    }

    #[test]
    fn relay_circuit_trips_and_probes() {
        let mut c = RouteCircuit::default();
        c.record(1, true, 3, 30);
        c.record(2, true, 3, 30);
        assert!(!c.should_skip(3));
        c.record(3, true, 3, 30);
        assert!(c.should_skip(4));
        assert!(c.should_skip(32));
        assert!(!c.should_skip(33));
        // プローブで再び429なら即再停止
        c.record(33, true, 3, 30);
        assert!(c.should_skip(34));
        assert!(!c.should_skip(63));
        // プローブ成功で通常復帰
        c.record(63, false, 3, 30);
        assert!(!c.should_skip(64));
        assert!(is_http_429("http 429 Too Many Requests"));
        assert!(!is_http_429("http 403 Forbidden"));
    }

    #[test]
    fn csv_header_has_18_columns_and_source_type() {
        assert_eq!(CSV_HEADER.split(',').count(), 18);
        assert!(CSV_HEADER.contains("source_type"));
        assert!(CSV_HEADER.contains("raw_spread_pct"));
        assert_eq!(SOURCE_TYPE, "aggregator_best");
        // エラー行フォーマットの列数も18（数値列空欄・above/qualified=0）
        let row = format!(
            "{},{},{SOURCE_TYPE},{},{},{:.2},,,,,,,,,{},0,0,{}",
            123, "relay", "arbitrum", "ethereum", TRADE_USD, "0.0213", "http 429"
        );
        assert_eq!(row.split(',').count(), 18, "row={row}");
    }

    #[test]
    fn spokes_and_hub_shape() {
        // 成熟L2 3チェーン、全て両社 quote 可（2026-12-19 実測）
        assert_eq!(SPOKES.len(), 3);
        assert_eq!(HUB.chain_id, 1);
        let ids: Vec<&str> = SPOKES.iter().map(|c| c.id).collect();
        assert_eq!(ids, vec!["arbitrum", "optimism", "base"]);
        // 1ラウンドの行数: 3チェーン × 両方向 × 2プロバイダ = 12
        assert_eq!(SPOKES.len() * 2 * 2, 12);
    }

    #[test]
    fn raw_spread_excludes_gas() {
        // 着金 $64.965（arbitrum->ethereum Relay 実測）: raw -0.054%
        assert!((raw_spread_pct(64.965054) - (-0.0538)).abs() < 0.001);
        assert!(oneway_net_pct(64.965054, 0.01) < raw_spread_pct(64.965054));
    }
}
