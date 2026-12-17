// 実験007: Sonic / Unichain プール歪み（weak-evm-scanner 候補の往復 net 測定）
// panel 判定（2026-12-16）: Sonic USDC.e/WETH 等の高回転プールと Unichain 上位プールの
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
// - Paraswap quote は Unichain (130) は使えるが Sonic (146) は
//   "Invalid network"（対応リストに載っているのに弾かれる）。KyberSwap は 429、
//   OpenOcean は Cloudflare 403、LI.FI は keyless レート制限のため、
//   exit は実行可能 quote ではなく想定手数料（チェーン別定数）で計算する。
//   net の内訳（gross / fee / impact / exit / gas）を全て記録するので、
//   想定を変えて再計算できる。impact なし版 net_no_impact_pct も併記する。
//
// 合格の形: net +0.30% 以上かつ10秒以上持続する機会が1日5回以上。
// 観測7日。開始48時間で net +0.30% 超が0回なら即終了（Fail Fast）。
// quote/spot 価格のみ・読み取り専用・dry-run。発注コードなし。
// 使い方: cargo run（既定 1440回 × 60秒 ≒ 24時間。Ctrl+C で止めても CSV は残る）
//         動作確認: ROUNDS=2 INTERVAL_SEC=5 cargo run
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GT_BASE: &str = "https://api.geckoterminal.com/api/v2";
const LLAMA_COINS: &str = "https://coins.llama.fi/prices/current/coingecko:ethereum,\
coingecko:sonic-3,coingecko:hyperliquid,coingecko:bitcoin,coingecko:usd-coin";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const CANDIDATE_NET_PCT: f64 = 0.30; // 合格の形の net ライン

struct Target {
    chain: &'static str,      // sonic / unichain
    name: &'static str,       // CSV 用の短い名前
    pool: &'static str,       // GeckoTerminal の pool address（v4 は pool id）
    asset: &'static str,      // 歪みを見る資産（表示用）
    quote: &'static str,      // 建値通貨（表示用）
    asset_is_base: bool,      // asset が base_token 側か
    asset_ref: &'static str,  // DefiLlama coins の id（coingecko:xxx）
    quote_ref: &'static str,  // 建値側の基準 id
    exit_fee_pct: f64,        // exit 想定手数料%（同チェーン最安ルート想定）
    gas_usd: f64,             // 1 tx あたり gas 想定（USD）
}

// 対象プールは weak-evm-scanner ダイジェスト（2026-12-15）と
// 2026-12-16 の GeckoTerminal 実測（流動性・回転率）から選定。
const TARGETS: [Target; 6] = [
    Target {
        chain: "sonic",
        name: "sonic-usdce-weth-oku",
        pool: "0xcfd41df89d060b72ebdd50d65f9021e4457c477e",
        asset: "WETH",
        quote: "USDC.e",
        asset_is_base: false,
        asset_ref: "coingecko:ethereum",
        quote_ref: "coingecko:usd-coin",
        exit_fee_pct: 0.15,
        gas_usd: 0.01,
    },
    Target {
        chain: "sonic",
        name: "sonic-weth-ws-shadow",
        pool: "0xb6d9b069f6b96a507243d501d1a23b3fccfc85d3",
        asset: "WETH",
        quote: "wS",
        asset_is_base: true,
        asset_ref: "coingecko:ethereum",
        quote_ref: "coingecko:sonic-3",
        exit_fee_pct: 0.15,
        gas_usd: 0.01,
    },
    Target {
        chain: "sonic",
        name: "sonic-usdce-ws-shadow",
        pool: "0x324963c267c354c7660ce8ca3f5f167e05649970",
        asset: "wS",
        quote: "USDC.e",
        asset_is_base: false,
        asset_ref: "coingecko:sonic-3",
        quote_ref: "coingecko:usd-coin",
        exit_fee_pct: 0.15,
        gas_usd: 0.01,
    },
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
    },
];

const CSV_HEADER: &str = "timestamp,chain,target,pool,asset,quote,pool_price,ref_price,\
gross_gap_pct,direction,fee_pct,impact_pct,exit_fee_pct,gas_pct,net_pct,\
net_no_impact_pct,reserve_usd,volume_h24_usd,persist_10s_net_pct,error";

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
                            let head: String =
                                body.chars().take(100).collect::<String>().replace('\n', " ");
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
    let reserve_usd = attrs
        .get("reserve_in_usd")
        .and_then(as_f64)
        .unwrap_or(0.0);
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
}

// 往復 net の計算。2方向を計算して良い方を採る。
// - buy_pool_sell_ref: プールで安く買い、基準市場で売る
// - sell_pool_buy_ref: プールで高く売り、基準市場で買い戻す
// impact は保守的な近似: trade / reserve（集中流動性では過大評価になりうるため
// impact なし版も併記し、内訳から再計算できるようにする）。
fn compute_net(t: &Target, pool: &PoolData, ref_price: f64) -> Measurement {
    let impact_pct = if pool.reserve_usd > 0.0 {
        100.0 * TRADE_USD / pool.reserve_usd
    } else {
        0.0
    };
    let gas_pct = 100.0 * (t.gas_usd * 2.0) / TRADE_USD; // entry + exit の2 tx
    let entry_cost = (pool.fee_pct + impact_pct) / 100.0;
    let exit_cost = t.exit_fee_pct / 100.0;

    let net_buy = ((ref_price * (1.0 - exit_cost)) / (pool.pool_price * (1.0 + entry_cost))
        - 1.0)
        * 100.0
        - gas_pct;
    let net_sell = ((pool.pool_price * (1.0 - entry_cost)) / (ref_price * (1.0 + exit_cost))
        - 1.0)
        * 100.0
        - gas_pct;
    let entry_cost_ni = pool.fee_pct / 100.0;
    let net_buy_ni = ((ref_price * (1.0 - exit_cost)) / (pool.pool_price * (1.0 + entry_cost_ni))
        - 1.0)
        * 100.0
        - gas_pct;
    let net_sell_ni = ((pool.pool_price * (1.0 - entry_cost_ni)) / (ref_price * (1.0 + exit_cost))
        - 1.0)
        * 100.0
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
    Ok(compute_net(t, &pool, ref_price))
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 1440);
    let interval = env_u64("INTERVAL_SEC", 60);

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("sonic-unichain-pool-gap/0.1")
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
        "開始: {}回 × {}秒おき / Sonic・Unichain プール歪み {}対象（${}相当、net +{}% が候補）",
        rounds,
        interval,
        TARGETS.len(),
        TRADE_USD,
        CANDIDATE_NET_PCT
    );

    let mut candidates = 0u64;
    for round in 1..=rounds {
        let ts = now_unix();
        let refs = match fetch_ref_prices(&client).await {
            Ok(r) => r,
            Err(e) => {
                // 基準価格が取れない回は全対象をエラー行として残す（空欄で誤魔化さない）
                eprintln!("[{}/{}] 基準価格取得失敗: {}", round, rounds, e);
                for t in &TARGETS {
                    let row = format!(
                        "{},{},{},{},{},{},,,,,,,,,,,,,,{}",
                        ts,
                        t.chain,
                        t.name,
                        t.pool,
                        t.asset,
                        t.quote,
                        e.replace(',', ";")
                    );
                    let _ = writeln!(file, "{}", row);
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
                    // 候補（net +0.30% 以上）は10秒後に再測して持続を見る。
                    // 再測失敗は握りつぶさず error 列に残す（空欄＝持続なしと
                    // 誤読しないため。2026-12-16 の候補1回がこれで判定不能だった）
                    let mut persist = None;
                    let mut persist_err = String::new();
                    if m.net_pct >= CANDIDATE_NET_PCT {
                        candidates += 1;
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        match fetch_ref_prices(&client).await {
                            Ok(refs2) => match measure(&client, t, &refs2).await {
                                Ok(m2) => persist = Some(m2.net_pct),
                                Err(e) => {
                                    persist_err =
                                        format!("persist_10s失敗: {}", e.replace(',', ";"))
                                }
                            },
                            Err(e) => {
                                persist_err =
                                    format!("persist_10s失敗: {}", e.replace(',', ";"))
                            }
                        }
                    }
                    let row = format!(
                        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                        ts,
                        t.chain,
                        t.name,
                        t.pool,
                        t.asset,
                        t.quote,
                        cell(Some(m.pool_price), 8),
                        cell(Some(m.ref_price), 8),
                        cell(Some(m.gross_gap_pct), 4),
                        m.direction,
                        cell(Some(m.fee_pct), 4),
                        cell(Some(m.impact_pct), 4),
                        cell(Some(t.exit_fee_pct), 4),
                        cell(Some(m.gas_pct), 4),
                        cell(Some(m.net_pct), 4),
                        cell(Some(m.net_no_impact_pct), 4),
                        cell(Some(m.reserve_usd), 2),
                        cell(m.volume_h24_usd, 2),
                        cell(persist, 4),
                        persist_err,
                    );
                    let _ = writeln!(file, "{}", row);
                    println!(
                        "[{}/{}] {} gross {:+.4}% net {:+.4}% (impactなし {:+.4}%) {}",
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
                        }
                    );
                }
                Err(e) => {
                    eprintln!("[{}/{}] {} 失敗: {}", round, rounds, t.name, e);
                    let row = format!(
                        "{},{},{},{},{},{},,,,,,,,,,,,,,{}",
                        ts,
                        t.chain,
                        t.name,
                        t.pool,
                        t.asset,
                        t.quote,
                        e.replace(',', ";")
                    );
                    let _ = writeln!(file, "{}", row);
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
        "完了。候補（net +{}% 以上）は {} 回。cat {} で記録を見てみよう。",
        CANDIDATE_NET_PCT, candidates, csv_path
    );
}
