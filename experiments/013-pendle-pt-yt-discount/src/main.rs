// 実験013: Pendle PT/YT 満期ディスカウント監視（型② インセンティブ/ポイント乖離）
// panel 2026-12-19 新ネタ exp-013。Pendle の PT（元本トークン、満期に会計資産
// 1枚へ償還）は満期まで割引価格で取引され、割引率 = implied APY。YT（利回り
// トークン）価格は概ね 会計資産価格 - PT価格（パリティ）で決まる。
// 仮説: ポイント期待の剥落・満期接近・流動性偏りで implied APY が跳ね、
// PT の実行quoteが参照価格より割安になる局面がある。誰が損をするか:
// 満期を待てず今すぐ現金化したい PT 保有者。なぜ割引が残るか: 満期拘束、
// 原資産（ポイント系ステーブル）の depeg リスク、薄いマーケット。
//
// 測り方（exp-011 と同じ「出口込み」方式。教訓 2026-12-16 / exp-009）:
//   $65 USDC -> Pendle convert API（enableAggregator=true）で PT 買い quote
//            -> 受け取った PT を即座に逆 convert で USDC へ売り戻し quote
//   net_pct（判定用） = (売り戻しUSDC / 65 - 1) * 100 - ガス2tx%
//   raw_spread_pct（併記義務、2026-12-19 panel 改善）
//            = (参照PT価格 - 買いquote実効価格) / 参照PT価格 * 100
//              参照PT価格は Pendle markets API の pt.price.usd（market_ref）
//   pt_discount_pct = markets API の ptDiscount * 100（満期償還比の割引。
//              平常時でも正になる「普通の割引」であって、利益ではない）
//   source_type（2026-12-19 panel 改善）: 判定値 net の出所は aggregator_best
//              （convert + 外部アグリゲータ経由）。raw の出所は market_ref。
//              aggregator_best のみの候補は「仮昇格（要再測）」扱い（DESIGN）。
// ガス: convert 応答の gasUsed（推計）× チェーン gasPrice（公開RPC
// eth_gasPrice）× ETH価格（DefiLlama）で USD 換算する。取れなければ
// net は空欄にして error 列に残す（0 で埋めない。net_gross は残す）。
// Pendle 手数料 fee.usd は出力額に既に反映されている前提で二重控除しない
// （列には記録する）。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。receiver は
// ダミーアドレス（quote 生成のみで送信しない）。
// 使い方: cargo run --release（ROUNDS / INTERVAL_SEC は環境変数で変更可。
//         既定 4032回 × 300秒 = 14日分。動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PENDLE_BASE: &str = "https://api-v2.pendle.finance/core";
const LLAMA_COINS: &str = "https://coins.llama.fi/prices/current";
const RECEIVER: &str = "0x000000000000000000000000000000000000dEaD"; // quote用ダミー
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DEFAULT_THRESHOLD_PCT: f64 = 0.45; // 合格の形: 出口込み net +0.45%以上
const SUSTAIN_SEC: u64 = 1800; // 合格の形: 30分持続
const QUOTE_INTERVAL_MS: u64 = 1500; // 429 対策（exp-010/011 の教訓）

const CSV_HEADER: &str = "timestamp,target,chain,network,expiry,days_to_expiry,\
source_type,raw_source_type,ref_pt_usd,pt_discount_pct,implied_apy_pct,\
underlying_apy_pct,liquidity_usd,start_usdc,pt_amount,implied_pt_price_usd,\
raw_spread_pct,back_usdc,net_gross_pct,fee_buy_usd,fee_sell_usd,gas_used_buy,\
gas_used_sell,gas_price_gwei,eth_usd,gas_usd,net_pct,qualified,sustained_min,\
agg_type_buy,agg_type_sell,error";

struct Target {
    id: &'static str,
    chain: &'static str,
    network: u64,
    usdc: &'static str, // 6桁
    pt: &'static str,   // 18桁（markets API で確認、DESIGN 参照）
    expiry: &'static str,
    expiry_unix: u64,
    rpc: &'static str, // eth_gasPrice 用公開RPC（鍵なし）
}

// 対象9マーケット（2026-12-19 Pendle markets API で isActive・流動性・満期を
// 確認し、convert quote 実測で選定。詳細は DESIGN.md）
// - Ethereum 4件: 流動性上位のステーブル系 PT。満期 19〜152日
// - Arbitrum 2件: active は4件のみで、流動性のある2件
// - Base 3件: USDC 経路で convert できたのは USDe 系 PT のみ
//   （reUSD / sUSD.infra / USD.infra は "This token cannot be swapped" で除外。
//    同一原資産・満期違い3件で割引の期間構造を見る）
const TARGETS: &[Target] = &[
    Target {
        id: "eth-PT-siUSD-7JAN2027",
        chain: "ethereum",
        network: 1,
        usdc: "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
        pt: "0x76543ac61ba84c6feeee76c6a918127bf0ca5fd1",
        expiry: "2027-01-07",
        expiry_unix: 1_799_280_000,
        rpc: "https://cloudflare-eth.com",
    },
    Target {
        id: "eth-PT-reUSD-20MAY2027",
        chain: "ethereum",
        network: 1,
        usdc: "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
        pt: "0x5fa2b8e778eefc416811cd13322fac6eb36f29e0",
        expiry: "2027-05-20",
        expiry_unix: 1_810_771_200,
        rpc: "https://cloudflare-eth.com",
    },
    Target {
        id: "eth-PT-sUSDE-25FEB2027",
        chain: "ethereum",
        network: 1,
        usdc: "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
        pt: "0x425c0ba61271e6b7a538a4c34a77ed825a81017c",
        expiry: "2027-02-25",
        expiry_unix: 1_803_513_600,
        rpc: "https://cloudflare-eth.com",
    },
    Target {
        id: "eth-PT-strUSD-25FEB2027",
        chain: "ethereum",
        network: 1,
        usdc: "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
        pt: "0xe987aa6f6e5444cdaa126f987b08f4de47594112",
        expiry: "2027-02-25",
        expiry_unix: 1_803_513_600,
        rpc: "https://cloudflare-eth.com",
    },
    Target {
        id: "arb-PT-sUSDai-25FEB2027",
        chain: "arbitrum",
        network: 42161,
        usdc: "0xaf88d065e77c8cc2239327c5edb3a432268e5831",
        pt: "0xe9d07c2a3588b9a25edd55664be44ecfe5f92fce",
        expiry: "2027-02-25",
        expiry_unix: 1_803_513_600,
        rpc: "https://arb1.arbitrum.io/rpc",
    },
    Target {
        id: "arb-PT-USDai-25FEB2027",
        chain: "arbitrum",
        network: 42161,
        usdc: "0xaf88d065e77c8cc2239327c5edb3a432268e5831",
        pt: "0xfaf260b16d3fa1609c74799089ad3cedfcd703fc",
        expiry: "2027-02-25",
        expiry_unix: 1_803_513_600,
        rpc: "https://arb1.arbitrum.io/rpc",
    },
    Target {
        id: "base-PT-USDe-28FEB2027",
        chain: "base",
        network: 8453,
        usdc: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
        pt: "0x065a77445757d6c1baa5441952cb5517a0e20cd7",
        expiry: "2027-02-28",
        expiry_unix: 1_803_772_800,
        rpc: "https://mainnet.base.org",
    },
    Target {
        id: "base-PT-USDe-31MAY2027",
        chain: "base",
        network: 8453,
        usdc: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
        pt: "0x8fd93a272dba4511d5c3a56de9d439f4851ae48e",
        expiry: "2027-05-31",
        expiry_unix: 1_811_721_600,
        rpc: "https://mainnet.base.org",
    },
    Target {
        id: "base-PT-USDe-31AUG2027",
        chain: "base",
        network: 8453,
        usdc: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
        pt: "0xbe454e51c5ab4af33e966448bb7c14fe2187a8c5",
        expiry: "2027-08-31",
        expiry_unix: 1_819_670_400,
        rpc: "https://mainnet.base.org",
    },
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

/// 買い quote の PT 実効価格（USD/枚）
fn implied_pt_price_usd(start_usdc: f64, pt_amount: f64) -> f64 {
    start_usdc / pt_amount
}

/// raw_spread: 参照PT価格比で買いが何%割安か（正 = 割安）
fn raw_spread_pct(ref_pt_usd: f64, implied_pt_price_usd: f64) -> f64 {
    (ref_pt_usd - implied_pt_price_usd) / ref_pt_usd * 100.0
}

/// ガス USD: gasUsed 合計 × gasPrice(wei) × ETH価格
fn gas_usd(gas_used_total: f64, gas_price_wei: f64, eth_usd: f64) -> f64 {
    gas_used_total * gas_price_wei / 1e18 * eth_usd
}

/// net: 出口込み net（買って即売り戻し、ガス2tx控除後）。判定はこれ。
/// Pendle 手数料は出力額に反映済み前提で控除しない（DESIGN 留保）。
fn net_pct(start_usdc: f64, back_usdc: f64, gas_usd_total: f64) -> f64 {
    (back_usdc / start_usdc - 1.0) * 100.0 - gas_usd_total / TRADE_USD * 100.0
}

/// エピソード判定: 閾値超えが SUSTAIN_SEC 以上連続しているか。
/// 集計は行数でなくエピソード数（連続区間 = 1エピソード）。DESIGN.md 参照。
fn episode_sustained(above_since: Option<u64>, ts: u64) -> bool {
    above_since
        .map(|since| ts.saturating_sub(since) >= SUSTAIN_SEC)
        .unwrap_or(false)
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
                let body = resp.text().await.unwrap_or_default();
                let msg = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|v| v["message"].as_str().map(str::to_string))
                    .unwrap_or_default();
                last_err = if msg.is_empty() {
                    format!("http {status}")
                } else {
                    format!("http {status} {msg}")
                };
                if status.as_u16() == 403 || status.as_u16() == 429 {
                    return Err(last_err);
                }
            }
            Err(e) => last_err = format!("request: {}", e.without_url()),
        }
    }
    Err(last_err)
}

#[derive(Clone, Default)]
struct MarketRef {
    pt_price_usd: Option<f64>,
    pt_discount_pct: Option<f64>,
    implied_apy_pct: Option<f64>,
    underlying_apy_pct: Option<f64>,
    liquidity_usd: Option<f64>,
}

/// Pendle markets API 応答から PT アドレス（小文字）-> 参照値を引く。
/// 対象が limit=100 の範囲外に落ちたら参照は欠落する（net 測定は続く）。
fn parse_markets(body: &Value) -> HashMap<String, MarketRef> {
    let mut out = HashMap::new();
    if let Some(results) = body["results"].as_array() {
        for r in results {
            let Some(pt_addr) = r["pt"]["address"].as_str() else {
                continue;
            };
            out.insert(
                pt_addr.to_lowercase(),
                MarketRef {
                    pt_price_usd: parse_f64(&r["pt"]["price"]["usd"]),
                    pt_discount_pct: parse_f64(&r["ptDiscount"]).map(|v| v * 100.0),
                    implied_apy_pct: parse_f64(&r["impliedApy"]).map(|v| v * 100.0),
                    underlying_apy_pct: parse_f64(&r["underlyingApy"]).map(|v| v * 100.0),
                    liquidity_usd: parse_f64(&r["liquidity"]["usd"]),
                },
            );
        }
    }
    out
}

async fn fetch_market_refs(
    client: &reqwest::Client,
    network: u64,
) -> Result<HashMap<String, MarketRef>, String> {
    let base = env_str("PENDLE_BASE_URL", PENDLE_BASE);
    let url = format!("{base}/v1/{network}/markets?limit=100&skip=0");
    let body = get_json(client, &url).await?;
    Ok(parse_markets(&body))
}

struct Quote {
    dest_amount_raw: String, // 次の quote の amountsIn にそのまま渡す
    dest_amount: f64,        // 人間単位（dest_decimals 換算後）
    fee_usd: Option<f64>,
    gas_used: Option<f64>,
    agg_type: String,
}

fn parse_convert(body: &Value, dest_decimals: u32) -> Result<Quote, String> {
    let route = &body["routes"][0];
    let out = &route["outputs"][0];
    let amount_raw = out["amount"]
        .as_str()
        .ok_or_else(|| {
            body["message"]
                .as_str()
                .unwrap_or("outputs amount missing")
                .to_string()
        })?
        .to_string();
    let amount: f64 = amount_raw
        .parse()
        .map_err(|_| "outputs amount parse".to_string())?;
    Ok(Quote {
        dest_amount: amount / 10f64.powi(dest_decimals as i32),
        dest_amount_raw: amount_raw,
        fee_usd: parse_f64(&route["data"]["fee"]["usd"]),
        gas_used: parse_f64(&route["data"]["gasUsed"]),
        agg_type: route["data"]["aggregatorType"]
            .as_str()
            .unwrap_or("")
            .to_string(),
    })
}

/// Pendle convert quote（enableAggregator=true）。amount_raw は最小単位の文字列。
async fn fetch_convert(
    client: &reqwest::Client,
    network: u64,
    token_in: &str,
    amount_raw: &str,
    token_out: &str,
    dest_decimals: u32,
) -> Result<Quote, String> {
    let base = env_str("PENDLE_BASE_URL", PENDLE_BASE);
    let url = format!(
        "{base}/v2/sdk/{network}/convert?receiver={RECEIVER}&slippage=0.01\
         &enableAggregator=true&tokensIn={token_in}&amountsIn={amount_raw}\
         &tokensOut={token_out}&additionalData=impliedApy,effectiveApy"
    );
    let body = get_json(client, &url).await?;
    parse_convert(&body, dest_decimals)
}

/// 公開RPC eth_gasPrice（wei）。403/429 は即エラー、他は最大3回。
async fn fetch_gas_price_wei(client: &reqwest::Client, rpc: &str) -> Result<f64, String> {
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
        }
        let resp = client
            .post(rpc)
            .header("Content-Type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"eth_gasPrice","params":[]}"#)
            .send()
            .await;
        match resp {
            Ok(r) if r.status().is_success() => {
                let text = r.text().await.map_err(|e| format!("body: {e}"))?;
                let body: Value = serde_json::from_str(&text).map_err(|e| format!("json: {e}"))?;
                let hex = body["result"]
                    .as_str()
                    .ok_or_else(|| "gasPrice result missing".to_string())?;
                let wei = u128::from_str_radix(hex.trim_start_matches("0x"), 16)
                    .map_err(|_| "gasPrice hex parse".to_string())?;
                return Ok(wei as f64);
            }
            Ok(r) => {
                let status = r.status();
                last_err = format!("http {status}");
                if status.as_u16() == 403 || status.as_u16() == 429 {
                    return Err(last_err);
                }
            }
            Err(e) => last_err = format!("request: {}", e.without_url()),
        }
    }
    Err(last_err)
}

async fn fetch_eth_usd(client: &reqwest::Client) -> Result<f64, String> {
    let url = format!(
        "{}/coingecko:ethereum",
        env_str("LLAMA_BASE_URL", LLAMA_COINS)
    );
    let body = get_json(client, &url).await?;
    parse_f64(&body["coins"]["coingecko:ethereum"]["price"])
        .ok_or_else(|| "eth price missing".to_string())
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 4032); // 14日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!("exp-013 pendle-pt-yt-discount: rounds={rounds} interval={interval_sec}s threshold={threshold}% trade=${TRADE_USD} -> {path}");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("pendle-pt-yt-discount/0.1")
        .build()
        .expect("client");

    // 持続時間の追跡: target id -> 閾値超えが続いている開始時刻。
    // エラー行・閾値割れで区間は切れる（保守的に数える。DESIGN.md 参照）
    let mut above_since: HashMap<&'static str, u64> = HashMap::new();

    for round in 1..=rounds {
        let ts = now_unix();

        // 参照値（market_ref）とガス換算材料をラウンド頭に取る。
        // 失敗しても quote 測定は続け、error 列に明記する
        let mut refs: HashMap<String, MarketRef> = HashMap::new();
        let mut ref_errs: Vec<String> = Vec::new();
        let mut networks: Vec<u64> = Vec::new();
        for t in TARGETS {
            if !networks.contains(&t.network) {
                networks.push(t.network);
            }
        }
        for network in &networks {
            match fetch_market_refs(&client, *network).await {
                Ok(m) => refs.extend(m),
                Err(e) => ref_errs.push(format!("markets {network}: {e}")),
            }
        }
        let (eth_usd, eth_err) = match fetch_eth_usd(&client).await {
            Ok(p) => (Some(p), String::new()),
            Err(e) => (None, format!("eth price: {e}")),
        };
        let mut gas_price: HashMap<u64, f64> = HashMap::new();
        let mut gas_errs: Vec<String> = Vec::new();
        for t in TARGETS {
            if gas_price.contains_key(&t.network)
                || gas_errs
                    .iter()
                    .any(|e| e.starts_with(&t.network.to_string()))
            {
                continue;
            }
            match fetch_gas_price_wei(&client, t.rpc).await {
                Ok(w) => {
                    gas_price.insert(t.network, w);
                }
                Err(e) => gas_errs.push(format!("{} gasPrice: {e}", t.network)),
            }
        }

        let mut above_now: Vec<&'static str> = Vec::new();
        let mut errors = 0usize;
        let mut best_line = String::new();
        let mut best_net = f64::MIN;

        for target in TARGETS {
            let fmt = |v: Option<f64>, prec: usize| match v {
                Some(x) => format!("{x:.prec$}"),
                None => String::new(),
            };
            let mref = refs
                .get(&target.pt.to_lowercase())
                .cloned()
                .unwrap_or_default();
            let days_to_expiry = (target.expiry_unix as f64 - ts as f64) / 86_400.0;

            // 買い quote（USDC 6桁 -> PT 18桁）-> 売り戻し quote（PT -> USDC）。
            // 429 対策に間隔を空ける
            tokio::time::sleep(Duration::from_millis(QUOTE_INTERVAL_MS)).await;
            let start_raw = format!("{}", (TRADE_USD * 1e6) as u64);
            let buy = fetch_convert(
                &client,
                target.network,
                target.usdc,
                &start_raw,
                target.pt,
                18,
            )
            .await;
            let (mut pt_amount, mut fee_buy, mut gas_buy, mut agg_buy) =
                (None, None, None, String::new());
            let (mut back_usdc, mut fee_sell, mut gas_sell, mut agg_sell) =
                (None, None, None, String::new());
            let mut quote_err = String::new();
            match buy {
                Ok(b) => {
                    pt_amount = Some(b.dest_amount);
                    fee_buy = b.fee_usd;
                    gas_buy = b.gas_used;
                    agg_buy = b.agg_type.clone();
                    tokio::time::sleep(Duration::from_millis(QUOTE_INTERVAL_MS)).await;
                    match fetch_convert(
                        &client,
                        target.network,
                        target.pt,
                        &b.dest_amount_raw,
                        target.usdc,
                        6,
                    )
                    .await
                    {
                        Ok(s) => {
                            back_usdc = Some(s.dest_amount);
                            fee_sell = s.fee_usd;
                            gas_sell = s.gas_used;
                            agg_sell = s.agg_type.clone();
                        }
                        Err(e) => quote_err = format!("sell quote: {e}"),
                    }
                }
                Err(e) => quote_err = format!("buy quote: {e}"),
            }

            let implied_price = pt_amount.map(|p| implied_pt_price_usd(TRADE_USD, p));
            let raw_spread = match (mref.pt_price_usd, implied_price) {
                (Some(r), Some(i)) if r > 0.0 => Some(raw_spread_pct(r, i)),
                _ => None,
            };
            let net_gross = back_usdc.map(|b| (b / TRADE_USD - 1.0) * 100.0);
            let gas_price_wei = gas_price.get(&target.network).copied();
            let gas_total_usd = match (gas_buy, gas_sell, gas_price_wei, eth_usd) {
                (Some(a), Some(b), Some(w), Some(e)) => Some(gas_usd(a + b, w, e)),
                _ => None,
            };
            // ガスが換算できない行は net を空欄にする（推計で埋めない）
            let net = match (back_usdc, gas_total_usd) {
                (Some(back), Some(g)) => Some(net_pct(TRADE_USD, back, g)),
                _ => None,
            };

            let qualified = net.map(|n| n >= threshold).unwrap_or(false);
            if qualified {
                above_now.push(target.id);
            }
            let sustained_min = if qualified {
                let since = *above_since.entry(target.id).or_insert(ts);
                Some((ts.saturating_sub(since)) as f64 / 60.0)
            } else {
                None
            };
            if let Some(n) = net {
                if n > best_net {
                    best_net = n;
                    best_line = format!(
                        "top {} net {:+.3}% raw {}",
                        target.id,
                        n,
                        fmt(raw_spread, 3)
                    );
                }
            }
            let mut err_parts: Vec<String> = Vec::new();
            if mref.pt_price_usd.is_none() {
                err_parts.push("ref missing".into());
            }
            for e in ref_errs.iter().chain(gas_errs.iter()) {
                err_parts.push(e.clone());
            }
            if !eth_err.is_empty() {
                err_parts.push(eth_err.clone());
            }
            if !quote_err.is_empty() {
                err_parts.push(quote_err);
            }
            let err = err_parts.join(" ").replace(',', ";");
            if !err.is_empty() {
                errors += 1;
            }
            let _ = writeln!(
                file,
                "{ts},{},{},{},{},{:.2},aggregator_best,market_ref,{},{},{},{},{},{:.2},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                target.id,
                target.chain,
                target.network,
                target.expiry,
                days_to_expiry,
                fmt(mref.pt_price_usd, 6),
                fmt(mref.pt_discount_pct, 4),
                fmt(mref.implied_apy_pct, 4),
                fmt(mref.underlying_apy_pct, 4),
                fmt(mref.liquidity_usd, 0),
                TRADE_USD,
                fmt(pt_amount, 8),
                fmt(implied_price, 6),
                fmt(raw_spread, 4),
                fmt(back_usdc, 6),
                fmt(net_gross, 4),
                fmt(fee_buy, 4),
                fmt(fee_sell, 4),
                fmt(gas_buy, 0),
                fmt(gas_sell, 0),
                fmt(gas_price_wei.map(|w| w / 1e9), 6),
                fmt(eth_usd, 2),
                fmt(gas_total_usd, 4),
                fmt(net, 4),
                if qualified { 1 } else { 0 },
                fmt(sustained_min, 1),
                agg_buy,
                agg_sell,
                err
            );
        }

        // 持続追跡の更新（閾値割れ・エラーで区間が切れた対象を除去）
        above_since.retain(|k, _| above_now.contains(k));
        let sustained: Vec<String> = above_since
            .iter()
            .filter(|(_, &since)| episode_sustained(Some(since), ts))
            .map(|(k, since)| format!("{k}({}分)", (ts - since) / 60))
            .collect();
        println!(
            "[{round}/{rounds}] ts={ts} 閾値超え{}件 30分持続{:?} errors={errors} | {}",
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
    fn raw_spread_and_implied_price() {
        // 2026-12-19 VM 実測 arb-PT-sUSDai: $65 -> 66.3625 PT、参照 $0.9795
        let price = implied_pt_price_usd(65.0, 66.3625);
        assert!((price - 0.97947).abs() < 0.0001, "price={price}");
        // 実効価格が参照より安ければ raw は正
        assert!(raw_spread_pct(0.9795, price) > 0.0);
        assert!((raw_spread_pct(1.0, 0.99) - 1.0).abs() < 1e-9);
        assert!(raw_spread_pct(1.0, 1.01) < 0.0);
    }

    #[test]
    fn net_is_exit_included_and_gas_deducted() {
        // 2026-12-19 VM 実測 arb-PT-sUSDai: 戻り $64.9063、gasUsed 計 1,578,738、
        // gasPrice 0.02 gwei、ETH $1563.83 -> ガス約 $0.0494
        let g = gas_usd(1_578_738.0, 20_000_000.0, 1563.83);
        assert!((g - 0.0494).abs() < 0.001, "gas={g}");
        let n = net_pct(65.0, 64.9063, g);
        assert!((n - (-0.2201)).abs() < 0.001, "net={n}");
        // gross が正でもガスで消えれば net は負（mainnet の構造）
        assert!(net_pct(65.0, 65.0030, 0.20) < 0.0);
        // 戻りが十分大きくガスを引いても +0.45% 超なら合格帯
        assert!(net_pct(65.0, 65.40, 0.05) >= DEFAULT_THRESHOLD_PCT);
    }

    #[test]
    fn qualified_episode_needs_30min_span() {
        assert!(!episode_sustained(None, 10_000));
        assert!(!episode_sustained(Some(10_000), 10_000));
        assert!(!episode_sustained(Some(10_000), 10_000 + 1799));
        // 30分ちょうどで成立（300秒間隔なら7ラウンド目）
        assert!(episode_sustained(Some(10_000), 10_000 + 1800));
    }

    #[test]
    fn parse_convert_sample() {
        // 2026-12-19 VM 実測 arb USDC -> PT-sUSDai convert 応答の抜粋
        let body: Value = serde_json::json!({
            "action": "swap",
            "routes": [{
                "outputs": [{"token": "0xe9d07c2a3588b9a25edd55664be44ecfe5f92fce",
                             "amount": "66362508152293097377"}],
                "data": {"aggregatorType": "KYBERSWAP",
                         "fee": {"usd": 0.0409}, "gasUsed": "865800"}
            }]
        });
        let q = parse_convert(&body, 18).unwrap();
        assert!((q.dest_amount - 66.3625081522931).abs() < 1e-9);
        assert_eq!(q.dest_amount_raw, "66362508152293097377");
        assert_eq!(q.agg_type, "KYBERSWAP");
        assert!((q.gas_used.unwrap() - 865800.0).abs() < 1e-9);
        // エラー応答は message を返す（400 は get_json 側で記録）
        let err: Value = serde_json::json!({"message": "This token cannot be swapped. Please select a different token."});
        assert!(parse_convert(&err, 18)
            .err()
            .unwrap()
            .contains("cannot be swapped"));
    }

    #[test]
    fn parse_markets_sample() {
        // 2026-12-19 VM 実測 Pendle markets API（Arbitrum）の抜粋
        let body: Value = serde_json::json!({
            "total": 94,
            "results": [{
                "expiry": "2027-02-25T00:00:00.000Z",
                "pt": {"address": "0xe9d07c2a3588b9a25edd55664be44ecfe5f92fce",
                       "symbol": "PT-sUSDai-25FEB2027", "decimals": 18,
                       "price": {"usd": 0.9795217755131604}},
                "ptDiscount": 0.020042697667777776,
                "impliedApy": 0.11561353996402635,
                "underlyingApy": 0.07192807111366095,
                "liquidity": {"usd": 2753975.387953788}
            }]
        });
        let refs = parse_markets(&body);
        let r = &refs["0xe9d07c2a3588b9a25edd55664be44ecfe5f92fce"];
        assert!((r.pt_price_usd.unwrap() - 0.97952).abs() < 0.0001);
        assert!((r.pt_discount_pct.unwrap() - 2.0043).abs() < 0.001);
        assert!((r.implied_apy_pct.unwrap() - 11.5614).abs() < 0.001);
        assert!((r.liquidity_usd.unwrap() - 2_753_975.0).abs() < 1.0);
    }

    #[test]
    fn csv_header_has_mandatory_columns() {
        // panel 改善（2026-12-19）: raw_spread 併記 + source_type タグ必須。
        // error 列で取得失敗を「候補0件」と区別する
        assert_eq!(CSV_HEADER.split(',').count(), 32);
        for col in [
            "raw_spread_pct",
            "source_type",
            "raw_source_type",
            "pt_discount_pct",
            "net_pct",
            "gas_usd",
            "qualified",
            "error",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
        // 対象は9件、満期は全て観測開始（2026-12-19）から14日以上先
        assert_eq!(TARGETS.len(), 9);
        assert!(TARGETS
            .iter()
            .all(|t| t.expiry_unix > 1_797_000_000 + 14 * 86_400));
    }
}
