// 実験011: LRT/LST（weETH / ezETH / rsETH / wstETH）DEX ディスカウント監視（型②）
// Ethereum / Arbitrum / Base 上の LRT について、$65（約¥10,000）相当の WETH で
// Paraswap quote により買い、受け取った LRT を即座に逆 quote で売り戻す
// 「出口込み」net を測る。あわせて DefiLlama 参照価格との差（raw_spread）を
// 必ず併記する（2026-12-19 panel 改善: 推計値を含む実験は raw_spread 併記義務）。
//   raw_spread_pct   = (参照レート - 買いquote の実効レート) / 参照レート * 100
//                      参照レート = DefiLlama coins の LST価格 / ETH価格（市場参照）
//   entry_net_pct    = 参照レート評価での入口の得 - 買いガス%
//   net_discount_pct = (売り戻しWETH / 開始WETH - 1) * 100 - ガス2tx%
//                      ← 合格判定はこれ（出口込み）。quote 差だけでは判定しない
// 教訓（exp-001/005/009）: 入口の割安は出口の割引で消えることがある。
// 判定は出口込み net、raw_spread は「どこで何が起きたか」の記録。
// 読み取り専用・dry-run。鍵・発注コードなし。
// 2026-12-20 panel 結論: 初夜エラー率13.6%・全て Paraswap 429。
// 対策として quote 間隔を 1500ms -> 4000ms に延長（22 quote/ラウンドで
// 約88秒、300秒間隔内に収まる）、ペア別サーキットブレーカー
// （連続429で一時停止→定期プローブ、exp-010/012 と同形式）と
// 429 直後の追加バックオフを入れた。停止中の行は error 列に skipped と
// 明記し、実APIエラー率とは分けて数える（欠測を「候補なし」と読ませない）。
// 使い方: cargo run --release（ROUNDS / INTERVAL_SEC は環境変数で変更可。
//         既定 4032回 × 300秒 = 14日分。動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const LLAMA_COINS: &str = "https://coins.llama.fi/prices/current";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DEFAULT_THRESHOLD_PCT: f64 = 0.40; // 合格の形: 出口込み net +0.40%以上
const SUSTAIN_SEC: u64 = 1800; // 合格の形: 30分持続

// Paraswap 429 対策（env で上書き可）: QUOTE_INTERVAL_MS /
// PARASWAP_429_TRIP / PARASWAP_COOLDOWN_ROUNDS / PARASWAP_429_BACKOFF_MS
const DEFAULT_QUOTE_INTERVAL_MS: u64 = 4000; // 旧1500ms。初夜429率13.6%を受け延長
const DEFAULT_429_TRIP: u64 = 3; // 連続429この回数でペアを一時停止
const DEFAULT_COOLDOWN_ROUNDS: u64 = 6; // 停止ラウンド数（300秒間隔で約30分）後に1回プローブ
const DEFAULT_429_BACKOFF_MS: u64 = 15000; // 429直後、次の quote 前に追加で待つ

const CSV_HEADER: &str = "timestamp,pair,chain,network,ref_eth_usd,ref_lst_usd,\
ref_rate_eth,start_weth,lst_amount,implied_rate_eth,raw_spread_pct,entry_net_pct,\
back_weth,gas_buy_usd,gas_sell_usd,gas_usd,net_discount_pct,qualified,sustained_min,error";

struct Pair {
    id: &'static str,
    chain: &'static str,
    network: u64,            // Paraswap network id
    weth: &'static str,      // 18桁
    lst: &'static str,       // 18桁（全対象 DefiLlama coins で確認、DESIGN 参照）
    llama_key: &'static str, // DefiLlama coins の参照価格キー（mainnet アドレス）
}

// 対象11ペア（2026-12-19 Paraswap tokens API / DefiLlama coins / GeckoTerminal
// 検索でアドレス・桁数を検証し、Paraswap quote 実測で選定。詳細は DESIGN.md）
const PAIRS: &[Pair] = &[
    Pair {
        id: "eth-weeth",
        chain: "ethereum",
        network: 1,
        weth: "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        lst: "0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
        llama_key: "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
    },
    Pair {
        id: "eth-ezeth",
        chain: "ethereum",
        network: 1,
        weth: "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        lst: "0xbf5495efe5db9ce00f80364c8b423567e58d2110",
        llama_key: "ethereum:0xbf5495efe5db9ce00f80364c8b423567e58d2110",
    },
    Pair {
        id: "eth-rseth",
        chain: "ethereum",
        network: 1,
        weth: "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        lst: "0xa1290d69c65a6fe4df752f95823fae25cb99e5a7",
        llama_key: "ethereum:0xa1290d69c65a6fe4df752f95823fae25cb99e5a7",
    },
    Pair {
        id: "arb-weeth",
        chain: "arbitrum",
        network: 42161,
        weth: "0x82af49447d8a07e3bd95bd0d56f35241523fbab1",
        lst: "0x35751007a407ca6feffe80b3cb397736d2cf4dbe",
        llama_key: "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
    },
    Pair {
        id: "arb-ezeth",
        chain: "arbitrum",
        network: 42161,
        weth: "0x82af49447d8a07e3bd95bd0d56f35241523fbab1",
        lst: "0x2416092f143378750bb29b79ed961ab195cceea5",
        llama_key: "ethereum:0xbf5495efe5db9ce00f80364c8b423567e58d2110",
    },
    Pair {
        id: "arb-rseth",
        chain: "arbitrum",
        network: 42161,
        weth: "0x82af49447d8a07e3bd95bd0d56f35241523fbab1",
        lst: "0x4186bfc76e2e237523cbc30fd220fe055156b41f",
        llama_key: "ethereum:0xa1290d69c65a6fe4df752f95823fae25cb99e5a7",
    },
    Pair {
        id: "base-weeth",
        chain: "base",
        network: 8453,
        weth: "0x4200000000000000000000000000000000000006",
        lst: "0x04c0599ae5a44757c0af6f9ec3b93da8976c150a",
        llama_key: "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
    },
    Pair {
        id: "base-ezeth",
        chain: "base",
        network: 8453,
        weth: "0x4200000000000000000000000000000000000006",
        lst: "0x2416092f143378750bb29b79ed961ab195cceea5",
        llama_key: "ethereum:0xbf5495efe5db9ce00f80364c8b423567e58d2110",
    },
    Pair {
        id: "eth-wsteth",
        chain: "ethereum",
        network: 1,
        weth: "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        lst: "0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0",
        llama_key: "ethereum:0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0",
    },
    Pair {
        id: "arb-wsteth",
        chain: "arbitrum",
        network: 42161,
        weth: "0x82af49447d8a07e3bd95bd0d56f35241523fbab1",
        lst: "0x5979d7b546e38e414f7e9822514be443a4800529",
        llama_key: "ethereum:0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0",
    },
    Pair {
        id: "base-wsteth",
        chain: "base",
        network: 8453,
        weth: "0x4200000000000000000000000000000000000006",
        lst: "0xc1cba3fcea344f92d9239c08c0568f6f2f0ee452",
        llama_key: "ethereum:0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0",
    },
    // base-rseth はアドレス未確認のため v1 対象外（DESIGN.md 参照）
];

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
fn env_str(key: &str, default: &str) -> String {
    // テスト用に API base を差し替え可能にする（既定は本番 URL）
    std::env::var(key).unwrap_or_else(|_| default.to_string())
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

// ---- 純粋計算（テスト対象） ----

/// 買い quote の実効レート（LST 1枚あたり何 ETH か）
fn implied_rate_eth(start_weth: f64, lst_amount: f64) -> f64 {
    start_weth / lst_amount
}

/// raw_spread: 参照レート比で買いが何%割安か（正 = ディスカウント）
fn raw_spread_pct(ref_rate_eth: f64, implied_rate_eth: f64) -> f64 {
    (ref_rate_eth - implied_rate_eth) / ref_rate_eth * 100.0
}

/// entry_net: 参照レートで評価した入口の得（買いガス控除後）
fn entry_net_pct(start_weth: f64, lst_amount: f64, ref_rate_eth: f64, gas_buy_usd: f64) -> f64 {
    (lst_amount * ref_rate_eth / start_weth - 1.0) * 100.0 - gas_buy_usd / TRADE_USD * 100.0
}

/// net_discount: 出口込み net（買って即売り戻し、ガス2tx控除後）。判定はこれ。
fn net_discount_pct(start_weth: f64, back_weth: f64, gas_buy_usd: f64, gas_sell_usd: f64) -> f64 {
    (back_weth / start_weth - 1.0) * 100.0 - (gas_buy_usd + gas_sell_usd) / TRADE_USD * 100.0
}

/// エピソード判定: 閾値超えが SUSTAIN_SEC 以上連続しているか。
/// 集計は行数でなくエピソード数（連続区間 = 1エピソード）。DESIGN.md 参照。
fn episode_sustained(above_since: Option<u64>, ts: u64) -> bool {
    above_since
        .map(|since| ts.saturating_sub(since) >= SUSTAIN_SEC)
        .unwrap_or(false)
}

/// ペア別サーキットブレーカー（Paraswap 429 対策、exp-010/012 と同形式）。
/// 連続429が trip 回に達したペアは cooldown ラウンド停止し、その後
/// 1回だけプローブする。プローブ成功で通常復帰、再び429なら再停止。
/// 429 を出し続けるペアを叩き続けず、他ペアの測定と API 枠を守るための仕組み。
/// 停止中の行は error 列に skipped と明記し、実APIエラーとは分けて数える。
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

// ---- 取得 ----

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    // 取得失敗は最大3回再試行。ただし 403/429 は再試行せず即記録する
    // （exp-010 の教訓。再試行で制限を悪化させない。失敗は error 列に残す）
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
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

/// DefiLlama coins 参照価格（ETH + LST 4種）を1回で取る。キー -> USD価格
fn parse_llama_prices(body: &Value) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    if let Some(coins) = body["coins"].as_object() {
        for (key, v) in coins {
            if let Some(price) = parse_f64(&v["price"]) {
                out.insert(key.clone(), price);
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
    dest_amount: f64, // 18桁トークンの枚数（人間単位）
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

/// Paraswap 実行 quote（18桁 -> 18桁）。amount は人間単位。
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

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 4032); // 14日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let quote_interval_ms = env_u64("QUOTE_INTERVAL_MS", DEFAULT_QUOTE_INTERVAL_MS);
    let trip_429 = env_u64("PARASWAP_429_TRIP", DEFAULT_429_TRIP).max(1);
    let cooldown_rounds = env_u64("PARASWAP_COOLDOWN_ROUNDS", DEFAULT_COOLDOWN_ROUNDS);
    let backoff_429_ms = env_u64("PARASWAP_429_BACKOFF_MS", DEFAULT_429_BACKOFF_MS);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-011 lrt-lst-discount: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% trade=${TRADE_USD} quote_interval={quote_interval_ms}ms \
         paraswap_429_trip={trip_429} paraswap_cooldown={cooldown_rounds}rounds \
         paraswap_429_backoff={backoff_429_ms}ms -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("lrt-lst-discount/0.1")
        .build()
        .expect("client");

    // 持続時間の追跡: pair id -> 閾値超えが続いている開始時刻。
    // エラー行・閾値割れで区間は切れる（保守的に数える。DESIGN.md 参照）
    let mut above_since: HashMap<&'static str, u64> = HashMap::new();
    // ペア別サーキットブレーカー（Paraswap 429 対策）
    let mut circuits: HashMap<&'static str, RouteCircuit> = HashMap::new();
    // 429 直後に次の quote 前へ追加する待ち時間（1回だけ適用して消す）
    let mut pending_backoff_ms: u64 = 0;
    // サイズ決め用 ETH 価格。参照取得失敗時は直近値を流用し error 列に明記する
    let mut last_eth_usd: Option<f64> = None;

    for round in 1..=rounds {
        let ts = now_unix();
        let (ref_prices, ref_err) = match fetch_ref_prices(&client).await {
            Ok(p) => (p, String::new()),
            Err(e) => (HashMap::new(), format!("ref: {e}")),
        };
        let eth_usd = ref_prices
            .get("coingecko:ethereum")
            .copied()
            .or(last_eth_usd);
        if let Some(p) = ref_prices.get("coingecko:ethereum") {
            last_eth_usd = Some(*p);
        }

        let mut above_now: Vec<&'static str> = Vec::new();
        let mut errors = 0usize;
        let mut skipped = 0usize;
        let mut best_line = String::new();
        let mut best_net = f64::MIN;

        for pair in PAIRS {
            let fmt = |v: Option<f64>, prec: usize| match v {
                Some(x) => format!("{x:.prec$}"),
                None => String::new(),
            };
            let ref_lst_usd = ref_prices.get(pair.llama_key).copied();
            let ref_eth_usd = ref_prices.get("coingecko:ethereum").copied();
            let ref_rate = match (ref_lst_usd, ref_eth_usd) {
                (Some(l), Some(e)) if e > 0.0 => Some(l / e),
                _ => None,
            };

            // ETH 価格が一度も取れていないと $65 サイズが決められない。
            // 0 で埋めず error 行として残す
            let Some(eth_price) = eth_usd else {
                errors += 1;
                let err = format!("no eth price yet; {ref_err}").replace(',', ";");
                let _ = writeln!(
                    file,
                    "{ts},{},{},{},,,,,,,,,,,,,,0,,{err}",
                    pair.id, pair.chain, pair.network
                );
                continue;
            };
            let start_weth = TRADE_USD / eth_price;

            // 買い quote -> 売り戻し quote（出口込み）。429 対策:
            // 間隔延長＋429直後バックオフ＋ペア別サーキットブレーカー
            let (mut lst_amount, mut gas_buy, mut back_weth, mut gas_sell) =
                (None, None, None, None);
            let mut quote_err = String::new();
            let circuit = circuits.entry(pair.id).or_default();
            if circuit.should_skip(round) {
                // 意図的停止。APIエラーと区別できるよう skipped と明記する
                // （summary.py は error 列が skipped: で始まる行を別計数する）
                quote_err = format!(
                    "skipped: paraswap circuit open (429 x{trip_429}; probe at round {})",
                    circuit.skip_until_round
                );
            } else {
                tokio::time::sleep(Duration::from_millis(
                    quote_interval_ms + pending_backoff_ms,
                ))
                .await;
                pending_backoff_ms = 0;
                let buy = fetch_quote(&client, pair.network, pair.weth, pair.lst, start_weth).await;
                match buy {
                    Ok(b) => {
                        lst_amount = Some(b.dest_amount);
                        gas_buy = Some(b.gas_usd);
                        tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
                        match fetch_quote(&client, pair.network, pair.lst, pair.weth, b.dest_amount)
                            .await
                        {
                            Ok(s) => {
                                back_weth = Some(s.dest_amount);
                                gas_sell = Some(s.gas_usd);
                            }
                            Err(e) => quote_err = format!("sell quote: {e}"),
                        }
                    }
                    Err(e) => quote_err = format!("buy quote: {e}"),
                }
                // 買い・売りどちらで出てもペア単位で429を数える
                let hit_429 = is_http_429(&quote_err);
                circuit.record(round, hit_429, trip_429, cooldown_rounds);
                if hit_429 {
                    pending_backoff_ms = backoff_429_ms;
                }
            }

            let implied = lst_amount.map(|l| implied_rate_eth(start_weth, l));
            let raw_spread = match (ref_rate, implied) {
                (Some(r), Some(i)) => Some(raw_spread_pct(r, i)),
                _ => None,
            };
            let entry_net = match (lst_amount, ref_rate, gas_buy) {
                (Some(l), Some(r), Some(g)) => Some(entry_net_pct(start_weth, l, r, g)),
                _ => None,
            };
            let net_discount = match (back_weth, gas_buy, gas_sell) {
                (Some(back), Some(gb), Some(gs)) => {
                    Some(net_discount_pct(start_weth, back, gb, gs))
                }
                _ => None,
            };
            let gas_total = match (gas_buy, gas_sell) {
                (Some(a), Some(b)) => Some(a + b),
                _ => gas_buy,
            };

            let qualified = net_discount.map(|n| n >= threshold).unwrap_or(false);
            if qualified {
                above_now.push(pair.id);
            }
            // 持続分（このラウンド時点で連続何分か）。区間開始ラウンドは 0
            let sustained_min = if qualified {
                let since = *above_since.entry(pair.id).or_insert(ts);
                Some((ts.saturating_sub(since)) as f64 / 60.0)
            } else {
                None
            };
            if let Some(n) = net_discount {
                if n > best_net {
                    best_net = n;
                    best_line =
                        format!("top {} net {:+.3}% raw {}", pair.id, n, fmt(raw_spread, 3));
                }
            }
            // skipped 行は error 列の先頭に skipped: を置く（summary.py の
            // 別計数条件）。参照取得失敗が重なっても先頭は変えない
            let err = if quote_err.starts_with("skipped:") {
                [quote_err.as_str(), ref_err.as_str()]
            } else {
                [ref_err.as_str(), quote_err.as_str()]
            }
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
            .replace(',', ";");
            if err.starts_with("skipped:") {
                skipped += 1;
            } else if !err.is_empty() {
                errors += 1;
            }
            let _ = writeln!(
                file,
                "{ts},{},{},{},{},{},{},{:.8},{},{},{},{},{},{},{},{},{},{},{},{}",
                pair.id,
                pair.chain,
                pair.network,
                fmt(ref_eth_usd, 2),
                fmt(ref_lst_usd, 2),
                fmt(ref_rate, 6),
                start_weth,
                fmt(lst_amount, 8),
                fmt(implied, 6),
                fmt(raw_spread, 4),
                fmt(entry_net, 4),
                fmt(back_weth, 8),
                fmt(gas_buy, 4),
                fmt(gas_sell, 4),
                fmt(gas_total, 4),
                fmt(net_discount, 4),
                if qualified { 1 } else { 0 },
                fmt(sustained_min, 1),
                err
            );
        }

        // 持続追跡の更新（閾値割れ・エラーで区間が切れたペアを除去）
        above_since.retain(|k, _| above_now.contains(k));
        let sustained: Vec<String> = above_since
            .iter()
            .filter(|(_, &since)| episode_sustained(Some(since), ts))
            .map(|(k, since)| format!("{k}({}分)", (ts - since) / 60))
            .collect();
        println!(
            "[{round}/{rounds}] ts={ts} 閾値超え{}件 30分持続{:?} errors={errors} skipped={skipped} | {}",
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
    fn raw_spread_and_entry_net() {
        // 参照レート 1.10 ETH、買い実効 1.089 ETH（1%割安）-> raw +1.0%
        assert!((raw_spread_pct(1.10, 1.089) - 1.0).abs() < 1e-9);
        // 割高なら負
        assert!(raw_spread_pct(1.10, 1.111) < 0.0);
        // 開始 0.041542 WETH で 0.038149 LST、参照 1.10、ガス $0.02
        // 参照評価 0.041964 ETH -> +1.016% - ガス0.031% = 約 +0.985%
        let e = entry_net_pct(0.041542, 0.038149, 1.10, 0.02);
        assert!((e - 0.985).abs() < 0.01, "entry={e}");
    }

    #[test]
    fn net_discount_is_exit_included() {
        // 2026-12-19 VM 実測 eth-weeth: 開始0.041542 -> 戻り0.041539、ガス計$0.0402
        let n = net_discount_pct(0.041542, 0.041539, 0.0201, 0.0201);
        assert!((n - (-0.0691)).abs() < 0.001, "net={n}");
        // 入口が割安でも売り戻しで消えれば net は負（exp-009 の構造）
        assert!(net_discount_pct(0.041542, 0.041400, 0.01, 0.01) < 0.0);
        // 戻りが開始を上回りガスを引いても +0.40% 超なら合格帯
        assert!(net_discount_pct(0.041542, 0.041750, 0.01, 0.01) >= DEFAULT_THRESHOLD_PCT);
    }

    #[test]
    fn qualified_episode_needs_30min_span() {
        // 区間開始ラウンド・持続不足はエピソード未成立
        assert!(!episode_sustained(None, 10_000));
        assert!(!episode_sustained(Some(10_000), 10_000));
        assert!(!episode_sustained(Some(10_000), 10_000 + 1799));
        // 30分ちょうどで成立（300秒間隔なら7ラウンド目）
        assert!(episode_sustained(Some(10_000), 10_000 + 1800));
    }

    #[test]
    fn parse_paraswap_sample() {
        // 2026-12-19 VM 実測 arb-rseth 買い quote の抜粋
        let body: Value = serde_json::json!({
            "priceRoute": {
                "destAmount": "38901755751637107",
                "gasCostUSD": "0.0068"
            }
        });
        let q = parse_paraswap(&body).unwrap();
        assert!((q.dest_amount - 0.038901755751637107).abs() < 1e-15);
        assert!((q.gas_usd - 0.0068).abs() < 1e-12);
        // エラー応答は error 文字列を返す（429 等は get_json 側で即記録）
        let err: Value = serde_json::json!({"error": "Rate limit reached"});
        assert_eq!(parse_paraswap(&err).err().unwrap(), "Rate limit reached");
    }

    #[test]
    fn parse_llama_sample() {
        // 2026-12-19 VM 実測 DefiLlama coins の抜粋
        let body: Value = serde_json::json!({
            "coins": {
                "coingecko:ethereum": {"price": 1564.7, "symbol": "ETH"},
                "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee":
                    {"price": 1735.4082892124557, "symbol": "weETH", "decimals": 18}
            }
        });
        let prices = parse_llama_prices(&body);
        assert_eq!(prices["coingecko:ethereum"], 1564.7);
        let rate = prices["ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee"] / 1564.7;
        assert!((rate - 1.1091).abs() < 0.001, "rate={rate}");
    }

    #[test]
    fn paraswap_circuit_trips_and_probes() {
        let mut c = RouteCircuit::default();
        // 連続2回までは停止しない
        c.record(1, true, 3, 6);
        c.record(2, true, 3, 6);
        assert!(!c.should_skip(3));
        // 3回目で停止し、round 9 未満はスキップ、9 でプローブ
        c.record(3, true, 3, 6);
        assert!(c.should_skip(4));
        assert!(c.should_skip(8));
        assert!(!c.should_skip(9));
        // プローブで再び429なら即再停止
        c.record(9, true, 3, 6);
        assert!(c.should_skip(10));
        assert!(!c.should_skip(15));
        // プローブ成功で通常復帰し、連続カウントもリセット
        c.record(15, false, 3, 6);
        assert!(!c.should_skip(16));
        c.record(16, true, 3, 6);
        assert!(!c.should_skip(17));
    }

    #[test]
    fn paraswap_circuit_ignores_non_429() {
        let mut c = RouteCircuit::default();
        c.record(1, true, 3, 6);
        c.record(2, true, 3, 6);
        // 429 以外（成功・他エラー）で連続カウントが切れる
        c.record(3, false, 3, 6);
        c.record(4, true, 3, 6);
        c.record(5, true, 3, 6);
        assert!(!c.should_skip(6));
        assert!(is_http_429("buy quote: http 429 Too Many Requests"));
        assert!(is_http_429("sell quote: http 429 Too Many Requests"));
        assert!(!is_http_429("http 403 Forbidden"));
        // skipped 行は summary.py が別計数できる形（先頭が skipped:）
        let skipped_err = "skipped: paraswap circuit open (429 x3; probe at round 9)";
        assert!(skipped_err.starts_with("skipped:"));
    }

    #[test]
    fn csv_header_has_mandatory_columns() {
        // panel 改善（2026-12-19）: raw_spread 併記義務。error 列で失敗を可視化
        assert_eq!(CSV_HEADER.split(',').count(), 20);
        for col in [
            "raw_spread_pct",
            "net_discount_pct",
            "gas_usd",
            "qualified",
            "error",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
    }
}
