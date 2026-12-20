// 実験017: 3Jane USD3 償還割引モニター（型②）
// Ethereum 上の USD3（シニア・トランシェ ERC-4626、6桁）について、
// $65（約¥10,000）USDC で Paraswap quote により買い、
//   raw_spread_pct        = NAV（オンチェーン convertToAssets）比の割安度
//   net_immediate_pct     = 即座に逆 quote で売り戻す出口込み net
//   net_redeem_nav_pct    = NAV 直接償還シナリオ net（ガス明示時のみ）
//   net_seal_scenario_pct = SEAL 割引約定シナリオ net（割引率・ガス明示時のみ）
// を測る。合格判定は EXIT_MODE で選んだ出口の net_exit_pct だけ。
// 教訓（exp-001/005/009）: 入口の割安は出口で消えることがある。
// ⚠️ 測定開始不可ゲート（panel 条件: 未確認のまま測定開始不可）:
// SEAL 公式条項・最低額・二次購入分の適格性・直接償還の現況・出口ガスが
// 未確認のため（DESIGN.md の未確認項目表）、EXP017_GATE_PASSED=1 を
// 明示しない限りチェックリストを表示して終了する。ゲート通過は人間の確認。
// source_type = aggregator_best（Paraswap 経由）。合格しても仮昇格（要再測）。
// 読み取り専用・dry-run。鍵・発注コードなし。
// 使い方（ゲート通過後）: EXP017_GATE_PASSED=1 cargo run --release
//   （ROUNDS / INTERVAL_SEC は環境変数で変更可。既定 4032回 × 300秒 = 14日分。
//     動作確認は EXP017_GATE_PASSED=1 ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const LLAMA_COINS: &str = "https://coins.llama.fi/prices/current";
const DEFAULT_RPC: &str = "https://ethereum-rpc.publicnode.com";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当。開始 USDC 枚数として扱う
const DEFAULT_THRESHOLD_PCT: f64 = 0.50; // 合格の形: 出口込み net +0.50%以上
const SUSTAIN_SEC: u64 = 1800; // 合格の形: 30分持続
const SOURCE_TYPE: &str = "aggregator_best";

// 対象（2026-12-20 公式 docs developers/addresses + オンチェーン実測で検証）
// USD3: 6桁、asset() = USDC、convertToAssets(1e6) = 1.197337 USDC
const USD3: &str = "0x056b269eb1f75477a8666ae8c7fe01b64dd55ecc";
const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
const NETWORK: u64 = 1; // Ethereum

// Paraswap 429 対策（exp-011 と同形式、env で上書き可）
const DEFAULT_QUOTE_INTERVAL_MS: u64 = 4000;
const DEFAULT_429_TRIP: u64 = 3; // 連続429この回数で一時停止
const DEFAULT_COOLDOWN_ROUNDS: u64 = 6; // 停止ラウンド数（300秒間隔で約30分）後に1回プローブ
const DEFAULT_429_BACKOFF_MS: u64 = 15000; // 429直後、次の quote 前に追加で待つ

const CSV_HEADER: &str = "timestamp,pair,chain,network,nav_usdc,preview_redeem_usdc,\
total_assets_usdc,total_supply_usd3,llama_price_usd,start_usdc,usd3_amount,\
implied_buy_price,raw_spread_pct,entry_net_nav_pct,back_usdc,gas_buy_usd,\
gas_sell_usd,gas_usd,net_immediate_pct,net_redeem_nav_pct,net_seal_scenario_pct,\
seal_discount_pct,breakeven_seal_discount_pct,exit_mode,net_exit_pct,qualified,\
sustained_min,source_type,error";

const GATE_CHECKLIST: &str = "\
exp-017: 測定開始不可ゲート（panel 条件: 未確認のまま測定開始不可）\n\
下記が公式/オンチェーンで確認でき、DESIGN.md の未確認項目表が更新されるまで開始しない:\n\
  1. SEAL 公式条項（原文・コントラクト・入札/請求手順・監査完了）\n\
  2. SEAL 最低入札額と $65 規模の参加可否\n\
  3. 二次市場購入 USD3 の償還/SEAL 適格性（地域制限含む）\n\
  4. 直接償還（ERC-4626 redeem）の現況（SEAL との併存/置換）\n\
  6. 償還/SEAL のガス代（REDEEM_GAS_USD / SEAL_GAS_USD に入れる値）\n\
  7. NAV（convertToAssets）が SEAL 割引基準と同一か\n\
確認後に EXP017_GATE_PASSED=1 と EXIT_MODE 等を明示して再実行すること。";

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
fn env_str(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}
fn env_f64(key: &str, default: f64) -> f64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
/// 未設定なら None（推計で埋めない項目用: 出口ガス・SEAL 割引率）
fn env_opt_f64(key: &str) -> Option<f64> {
    std::env::var(key).ok().and_then(|v| v.parse().ok())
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

/// 買い quote の実効価格（USD3 1枚あたり何 USDC か）
fn implied_buy_price(start_usdc: f64, usd3_amount: f64) -> f64 {
    start_usdc / usd3_amount
}

/// raw_spread: NAV 比で買いが何%割安か（正 = ディスカウント）。併記義務列。
fn raw_spread_pct(nav_usdc: f64, implied_price: f64) -> f64 {
    (nav_usdc - implied_price) / nav_usdc * 100.0
}

/// entry_net_nav: NAV 評価での入口の得（買いガス控除後）
fn entry_net_nav_pct(usd3_amount: f64, nav_usdc: f64, gas_buy_usd: f64) -> f64 {
    (usd3_amount * nav_usdc / TRADE_USD - 1.0) * 100.0 - gas_buy_usd / TRADE_USD * 100.0
}

/// net_immediate: 出口込み net（買って即売り戻し、ガス2tx控除後）
fn net_immediate_pct(back_usdc: f64, gas_buy_usd: f64, gas_sell_usd: f64) -> f64 {
    (back_usdc / TRADE_USD - 1.0) * 100.0 - (gas_buy_usd + gas_sell_usd) / TRADE_USD * 100.0
}

/// net_redeem_nav: NAV 直接償還シナリオ（償還ガスは明示入力値のみ）
fn net_redeem_nav_pct(usd3_amount: f64, nav_usdc: f64, gas_buy_usd: f64, redeem_gas_usd: f64) -> f64 {
    (usd3_amount * nav_usdc / TRADE_USD - 1.0) * 100.0
        - (gas_buy_usd + redeem_gas_usd) / TRADE_USD * 100.0
}

/// net_seal_scenario: SEAL で NAV 比 seal_discount_pct 割引で約定するシナリオ
fn net_seal_scenario_pct(
    usd3_amount: f64,
    nav_usdc: f64,
    seal_discount_pct: f64,
    gas_buy_usd: f64,
    seal_gas_usd: f64,
) -> f64 {
    (usd3_amount * nav_usdc * (1.0 - seal_discount_pct / 100.0) / TRADE_USD - 1.0) * 100.0
        - (gas_buy_usd + seal_gas_usd) / TRADE_USD * 100.0
}

/// breakeven_seal_discount: 出口込み net がちょうど threshold になる
/// SEAL 割引率の上限（%）。これより深い割引提示では合格帯に入らない。
/// seal_gas 未入力時は 0 で計算する（DESIGN.md に明示。楽観側の値）。
fn breakeven_seal_discount_pct(
    usd3_amount: f64,
    nav_usdc: f64,
    threshold_pct: f64,
    gas_buy_usd: f64,
    seal_gas_usd: f64,
) -> f64 {
    let need_usdc = TRADE_USD * (1.0 + threshold_pct / 100.0) + gas_buy_usd + seal_gas_usd;
    (1.0 - need_usdc / (usd3_amount * nav_usdc)) * 100.0
}

/// 出口モードに応じた判定用 net。シナリオ値が無いモードは None（空欄）。
fn net_exit_pct(
    exit_mode: &str,
    net_immediate: Option<f64>,
    net_redeem: Option<f64>,
    net_seal: Option<f64>,
) -> Option<f64> {
    match exit_mode {
        "redeem_nav" => net_redeem,
        "seal" => net_seal,
        _ => net_immediate,
    }
}

/// エピソード判定: 閾値超えが SUSTAIN_SEC 以上連続しているか。
/// 集計は行数でなくエピソード数（連続区間 = 1エピソード）。DESIGN.md 参照。
fn episode_sustained(above_since: Option<u64>, ts: u64) -> bool {
    above_since
        .map(|since| ts.saturating_sub(since) >= SUSTAIN_SEC)
        .unwrap_or(false)
}

/// サーキットブレーカー（Paraswap 429 対策、exp-011 と同形式）。
/// 連続429が trip 回に達したら cooldown ラウンド停止し、その後
/// 1回だけプローブする。プローブ成功で通常復帰、再び429なら再停止。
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
    fn record(&mut self, round: u64, is_429: bool, trip: u64, cooldown_rounds: u64) {
        if is_429 {
            self.consecutive_429 += 1;
            if self.consecutive_429 >= trip {
                self.skip_until_round = round + cooldown_rounds;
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

/// eth_call の結果（0x 付き hex）を u128 として読む。6桁トークンの
/// totalAssets（約1.1e14）まで u128 で十分収まる。
fn parse_eth_call_u128(body: &Value) -> Result<u128, String> {
    let hex = body["result"]
        .as_str()
        .ok_or_else(|| format!("rpc error: {}", body["error"]))?;
    let hex = hex.strip_prefix("0x").unwrap_or(hex);
    if hex.is_empty() {
        return Err("rpc: empty result".into());
    }
    u128::from_str_radix(hex, 16).map_err(|e| format!("rpc hex: {e}"))
}

async fn eth_call(client: &reqwest::Client, rpc: &str, to: &str, data: &str) -> Result<u128, String> {
    let payload = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "eth_call",
        "params": [{"to": to, "data": data}, "latest"]
    });
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(5 * attempt)).await;
        }
        // reqwest の json feature は使わない（exp-011 と同じ依存構成）
        match client
            .post(rpc)
            .header("Content-Type", "application/json")
            .body(payload.to_string())
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.map_err(|e| format!("body: {e}"))?;
                let body: Value =
                    serde_json::from_str(&text).map_err(|e| format!("json: {e}"))?;
                return parse_eth_call_u128(&body);
            }
            Ok(resp) => {
                let status = resp.status();
                last_err = format!("rpc http {status}");
                if status.as_u16() == 403 || status.as_u16() == 429 {
                    return Err(last_err);
                }
            }
            Err(e) => last_err = format!("rpc request: {e}"),
        }
    }
    Err(last_err)
}

struct NavSnapshot {
    nav_usdc: f64,            // convertToAssets(1 USD3)
    preview_redeem_usdc: f64, // previewRedeem(1 USD3)
    total_assets_usdc: f64,
    total_supply_usd3: f64,
}

/// NAV 一式をオンチェーンで読む。セレクタは ERC-4626 標準:
/// convertToAssets(uint256)=07a2d13a / previewRedeem(uint256)=4cdad506 /
/// totalAssets()=01e1d114 / totalSupply()=18160ddd。引数は 1 USD3 = 1e6。
async fn fetch_nav(client: &reqwest::Client, rpc: &str) -> Result<NavSnapshot, String> {
    let one = format!("{:064x}", 1_000_000u128);
    let nav_raw = eth_call(client, rpc, USD3, &format!("0x07a2d13a{one}")).await?;
    let preview_raw = eth_call(client, rpc, USD3, &format!("0x4cdad506{one}")).await?;
    let assets_raw = eth_call(client, rpc, USD3, "0x01e1d114").await?;
    let supply_raw = eth_call(client, rpc, USD3, "0x18160ddd").await?;
    Ok(NavSnapshot {
        nav_usdc: nav_raw as f64 / 1e6,
        preview_redeem_usdc: preview_raw as f64 / 1e6,
        total_assets_usdc: assets_raw as f64 / 1e6,
        total_supply_usd3: supply_raw as f64 / 1e6,
    })
}

/// DefiLlama coins 価格。USD3 は NAV 近似（市場価格ではない。DESIGN.md 参照）。
/// 乖離監視用に記録するだけで、判定には使わない。
fn parse_llama_price(body: &Value) -> Option<f64> {
    let key = format!("ethereum:{USD3}");
    parse_f64(&body["coins"][&key]["price"])
}

struct Quote {
    dest_amount: f64, // 6桁トークンの枚数（人間単位）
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
        dest_amount: dest_raw / 1e6,
        gas_usd: parse_f64(&route["gasCostUSD"]).unwrap_or(0.0),
    })
}

/// Paraswap 実行 quote（6桁 -> 6桁）。amount は人間単位。
async fn fetch_quote(
    client: &reqwest::Client,
    src: &str,
    dest: &str,
    amount: f64,
) -> Result<Quote, String> {
    let amount_raw = (amount * 1e6) as u128;
    let base = env_str("PARASWAP_BASE_URL", PARASWAP_BASE);
    let url = format!(
        "{base}?srcToken={src}&destToken={dest}&amount={amount_raw}\
         &srcDecimals=6&destDecimals=6&side=SELL&network={NETWORK}"
    );
    let body = get_json(client, &url).await?;
    parse_paraswap(&body)
}

#[tokio::main]
async fn main() {
    // ⚠️ 測定開始不可ゲート: 未確認項目（DESIGN.md）が解消し、人間が
    // 確認した場合のみ EXP017_GATE_PASSED=1 を明示する。未明示なら
    // CSV を作らずチェックリストを表示して終了する。
    if std::env::var("EXP017_GATE_PASSED").as_deref() != Ok("1") {
        eprintln!("{GATE_CHECKLIST}");
        std::process::exit(2);
    }

    let rounds = env_u64("ROUNDS", 4032); // 14日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let quote_interval_ms = env_u64("QUOTE_INTERVAL_MS", DEFAULT_QUOTE_INTERVAL_MS);
    let trip_429 = env_u64("PARASWAP_429_TRIP", DEFAULT_429_TRIP).max(1);
    let cooldown_rounds = env_u64("PARASWAP_COOLDOWN_ROUNDS", DEFAULT_COOLDOWN_ROUNDS);
    let backoff_429_ms = env_u64("PARASWAP_429_BACKOFF_MS", DEFAULT_429_BACKOFF_MS);
    let rpc = env_str("ETH_RPC_URL", DEFAULT_RPC);
    let exit_mode = env_str("EXIT_MODE", "immediate");
    // 出口ガス・SEAL 割引率は確認値の明示入力のみ。未入力ならシナリオ列は空欄
    let redeem_gas_usd = env_opt_f64("REDEEM_GAS_USD");
    let seal_discount_pct = env_opt_f64("SEAL_DISCOUNT_PCT");
    let seal_gas_usd = env_opt_f64("SEAL_GAS_USD");

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-017 3jane-usd3-redemption-discount: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% trade=${TRADE_USD} exit_mode={exit_mode} \
         redeem_gas={redeem_gas_usd:?} seal_discount={seal_discount_pct:?} \
         seal_gas={seal_gas_usd:?} quote_interval={quote_interval_ms}ms -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("usd3-redemption-discount/0.1")
        .build()
        .expect("client");

    let mut above_since: Option<u64> = None; // 閾値超え区間の開始時刻
    let mut circuit = RouteCircuit::default();
    let mut pending_backoff_ms: u64 = 0;

    for round in 1..=rounds {
        let ts = now_unix();
        let fmt = |v: Option<f64>, prec: usize| match v {
            Some(x) => format!("{x:.prec$}"),
            None => String::new(),
        };

        // NAV（オンチェーン）と DefiLlama 価格（記録のみ）
        let (nav, mut err_parts) = match fetch_nav(&client, &rpc).await {
            Ok(n) => (Some(n), Vec::new()),
            Err(e) => (None, vec![format!("nav: {e}")]),
        };
        let llama_url = format!(
            "{}/ethereum:{USD3}",
            env_str("LLAMA_BASE_URL", LLAMA_COINS)
        );
        let llama_price = match get_json(&client, &llama_url).await {
            Ok(body) => parse_llama_price(&body),
            Err(e) => {
                err_parts.push(format!("llama: {e}"));
                None
            }
        };

        // 買い quote -> 売り戻し quote（429 対策は exp-011 と同形式）
        let (mut usd3_amount, mut gas_buy, mut back_usdc, mut gas_sell) =
            (None, None, None, None);
        let mut quote_err = String::new();
        if circuit.should_skip(round) {
            quote_err = format!(
                "skipped: paraswap circuit open (429 x{trip_429}; probe at round {})",
                circuit.skip_until_round
            );
        } else {
            tokio::time::sleep(Duration::from_millis(quote_interval_ms + pending_backoff_ms))
                .await;
            pending_backoff_ms = 0;
            match fetch_quote(&client, USDC, USD3, TRADE_USD).await {
                Ok(b) => {
                    usd3_amount = Some(b.dest_amount);
                    gas_buy = Some(b.gas_usd);
                    tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
                    match fetch_quote(&client, USD3, USDC, b.dest_amount).await {
                        Ok(s) => {
                            back_usdc = Some(s.dest_amount);
                            gas_sell = Some(s.gas_usd);
                        }
                        Err(e) => quote_err = format!("sell quote: {e}"),
                    }
                }
                Err(e) => quote_err = format!("buy quote: {e}"),
            }
            let hit_429 = is_http_429(&quote_err);
            circuit.record(round, hit_429, trip_429, cooldown_rounds);
            if hit_429 {
                pending_backoff_ms = backoff_429_ms;
            }
        }
        if !quote_err.is_empty() {
            // skipped 行は error 列の先頭に skipped: を置く（summary.py の別計数条件）
            if quote_err.starts_with("skipped:") {
                err_parts.insert(0, quote_err);
            } else {
                err_parts.push(quote_err);
            }
        }

        let nav_usdc = nav.as_ref().map(|n| n.nav_usdc);
        let implied = usd3_amount.map(|a| implied_buy_price(TRADE_USD, a));
        let raw_spread = match (nav_usdc, implied) {
            (Some(n), Some(i)) => Some(raw_spread_pct(n, i)),
            _ => None,
        };
        let entry_net = match (usd3_amount, nav_usdc, gas_buy) {
            (Some(a), Some(n), Some(g)) => Some(entry_net_nav_pct(a, n, g)),
            _ => None,
        };
        let net_imm = match (back_usdc, gas_buy, gas_sell) {
            (Some(back), Some(gb), Some(gs)) => Some(net_immediate_pct(back, gb, gs)),
            _ => None,
        };
        let net_redeem = match (usd3_amount, nav_usdc, gas_buy, redeem_gas_usd) {
            (Some(a), Some(n), Some(g), Some(rg)) => Some(net_redeem_nav_pct(a, n, g, rg)),
            _ => None,
        };
        let net_seal = match (usd3_amount, nav_usdc, gas_buy, seal_discount_pct, seal_gas_usd) {
            (Some(a), Some(n), Some(g), Some(d), Some(sg)) => {
                Some(net_seal_scenario_pct(a, n, d, g, sg))
            }
            _ => None,
        };
        let breakeven = match (usd3_amount, nav_usdc, gas_buy) {
            (Some(a), Some(n), Some(g)) => Some(breakeven_seal_discount_pct(
                a,
                n,
                threshold,
                g,
                seal_gas_usd.unwrap_or(0.0),
            )),
            _ => None,
        };
        let net_exit = net_exit_pct(&exit_mode, net_imm, net_redeem, net_seal);
        let gas_total = match (gas_buy, gas_sell) {
            (Some(a), Some(b)) => Some(a + b),
            _ => gas_buy,
        };

        let qualified = net_exit.map(|n| n >= threshold).unwrap_or(false);
        let sustained_min = if qualified {
            let since = *above_since.get_or_insert(ts);
            Some((ts.saturating_sub(since)) as f64 / 60.0)
        } else {
            above_since = None; // 閾値割れ・エラーで区間は切れる（保守的）
            None
        };
        let err = err_parts.join(" ").replace(',', ";");
        let _ = writeln!(
            file,
            "{ts},eth-usd3,ethereum,{NETWORK},{},{},{},{},{},{TRADE_USD:.6},{},{},{},{},{},{},{},{},{},{},{},{},{},{exit_mode},{},{},{},{SOURCE_TYPE},{err}",
            fmt(nav_usdc, 6),
            fmt(nav.as_ref().map(|n| n.preview_redeem_usdc), 6),
            fmt(nav.as_ref().map(|n| n.total_assets_usdc), 2),
            fmt(nav.as_ref().map(|n| n.total_supply_usd3), 6),
            fmt(llama_price, 6),
            fmt(usd3_amount, 6),
            fmt(implied, 6),
            fmt(raw_spread, 4),
            fmt(entry_net, 4),
            fmt(back_usdc, 6),
            fmt(gas_buy, 4),
            fmt(gas_sell, 4),
            fmt(gas_total, 4),
            fmt(net_imm, 4),
            fmt(net_redeem, 4),
            fmt(net_seal, 4),
            fmt(seal_discount_pct, 4),
            fmt(breakeven, 4),
            fmt(net_exit, 4),
            if qualified { 1 } else { 0 },
            fmt(sustained_min, 1),
        );
        println!(
            "[{round}/{rounds}] ts={ts} nav={} raw={} net_exit({exit_mode})={} \
             breakeven_seal={} qualified={} sustained30={} err={}",
            fmt(nav_usdc, 6),
            fmt(raw_spread, 3),
            fmt(net_exit, 3),
            fmt(breakeven, 3),
            if qualified { 1 } else { 0 },
            episode_sustained(above_since, ts),
            if err.is_empty() { "-".into() } else { err.clone() }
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

    // 2026-12-20 実測: NAV 1.197337、65 USDC -> 55.336187 USD3（ガス $0.043882）、
    // 売り戻し 64.930188 USDC（ガス $0.058307）
    const NAV: f64 = 1.197337;
    const AMOUNT: f64 = 55.336187;

    #[test]
    fn raw_spread_and_entry_net_measured() {
        let implied = implied_buy_price(TRADE_USD, AMOUNT);
        assert!((implied - 1.174638).abs() < 1e-6, "implied={implied}");
        // NAV 比 +1.896% の割安
        assert!((raw_spread_pct(NAV, implied) - 1.8958).abs() < 0.001);
        // NAV 評価の入口 +1.932% - 買いガス 0.068% = 約 +1.865%
        let e = entry_net_nav_pct(AMOUNT, NAV, 0.043882);
        assert!((e - 1.8649).abs() < 0.001, "entry={e}");
    }

    #[test]
    fn net_immediate_is_exit_included() {
        // 実測の即時往復は負（割引は出口で消える。exp-009 の構造）
        let n = net_immediate_pct(64.930188, 0.043882, 0.058307);
        assert!((n - (-0.2646)).abs() < 0.001, "net={n}");
        assert!(n < DEFAULT_THRESHOLD_PCT);
    }

    #[test]
    fn redeem_and_seal_scenarios() {
        // NAV 償還が通り償還ガスが売り戻しガス並みなら合格帯（仮定計算）
        let r = net_redeem_nav_pct(AMOUNT, NAV, 0.043882, 0.058307);
        assert!((r - 1.7752).abs() < 0.001, "redeem={r}");
        assert!(r >= DEFAULT_THRESHOLD_PCT);
        // SEAL 割引 1.0% なら合格帯、2.0% なら不合格
        assert!(net_seal_scenario_pct(AMOUNT, NAV, 1.0, 0.043882, 0.058307) >= 0.50);
        assert!(net_seal_scenario_pct(AMOUNT, NAV, 2.0, 0.043882, 0.058307) < 0.50);
        // breakeven は約 1.25%。その割引で net はちょうど +0.50%
        let be = breakeven_seal_discount_pct(AMOUNT, NAV, 0.50, 0.043882, 0.058307);
        assert!((be - 1.2510).abs() < 0.001, "breakeven={be}");
        let at_be = net_seal_scenario_pct(AMOUNT, NAV, be, 0.043882, 0.058307);
        assert!((at_be - 0.50).abs() < 1e-9, "at_be={at_be}");
    }

    #[test]
    fn exit_mode_selects_judgement_net() {
        assert_eq!(net_exit_pct("immediate", Some(-0.26), Some(1.77), None), Some(-0.26));
        assert_eq!(net_exit_pct("redeem_nav", Some(-0.26), Some(1.77), None), Some(1.77));
        // シナリオ値が無いモードは None（推計で埋めず qualified にならない）
        assert_eq!(net_exit_pct("seal", Some(-0.26), Some(1.77), None), None);
        assert_eq!(net_exit_pct("unknown", Some(-0.26), None, None), Some(-0.26));
    }

    #[test]
    fn qualified_episode_needs_30min_span() {
        assert!(!episode_sustained(None, 10_000));
        assert!(!episode_sustained(Some(10_000), 10_000 + 1799));
        assert!(episode_sustained(Some(10_000), 10_000 + 1800));
    }

    #[test]
    fn parse_eth_call_measured() {
        // 2026-12-20 実測 convertToAssets(1e6) = 1197337
        let body: Value = serde_json::json!({
            "jsonrpc": "2.0", "id": 1,
            "result": "0x0000000000000000000000000000000000000000000000000000000000124519"
        });
        assert_eq!(parse_eth_call_u128(&body).unwrap(), 1_197_337);
        // totalAssets 実測 $111,239,120.122502
        let body: Value = serde_json::json!({
            "result": "0x0000000000000000000000000000000000000000000000000000652be03d7286"
        });
        assert_eq!(parse_eth_call_u128(&body).unwrap(), 111_239_120_122_502);
        // RPC エラーは Err（0 で埋めない）
        let err: Value = serde_json::json!({"error": {"code": -32000, "message": "x"}});
        assert!(parse_eth_call_u128(&err).is_err());
    }

    #[test]
    fn parse_paraswap_and_llama_measured() {
        // 2026-12-20 実測 Paraswap 買い quote の抜粋（6桁）
        let body: Value = serde_json::json!({
            "priceRoute": {"destAmount": "55336187", "gasCostUSD": "0.043882"}
        });
        let q = parse_paraswap(&body).unwrap();
        assert!((q.dest_amount - AMOUNT).abs() < 1e-9);
        assert!((q.gas_usd - 0.043882).abs() < 1e-12);
        let err: Value = serde_json::json!({"error": "Rate limit reached"});
        assert_eq!(parse_paraswap(&err).err().unwrap(), "Rate limit reached");
        // DefiLlama 実測 1.19697（NAV 近似。判定には使わない）
        let body: Value = serde_json::json!({
            "coins": {format!("ethereum:{USD3}"): {"price": 1.1969734669783199, "decimals": 6}}
        });
        assert!((parse_llama_price(&body).unwrap() - 1.196973).abs() < 1e-6);
    }

    #[test]
    fn paraswap_circuit_trips_and_probes() {
        let mut c = RouteCircuit::default();
        c.record(1, true, 3, 6);
        c.record(2, true, 3, 6);
        assert!(!c.should_skip(3));
        c.record(3, true, 3, 6);
        assert!(c.should_skip(4));
        assert!(c.should_skip(8));
        assert!(!c.should_skip(9));
        c.record(9, true, 3, 6);
        assert!(c.should_skip(10));
        // プローブ成功で通常復帰
        c.record(15, false, 3, 6);
        assert!(!c.should_skip(16));
        assert!(is_http_429("buy quote: http 429 Too Many Requests"));
        assert!(!is_http_429("http 403 Forbidden"));
    }

    #[test]
    fn csv_header_has_mandatory_columns() {
        // panel 改善（2026-12-19）: raw_spread 併記義務 + source_type タグ
        assert_eq!(CSV_HEADER.split(',').count(), 29);
        for col in [
            "raw_spread_pct",
            "net_exit_pct",
            "breakeven_seal_discount_pct",
            "source_type",
            "qualified",
            "error",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
        assert_eq!(SOURCE_TYPE, "aggregator_best");
        // ゲート文に測定開始不可と確認項目が含まれる
        assert!(GATE_CHECKLIST.contains("測定開始不可"));
        assert!(GATE_CHECKLIST.contains("EXP017_GATE_PASSED=1"));
    }
}
