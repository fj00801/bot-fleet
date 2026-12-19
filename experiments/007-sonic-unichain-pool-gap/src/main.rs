// 実験007: Unichain プール歪み 精査フェーズ（weak-evm-scanner 候補の往復 net 測定）
// panel 判定（2026-12-16）で Sonic / Unichain 6プール測定を開始し、夜間集計
// （persist込み合格13回、Unichain 9回 / Sonic 4回）を受けて panel 判定
// （2026-12-18）で「条件付き昇格（精査フェーズ移行）、Unichain のみ」となった。
// Sonic は実行 quote が取れないため切り離し、対象は Unichain 3プールのみ。
// 価格が基準価格（DefiLlama coins）からどれだけ歪み、¥10,000（約$65）相当の
// entry（対象プール）+ exit（基準市場/同チェーン最安ルート想定）の往復 net が
// 手数料・ガス・スリッページ控除後で +0.30% 以上になる機会がどれだけあるか測る。
// Elysium は崩壊挙動として対象外（panel 判定）。
//
// 取得層（2026-12-16 curl 実測）:
// - GeckoTerminal 無料API（鍵なし）: /networks/{sonic,unichain}/pools/{address}
//   pool_fee_percentage / reserve_in_usd / 価格比が取れる。UA 明示＋再試行あり
//   （weak-evm-scanner で間欠失敗が「0件」に見えた教訓）。
// - DefiLlama coins（鍵なし）: ETH / S / HYPE / BTC / USDC の基準価格を1回で取得。
// - Paraswap quote は Unichain (130) で使える（2026-12-18 curl 実測: 3プールとも
//   対象プール経由のルートが返る）。Sonic (146) は "Invalid network" のため対象外。
//   精査フェーズでは候補検知時に入口レグの実行 quote を取得し、spot+手数料+
//   impact 近似ではなく実際に受け取れる数量を基準価格で評価した exec_net_pct を
//   記録する。exit 側は従来どおり想定手数料（定数）で計算する。
//   net の内訳（gross / fee / impact / exit / gas）を全て記録するので、
//   想定を変えて再計算できる。impact なし版 net_no_impact_pct も併記する。
//
// 合格の形（精査フェーズ、panel 2026-12-18）: 実行 quote net（exec_net_pct）
// +0.30% 以上 かつ persist_60s net +0.30% 以上（初回 net と完全一致しない
// もの。stale quote の疑いを除く）が1日3回以上。
// 候補は検知後30秒・60秒の2段階で再測する（persist_30s / persist_60s）。
// 修正後48時間で合格0回なら Fail Fast（即終了）。
// quote/spot 価格のみ・読み取り専用・dry-run。発注コードなし。
// 使い方: cargo run（既定 1440回 × 60秒 ≒ 24時間。Ctrl+C で止めても CSV は残る）
//         動作確認: ROUNDS=2 INTERVAL_SEC=5 cargo run
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GT_BASE: &str = "https://api.geckoterminal.com/api/v2";
const LLAMA_COINS: &str = "https://coins.llama.fi/prices/current/coingecko:ethereum,\
coingecko:hyperliquid,coingecko:bitcoin,coingecko:usd-coin";
const PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const UNICHAIN_NETWORK: u64 = 130;
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const CANDIDATE_NET_PCT: f64 = 0.30; // 合格の形の net ライン

struct Target {
    chain: &'static str,       // sonic / unichain
    name: &'static str,        // CSV 用の短い名前
    pool: &'static str,        // GeckoTerminal の pool address（v4 は pool id）
    asset: &'static str,       // 歪みを見る資産（表示用）
    quote: &'static str,       // 建値通貨（表示用）
    asset_is_base: bool,       // asset が base_token 側か
    asset_ref: &'static str,   // DefiLlama coins の id（coingecko:xxx）
    quote_ref: &'static str,   // 建値側の基準 id
    exit_fee_pct: f64,         // exit 想定手数料%（同チェーン最安ルート想定）
    gas_usd: f64,              // 1 tx あたり gas 想定（USD）
    asset_token: &'static str, // Paraswap 実行 quote 用 asset トークンアドレス
    quote_token: &'static str, // Paraswap 実行 quote 用建値トークンアドレス
    asset_decimals: u32,
    quote_decimals: u32,
}

// 対象プールは weak-evm-scanner ダイジェスト（2026-12-15）と
// 2026-12-16 の GeckoTerminal 実測（流動性・回転率）から選定し、
// panel 2026-12-18 で Unichain 3プールのみに絞った（Sonic 切り離し）。
const TARGETS: [Target; 3] = [
    Target {
        chain: "unichain",
        name: "unichain-hype-usdc-v4",
        pool: "0xc4f393785b36430779a93eedd52dd20857a46142bbe48c88d4c655303a53279c",
        asset: "HYPE",
        quote: "USDC",
        asset_is_base: true,
        asset_ref: "coingecko:hyperliquid",
        quote_ref: "coingecko:usd-coin",
        exit_fee_pct: 0.05,
        gas_usd: 0.001,
        // 2026-12-18 GeckoTerminal 実測（HYPE decimals=18）
        asset_token: "0x15d0e0c55a3e7ee67152ad7e89acf164253ff68d",
        quote_token: "0x078d782b760474a361dda0af3839290b0ef57ad6",
        asset_decimals: 18,
        quote_decimals: 6,
    },
    Target {
        chain: "unichain",
        name: "unichain-usdc-weth-v3",
        pool: "0x8927058918e3cff6f55efe45a58db1be1f069e49",
        asset: "WETH",
        quote: "USDC",
        asset_is_base: false,
        asset_ref: "coingecko:ethereum",
        quote_ref: "coingecko:usd-coin",
        exit_fee_pct: 0.05,
        gas_usd: 0.001, // Paraswap 実測 gasCostUSD 約 $0.0005
        asset_token: "0x4200000000000000000000000000000000000006",
        quote_token: "0x078d782b760474a361dda0af3839290b0ef57ad6",
        asset_decimals: 18,
        quote_decimals: 6,
    },
    Target {
        chain: "unichain",
        name: "unichain-wbtc-eth-v4",
        pool: "0x51f9d63dda41107d6513047f7ed18133346ce4f3f4c4faf899151d8939b3496e",
        asset: "WBTC",
        quote: "ETH",
        asset_is_base: true,
        asset_ref: "coingecko:bitcoin",
        quote_ref: "coingecko:ethereum",
        exit_fee_pct: 0.05,
        gas_usd: 0.001,
        // quote 側プールは native ETH だが実行 quote は WETH で代用する。
        // WBTC decimals=8 は 2026-12-18 Paraswap 実測の受取額と整合。
        asset_token: "0x0555e30da8f98308edb960aa94c0db47230d2b9c",
        quote_token: "0x4200000000000000000000000000000000000006",
        asset_decimals: 8,
        quote_decimals: 18,
    },
];

const CSV_HEADER: &str = "timestamp,chain,target,pool,asset,quote,pool_price,ref_price,\
gross_gap_pct,direction,fee_pct,impact_pct,exit_fee_pct,gas_pct,net_pct,\
net_no_impact_pct,reserve_usd,volume_h24_usd,persist_30s_net_pct,\
persist_60s_net_pct,exec_net_pct,exec_gas_usd,roundtrip_exec_net_pct,exit_gas_usd,qualified,error";

fn env_u64(key: &str, default: u64) -> u64 {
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

fn cell(v: Option<f64>, decimals: usize) -> String {
    match v {
        Some(x) => format!("{:.*}", decimals, x),
        None => String::new(),
    }
}

// JSON の文字列/数値どちらでも f64 にする（GT は価格を文字列で返す）
fn as_f64(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
}

// 取得層: GET して JSON を返す。失敗は最大3回まで再試行（即時→5秒→15秒）。
// エラーは握りつぶさず Err で返し、CSV の error 列に残す。
async fn fetch_json(client: &reqwest::Client, url: &str) -> Result<serde_json::Value, String> {
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(if attempt == 1 { 5 } else { 15 })).await;
        }
        match client.get(url).send().await {
            Ok(resp) => {
                let status = resp.status();
                match resp.text().await {
                    Ok(body) => {
                        if !status.is_success() {
                            let head: String = body
                                .chars()
                                .take(100)
                                .collect::<String>()
                                .replace('\n', " ");
                            last_err = format!("HTTP {}: {}", status.as_u16(), head);
                            continue;
                        }
                        match serde_json::from_str::<serde_json::Value>(&body) {
                            Ok(v) => return Ok(v),
                            Err(e) => last_err = format!("JSON解釈失敗: {}", e),
                        }
                    }
                    Err(e) => last_err = format!("本文取得失敗: {}", e),
                }
            }
            Err(e) => last_err = format!("HTTP取得失敗: {}", e),
        }
    }
    Err(last_err)
}

// 基準価格: DefiLlama coins を1回で取り、id -> USD 価格の対応を返す
async fn fetch_ref_prices(
    client: &reqwest::Client,
) -> Result<std::collections::HashMap<String, f64>, String> {
    let v = fetch_json(client, LLAMA_COINS).await?;
    let coins = v
        .get("coins")
        .and_then(|c| c.as_object())
        .ok_or_else(|| "coins が無い".to_string())?;
    let mut map = std::collections::HashMap::new();
    for (id, entry) in coins {
        if let Some(p) = entry.get("price").and_then(as_f64) {
            map.insert(id.clone(), p);
        }
    }
    if map.is_empty() {
        return Err("基準価格が空".to_string());
    }
    Ok(map)
}

struct PoolData {
    pool_price: f64, // asset 1単位の建値通貨建て価格（プール spot）
    fee_pct: f64,
    reserve_usd: f64,
    volume_h24_usd: Option<f64>,
}

async fn fetch_pool(client: &reqwest::Client, t: &Target) -> Result<PoolData, String> {
    let url = format!("{}/networks/{}/pools/{}", GT_BASE, t.chain, t.pool);
    let v = fetch_json(client, &url).await?;
    let attrs = v
        .pointer("/data/attributes")
        .ok_or_else(|| "data.attributes が無い".to_string())?;
    // asset が base なら base_token_price_quote_token、quote なら逆向きの比
    let price_key = if t.asset_is_base {
        "base_token_price_quote_token"
    } else {
        "quote_token_price_base_token"
    };
    let pool_price = attrs
        .get(price_key)
        .and_then(as_f64)
        .filter(|p| *p > 0.0)
        .ok_or_else(|| format!("{} が無い/0", price_key))?;
    let fee_pct = attrs
        .get("pool_fee_percentage")
        .and_then(as_f64)
        .unwrap_or(0.0);
    let reserve_usd = attrs.get("reserve_in_usd").and_then(as_f64).unwrap_or(0.0);
    let volume_h24_usd = attrs.pointer("/volume_usd/h24").and_then(as_f64);
    Ok(PoolData {
        pool_price,
        fee_pct,
        reserve_usd,
        volume_h24_usd,
    })
}

struct Measurement {
    pool_price: f64,
    ref_price: f64,
    gross_gap_pct: f64, // (ref - pool) / ref * 100。正ならプールが安い
    direction: &'static str,
    fee_pct: f64,
    impact_pct: f64,
    gas_pct: f64,
    net_pct: f64,
    net_no_impact_pct: f64,
    reserve_usd: f64,
    volume_h24_usd: Option<f64>,
    asset_usd: f64, // 基準価格（USD）。実行 quote の数量換算に使う
    quote_usd: f64,
}

// 往復 net の計算。2方向を計算して良い方を採る。
// - buy_pool_sell_ref: プールで安く買い、基準市場で売る
// - sell_pool_buy_ref: プールで高く売り、基準市場で買い戻す
// impact は保守的な近似: trade / reserve（集中流動性では過大評価になりうるため
// impact なし版も併記し、内訳から再計算できるようにする）。
fn compute_net(
    t: &Target,
    pool: &PoolData,
    ref_price: f64,
    asset_usd: f64,
    quote_usd: f64,
) -> Measurement {
    let impact_pct = if pool.reserve_usd > 0.0 {
        100.0 * TRADE_USD / pool.reserve_usd
    } else {
        0.0
    };
    let gas_pct = 100.0 * (t.gas_usd * 2.0) / TRADE_USD; // entry + exit の2 tx
    let entry_cost = (pool.fee_pct + impact_pct) / 100.0;
    let exit_cost = t.exit_fee_pct / 100.0;

    let net_buy = ((ref_price * (1.0 - exit_cost)) / (pool.pool_price * (1.0 + entry_cost)) - 1.0)
        * 100.0
        - gas_pct;
    let net_sell = ((pool.pool_price * (1.0 - entry_cost)) / (ref_price * (1.0 + exit_cost)) - 1.0)
        * 100.0
        - gas_pct;
    let entry_cost_ni = pool.fee_pct / 100.0;
    let net_buy_ni =
        ((ref_price * (1.0 - exit_cost)) / (pool.pool_price * (1.0 + entry_cost_ni)) - 1.0) * 100.0
            - gas_pct;
    let net_sell_ni =
        ((pool.pool_price * (1.0 - entry_cost_ni)) / (ref_price * (1.0 + exit_cost)) - 1.0) * 100.0
            - gas_pct;

    let (direction, net_pct, net_no_impact_pct) = if net_buy >= net_sell {
        ("buy_pool_sell_ref", net_buy, net_buy_ni)
    } else {
        ("sell_pool_buy_ref", net_sell, net_sell_ni)
    };

    Measurement {
        pool_price: pool.pool_price,
        ref_price,
        gross_gap_pct: (ref_price - pool.pool_price) / ref_price * 100.0,
        direction,
        fee_pct: pool.fee_pct,
        impact_pct,
        gas_pct,
        net_pct,
        net_no_impact_pct,
        reserve_usd: pool.reserve_usd,
        volume_h24_usd: pool.volume_h24_usd,
        asset_usd,
        quote_usd,
    }
}

async fn measure(
    client: &reqwest::Client,
    t: &Target,
    refs: &std::collections::HashMap<String, f64>,
) -> Result<Measurement, String> {
    let asset_usd = refs
        .get(t.asset_ref)
        .ok_or_else(|| format!("基準価格 {} が無い", t.asset_ref))?;
    let quote_usd = refs
        .get(t.quote_ref)
        .ok_or_else(|| format!("基準価格 {} が無い", t.quote_ref))?;
    let ref_price = asset_usd / quote_usd;
    let pool = fetch_pool(client, t).await?;
    Ok(compute_net(t, &pool, ref_price, *asset_usd, *quote_usd))
}

// 実行 quote net の計算（純粋関数、テスト対象）。
// received_value_usd: 入口レグで実際に受け取る数量を基準価格で評価した USD 額。
// - buy_pool_sell_ref: $65 で asset を買い、基準市場で exit 手数料を引いて売る
// - sell_pool_buy_ref: $65 相当の asset をプールで売り、基準市場で買い戻す
fn exec_net_pct(
    direction: &str,
    received_value_usd: f64,
    exit_fee_pct: f64,
    gas_total_usd: f64,
) -> f64 {
    let gas_pct = 100.0 * gas_total_usd / TRADE_USD;
    if direction == "buy_pool_sell_ref" {
        (received_value_usd * (1.0 - exit_fee_pct / 100.0) / TRADE_USD - 1.0) * 100.0 - gas_pct
    } else {
        (received_value_usd / (TRADE_USD * (1.0 + exit_fee_pct / 100.0)) - 1.0) * 100.0 - gas_pct
    }
}

// 両レグ実測の往復 net（純粋関数）。final_value_usd は出口 quote で実際に
// 受け取る数量を基準価格で評価した USD 額。想定手数料は使わない。
fn roundtrip_exec_net_pct(final_value_usd: f64, gas_total_usd: f64) -> f64 {
    (final_value_usd / TRADE_USD - 1.0) * 100.0 - 100.0 * gas_total_usd / TRADE_USD
}

// 精査フェーズの合格判定（panel 2026-12-18）。
// exec_net >= +0.30% かつ persist_60s >= +0.30% かつ persist_60s が
// 初回 net と完全一致しない（stale quote 疑いの除外。CSV 記録精度 4桁で比較）。
fn is_qualified(initial_net_pct: f64, persist_60s: Option<f64>, exec_net: Option<f64>) -> bool {
    // 最終精査（panel 2026-12-19）: exec_net は両レグ実測 roundtrip net を渡す
    match (persist_60s, exec_net) {
        (Some(p60), Some(ex)) => {
            ex >= CANDIDATE_NET_PCT
                && p60 >= CANDIDATE_NET_PCT
                && (p60 * 10000.0).round() != (initial_net_pct * 10000.0).round()
        }
        _ => false,
    }
}

// Paraswap quote 1回分。(受取数量 raw, gas USD) を返す。
async fn fetch_paraswap_quote(
    client: &reqwest::Client,
    src: &str,
    dest: &str,
    amount_raw: f64,
    src_dec: u32,
    dest_dec: u32,
    fallback_gas: f64,
) -> Result<(f64, f64), String> {
    let url = format!(
        "{}?srcToken={}&destToken={}&amount={:.0}&srcDecimals={}&destDecimals={}&side=SELL&network={}",
        PARASWAP_BASE, src, dest, amount_raw, src_dec, dest_dec, UNICHAIN_NETWORK
    );
    let v = fetch_json(client, &url).await?;
    let route = v.get("priceRoute").ok_or_else(|| {
        format!(
            "priceRoute が無い: {}",
            v.to_string().chars().take(100).collect::<String>()
        )
    })?;
    let dest_amount = route
        .get("destAmount")
        .and_then(as_f64)
        .ok_or_else(|| "destAmount が無い".to_string())?;
    let gas = route
        .get("gasCostUSD")
        .and_then(as_f64)
        .unwrap_or(fallback_gas);
    Ok((dest_amount, gas))
}

struct ExecResult {
    exec_net_pct: f64, // 入口のみ実測＋exit想定（従来列、比較用）
    entry_gas_usd: f64,
    roundtrip_exec_net_pct: f64, // 両レグ実測（最終精査の判定値）
    exit_gas_usd: f64,
}

// 候補検知時に入口＋出口の両レグ Paraswap quote（Unichain 130）を取得する。
// 入口で受け取る数量そのものを出口 quote の投入量にし、最終受取額を
// 基準価格で評価して往復 net を出す。想定手数料は判定に使わない。
// exec_net>net の乖離原因（基準価格のズレか実在か）は、従来 exec_net_pct と
// roundtrip_exec_net_pct の差として CSV 上で切り分けられる。
async fn fetch_exec_net(
    client: &reqwest::Client,
    t: &Target,
    m: &Measurement,
) -> Result<ExecResult, String> {
    let (src, dest, src_dec, dest_dec, src_usd, dest_usd) = if m.direction == "buy_pool_sell_ref" {
        (
            t.quote_token,
            t.asset_token,
            t.quote_decimals,
            t.asset_decimals,
            m.quote_usd,
            m.asset_usd,
        )
    } else {
        (
            t.asset_token,
            t.quote_token,
            t.asset_decimals,
            t.quote_decimals,
            m.asset_usd,
            m.quote_usd,
        )
    };
    if src_usd <= 0.0 || dest_usd <= 0.0 {
        return Err("基準価格が0以下".to_string());
    }
    let amount_raw = (TRADE_USD / src_usd) * 10f64.powi(src_dec as i32);
    let (received_raw, entry_gas_usd) =
        fetch_paraswap_quote(client, src, dest, amount_raw, src_dec, dest_dec, t.gas_usd).await?;
    let received_value_usd = received_raw / 10f64.powi(dest_dec as i32) * dest_usd;
    let exec_net = exec_net_pct(
        m.direction,
        received_value_usd,
        t.exit_fee_pct,
        entry_gas_usd + t.gas_usd,
    );
    // 出口レグ: 受け取った数量をそのまま逆向きに quote
    let (final_raw, exit_gas_usd) = fetch_paraswap_quote(
        client,
        dest,
        src,
        received_raw,
        dest_dec,
        src_dec,
        t.gas_usd,
    )
    .await?;
    let final_value_usd = final_raw / 10f64.powi(src_dec as i32) * src_usd;
    let roundtrip = roundtrip_exec_net_pct(final_value_usd, entry_gas_usd + exit_gas_usd);
    Ok(ExecResult {
        exec_net_pct: exec_net,
        entry_gas_usd,
        roundtrip_exec_net_pct: roundtrip,
        exit_gas_usd,
    })
}

// エラー行（列数をヘッダーと一致させる）
fn error_row(ts: u64, t: &Target, err: &str) -> String {
    let mut cols: Vec<String> = vec![
        ts.to_string(),
        t.chain.to_string(),
        t.name.to_string(),
        t.pool.to_string(),
        t.asset.to_string(),
        t.quote.to_string(),
    ];
    // pool_price .. qualified の17列は空欄、最後が error
    cols.resize(25, String::new());
    cols.push(err.replace(',', ";"));
    cols.join(",")
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 1440);
    let interval = env_u64("INTERVAL_SEC", 60);

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("unichain-pool-gap/0.2")
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("HTTP クライアントを作れませんでした: {}", e);
            std::process::exit(1);
        }
    };

    if let Err(e) = fs::create_dir_all("data") {
        eprintln!("data/ を作れませんでした: {}", e);
        std::process::exit(1);
    }
    let csv_path = format!("data/run-{}.csv", now_unix());
    let mut file = match OpenOptions::new().create(true).append(true).open(&csv_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{} を開けませんでした: {}", csv_path, e);
            std::process::exit(1);
        }
    };
    if file.metadata().map(|m| m.len() == 0).unwrap_or(false) {
        let _ = writeln!(file, "{}", CSV_HEADER);
    }

    println!(
        "開始: {}回 × {}秒おき / Unichain プール歪み精査 {}対象（${}相当、net +{}% が候補、exec+persist60s で合格判定）",
        rounds,
        interval,
        TARGETS.len(),
        TRADE_USD,
        CANDIDATE_NET_PCT
    );

    let mut candidates = 0u64;
    let mut qualified_count = 0u64;
    for round in 1..=rounds {
        let ts = now_unix();
        let refs = match fetch_ref_prices(&client).await {
            Ok(r) => r,
            Err(e) => {
                // 基準価格が取れない回は全対象をエラー行として残す（空欄で誤魔化さない）
                eprintln!("[{}/{}] 基準価格取得失敗: {}", round, rounds, e);
                for t in &TARGETS {
                    let _ = writeln!(file, "{}", error_row(ts, t, &e));
                }
                let _ = file.flush();
                if round < rounds && interval > 0 {
                    tokio::time::sleep(Duration::from_secs(interval)).await;
                }
                continue;
            }
        };

        for t in &TARGETS {
            match measure(&client, t, &refs).await {
                Ok(m) => {
                    // 候補（net +0.30% 以上）は精査する（panel 2026-12-18）:
                    // 1) 入口レグの実行 quote（Paraswap Unichain 130）で exec_net
                    // 2) 30秒後・60秒後に再測して persist_30s / persist_60s
                    // 失敗は握りつぶさず error 列に残す（空欄＝持続なしと誤読しない）
                    let mut persist_30s = None;
                    let mut persist_60s = None;
                    let mut exec_net = None;
                    let mut exec_gas = None;
                    let mut roundtrip_exec_net = None;
                    let mut exit_gas = None;
                    let mut errs: Vec<String> = Vec::new();
                    if m.net_pct >= CANDIDATE_NET_PCT {
                        candidates += 1;
                        match fetch_exec_net(&client, t, &m).await {
                            Ok(r) => {
                                exec_net = Some(r.exec_net_pct);
                                exec_gas = Some(r.entry_gas_usd);
                                roundtrip_exec_net = Some(r.roundtrip_exec_net_pct);
                                exit_gas = Some(r.exit_gas_usd);
                            }
                            Err(e) => errs.push(format!("exec_quote失敗: {}", e)),
                        }
                        for (wait_sec, label, slot) in [
                            (30u64, "persist_30s", &mut persist_30s),
                            (30u64, "persist_60s", &mut persist_60s),
                        ] {
                            tokio::time::sleep(Duration::from_secs(wait_sec)).await;
                            match fetch_ref_prices(&client).await {
                                Ok(refs2) => match measure(&client, t, &refs2).await {
                                    Ok(m2) => *slot = Some(m2.net_pct),
                                    Err(e) => errs.push(format!("{}失敗: {}", label, e)),
                                },
                                Err(e) => errs.push(format!("{}失敗: {}", label, e)),
                            }
                        }
                    }
                    let qualified = is_qualified(m.net_pct, persist_60s, roundtrip_exec_net);
                    if qualified {
                        qualified_count += 1;
                    }
                    let cols: Vec<String> = vec![
                        ts.to_string(),
                        t.chain.to_string(),
                        t.name.to_string(),
                        t.pool.to_string(),
                        t.asset.to_string(),
                        t.quote.to_string(),
                        cell(Some(m.pool_price), 8),
                        cell(Some(m.ref_price), 8),
                        cell(Some(m.gross_gap_pct), 4),
                        m.direction.to_string(),
                        cell(Some(m.fee_pct), 4),
                        cell(Some(m.impact_pct), 4),
                        cell(Some(t.exit_fee_pct), 4),
                        cell(Some(m.gas_pct), 4),
                        cell(Some(m.net_pct), 4),
                        cell(Some(m.net_no_impact_pct), 4),
                        cell(Some(m.reserve_usd), 2),
                        cell(m.volume_h24_usd, 2),
                        cell(persist_30s, 4),
                        cell(persist_60s, 4),
                        cell(exec_net, 4),
                        cell(exec_gas, 6),
                        cell(roundtrip_exec_net, 4),
                        cell(exit_gas, 6),
                        if qualified {
                            "1".to_string()
                        } else {
                            "0".to_string()
                        },
                        errs.join(" / ").replace(',', ";"),
                    ];
                    let _ = writeln!(file, "{}", cols.join(","));
                    println!(
                        "[{}/{}] {} gross {:+.4}% net {:+.4}% (impactなし {:+.4}%) {}{}",
                        round,
                        rounds,
                        t.name,
                        m.gross_gap_pct,
                        m.net_pct,
                        m.net_no_impact_pct,
                        if m.net_pct >= CANDIDATE_NET_PCT {
                            "★候補"
                        } else {
                            ""
                        },
                        if qualified { " ★合格" } else { "" }
                    );
                }
                Err(e) => {
                    eprintln!("[{}/{}] {} 失敗: {}", round, rounds, t.name, e);
                    let _ = writeln!(file, "{}", error_row(ts, t, &e));
                }
            }
            // GeckoTerminal 無料枠（約30req/分）への配慮
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let _ = file.flush();

        if round < rounds && interval > 0 {
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    }

    println!(
        "完了。候補（net +{}% 以上）は {} 回、合格（exec+persist60s）は {} 回。cat {} で記録を見てみよう。",
        CANDIDATE_NET_PCT, candidates, qualified_count, csv_path
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_net_buy_direction() {
        // $65 で買って基準評価 $65.65（+1%）、exit 0.05%、gas $0.002
        let net = exec_net_pct("buy_pool_sell_ref", 65.65, 0.05, 0.002);
        assert!((net - (1.01 * 0.9995 - 1.0) * 100.0 + 100.0 * 0.002 / 65.0).abs() < 1e-9);
        assert!(net > 0.9 && net < 1.0);
    }

    #[test]
    fn exec_net_sell_direction() {
        // $65 相当を売って $65.65 受取、買い戻し exit 0.05%
        let net = exec_net_pct("sell_pool_buy_ref", 65.65, 0.05, 0.0);
        assert!((net - (65.65 / (65.0 * 1.0005) - 1.0) * 100.0).abs() < 1e-9);
    }

    #[test]
    fn qualified_requires_exec_and_persist60() {
        assert!(is_qualified(0.40, Some(0.35), Some(0.32)));
        // exec がライン未満
        assert!(!is_qualified(0.40, Some(0.35), Some(0.29)));
        // persist_60s がライン未満
        assert!(!is_qualified(0.40, Some(0.29), Some(0.35)));
        // persist_60s が初回と完全一致（stale 疑い）
        assert!(!is_qualified(0.4400, Some(0.4400), Some(0.35)));
        // 欠測は不合格
        assert!(!is_qualified(0.40, None, Some(0.35)));
        assert!(!is_qualified(0.40, Some(0.35), None));
    }

    #[test]
    fn error_row_column_count_matches_header() {
        let header_cols = CSV_HEADER.matches(',').count() + 1;
        let row = error_row(123, &TARGETS[0], "HTTP 429: rate, limit");
        assert_eq!(row.matches(',').count() + 1, header_cols);
        assert!(row.ends_with("HTTP 429: rate; limit"));
    }

    #[test]
    fn roundtrip_exec_net_both_legs() {
        // $65 -> 入口 -> 出口で $65.325（+0.5%）、gas 合計 $0.002
        let net = roundtrip_exec_net_pct(65.325, 0.002);
        assert!((net - (0.5 - 100.0 * 0.002 / 65.0)).abs() < 1e-9);
        // 出口で食われて $64.9 ならマイナス
        assert!(roundtrip_exec_net_pct(64.9, 0.002) < 0.0);
    }

    #[test]
    fn targets_are_unichain_only() {
        assert_eq!(TARGETS.len(), 3);
        assert!(TARGETS.iter().all(|t| t.chain == "unichain"));
    }
}
