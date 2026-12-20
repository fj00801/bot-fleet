// 実験022: 非対称L2（Soneium/Abstract系）Canon/サードパーティ見積もり乖離（型④）
// 入金は速い/安いのに公式（canonical）出金が遅い非対称L2では、即時出口を
// 担うサードパーティ（Relay / LI.FI）の見積もりに出口プレミアムが織り込まれる。
// 公式ブリッジは原則 1:1（par）だが Soneium は約7日、Abstract は最大約24時間
// かかる。その par 参照値とサードパーティ即時見積もりの乖離（canon_gap_pct）と、
// 出口込み往復 net（入口サードパーティ × 出口最良サードパーティ）を測る。
// exp-012（新興L2⇔Base）/ exp-014（L2→L1 LP乖離）との違いは、公式 par を
// 明示的な参照列として持ち、Abstract の対応消失もプローブで記録する点。
//   canon_gap_pct          = (65 - 着金額)/65*100（正 = 即時見積もりが par より悪い）
//   roundtrip_best_net_pct = 往路 quote × 復路 quote（最良プロバイダ）- ガス2tx%
//   canon_exit_net_pct     = 入口 quote × 公式 par 出口 - 入口ガス% - claimガス%
//                            （Ethereum→Soneium 入口行のみ。7日ロックは未価格付け）
// 合格の形: 出口込み往復 net >= +0.35% のエピソードが2回/日、かつ skipped < 20%。
//           source_type=market_ref のため合格しても仮昇格（要再測）。
// 期間7日。Fail Fast: 72時間時点で欠測（error+skipped）> 40%、または
//           往復 net の最大値が < 0%（一度もプラスなし）なら終了。
// Abstract（2741）は 2026-12-20 実測で Relay UNSUPPORTED_CHAIN / LI.FI 未対応 /
// Across 経路なしのため、毎ラウンドは叩かず60ラウンドに1回だけプローブする。
// 未対応応答は error ではなく skipped に分離記録する（欠測の内訳を混ぜない）。
// Relay 429 対策は exp-010/012/014 と同じ（呼び出し間隔1500ms＋経路別
// サーキットブレーカー）。LI.FI にも間隔1000ms＋同じブレーカーを適用する。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし（見積もり取得のみ）。
// 使い方: cargo run --release（既定 10080回 × 60秒 = 7日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const RELAY_QUOTE: &str = "https://api.relay.link/quote";
const LIFI_QUOTE: &str = "https://li.quest/v1/quote";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DECIMALS: u32 = 6; // 全対象 USDC / USDC.e 6桁
const DEFAULT_THRESHOLD_PCT: f64 = 0.35; // 合格の形: 出口込み往復 net +0.35%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.20; // 候補帯（集計の目安。Fail Fast は net<0% 判定）
                                         // 公式出口の claim（prove+finalize 等）ガス仮定。L1 ガス次第で大きく振れるため
                                         // 環境変数で上書き可。canon_exit_net はこの仮定と7日ロック未価格付けに依存する。
const DEFAULT_CANON_CLAIM_GAS_USD: f64 = 0.05;
// 429 対策（exp-010 panel）: 呼び出し前間隔と経路別サーキットブレーカー。
// env で上書き可: RELAY_INTERVAL_MS / LIFI_INTERVAL_MS / CIRCUIT_429_TRIP /
// CIRCUIT_COOLDOWN_ROUNDS（旧名 RELAY_429_TRIP / RELAY_COOLDOWN_ROUNDS も可）
const DEFAULT_RELAY_INTERVAL_MS: u64 = 1500;
const DEFAULT_LIFI_INTERVAL_MS: u64 = 1000;
const DEFAULT_CIRCUIT_429_TRIP: u64 = 3; // 連続429この回数で経路を一時停止
const DEFAULT_CIRCUIT_COOLDOWN_ROUNDS: u64 = 30; // 停止ラウンド数（約30分）後に1回プローブ
const DEFAULT_ABSTRACT_PROBE_EVERY_ROUNDS: u64 = 60; // Abstract プローブ間隔（約1時間）
                                                     // LI.FI は鍵なし quote のレート制限が厳しい（2026-12-20 実測: 数回で
                                                     // 429 "Rate limit exceeded, retry in 1 hour"）。毎ラウンドの本線にはせず、
                                                     // 6時間に1回のクロスチェック用プローブに絞る（本線は Relay）。
const DEFAULT_LIFI_PROBE_EVERY_ROUNDS: u64 = 360;
// 見積もりのみで署名・残高は不要（Relay/LI.FI とも実測確認済み）
const DUMMY_USER: &str = "0x0000000000000000000000000000000000000001";
// 公式 par は市場価格ではなく参照値。panel 改善ルールにより全行 market_ref で、
// 合格しても仮昇格（pool_quote / 実行 quote での再測が必要）。
const SOURCE_TYPE: &str = "market_ref";

const CSV_HEADER: &str = "timestamp,provider,tool,source_type,from_chain,to_chain,\
amount_in_usd,amount_out_usd,raw_spread_pct,oneway_net_pct,gas_usd,fill_time_sec,\
canon_par_usd,canon_gap_pct,canon_direct,canon_delay_h,canon_exit_net_pct,\
roundtrip_best_net_pct,roundtrip_via,above_candidate,above_threshold,episode_first,error";

struct Chain {
    id: &'static str,
    chain_id: u64,
    usdc: &'static str, // LI.FI は小文字アドレスでないと token 解決に失敗する（実測）
    canon_exit_delay_h: f64, // 公式出金の目安時間（入口方向では使わない）
}

// ハブ（成熟側）: Ethereum は公式ブリッジの相手側、Base は実用上の入口。
const ETHEREUM: Chain = Chain {
    id: "ethereum",
    chain_id: 1,
    usdc: "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48",
    canon_exit_delay_h: 0.0,
};
const BASE: Chain = Chain {
    id: "base",
    chain_id: 8453,
    usdc: "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913",
    canon_exit_delay_h: 0.0,
};
// Soneium（1868）: USDC.e（bridged、正規 USDC ではない）。公式出金は約7日。
// 2026-12-20 実測: Relay / LI.FI とも Base・Ethereum 両方向 quote 可。
// Across は available-routes に Soneium 経路なしのため叩かない。
const SONEIUM: Chain = Chain {
    id: "soneium",
    chain_id: 1868,
    usdc: "0xba9986d2381edf1da03b0b9c1f8b00dc4aacc369",
    canon_exit_delay_h: 168.0,
};
// Abstract（2741）: ZK Stack、公式出金は最大約24時間（資料により約3時間〜）。
// 2026-12-20 実測: Relay UNSUPPORTED_CHAIN、LI.FI 未対応、Across 経路なし。
// 対応が戻るかを見るプローブ対象（Ethereum 両方向のみ、60ラウンドに1回）。
const ABSTRACT: Chain = Chain {
    id: "abstract",
    chain_id: 2741,
    usdc: "0x84a71ccd554cc1b02749b35d22f684cc8ec987e1",
    canon_exit_delay_h: 24.0,
};

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
fn env_u64_alias(key: &str, alias: &str, default: u64) -> u64 {
    std::env::var(key)
        .or_else(|_| std::env::var(alias))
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

/// raw_spread%: ガス控除前の純粋な着金額乖離（panel 改善: 推計値を含む
/// 実験は集計表に raw_spread 併記）
fn raw_spread_pct(amount_out_usd: f64) -> f64 {
    (amount_out_usd / TRADE_USD - 1.0) * 100.0
}

/// 片道 net%: 着金額の乖離から起点ガス%を引く（ブリッジ手数料は着金額に控除済み）
fn oneway_net_pct(amount_out_usd: f64, gas_usd: f64) -> f64 {
    raw_spread_pct(amount_out_usd) - gas_usd / TRADE_USD * 100.0
}

/// canon_gap%: 公式 par（1:1）に対する即時見積もりの目減り。
/// 出口行で正に大きいほど「今すぐ出る」プレミアムが重い（仮説の直接の観測量）。
fn canon_gap_pct(amount_out_usd: f64) -> f64 {
    (TRADE_USD - amount_out_usd) / TRADE_USD * 100.0
}

/// 出口込み往復 net%: 往路・復路とも $65 quote の着金額比を掛け、ガス2tx分を引く。
/// 判定はこれで行う（quote 差や片道の甘さでは数えない。exp-009/2026-12-16 教訓）。
fn roundtrip_net_pct(out_fwd: f64, out_rev: f64, gas_fwd: f64, gas_rev: f64) -> f64 {
    ((out_fwd / TRADE_USD) * (out_rev / TRADE_USD) - 1.0) * 100.0
        - (gas_fwd + gas_rev) / TRADE_USD * 100.0
}

/// 公式出口込み net%: 入口はサードパーティ即時 quote、出口は公式 par（1:1）。
/// claim ガス仮定を引くが、出金ロック期間（Soneium 約7日）の時間コストは
/// 価格付けしていない。判定には使わず、canon_gap の裏側として併記する。
fn canon_exit_net_pct(entry_out_usd: f64, entry_gas_usd: f64, claim_gas_usd: f64) -> f64 {
    raw_spread_pct(entry_out_usd) - (entry_gas_usd + claim_gas_usd) / TRADE_USD * 100.0
}

/// エピソード開始か: 閾値超えで、前ラウンドは閾値超えでなかった行。
/// 合格の形は「行数」ではなくエピソード数/日で数える（行数水増し防止）。
fn is_episode_first(above_threshold: bool, was_above_prev_round: bool) -> bool {
    above_threshold && !was_above_prev_round
}

/// 欠測率: (error + skipped) / 全行。Fail Fast（72hで >40%）の判定量。
/// skipped 率単独（合格条件 <20%）とは分けて集計する。
fn missing_ratio(errors: usize, skipped: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        (errors + skipped) as f64 / total as f64
    }
}

/// 経路別サーキットブレーカー（429 対策、exp-010 と同型）。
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

/// 未対応応答か（Abstract プローブ等）。未対応は「取得失敗」ではなく
/// 意図的に測れない状態として skipped に分離する。
fn is_unsupported(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("unsupported_chain")
        || e.contains("unsupported chain")
        || e.contains("must be equal to one of the allowed values")
        || e.contains("could not find token")
}

struct Quote {
    amount_out_usd: f64,
    gas_usd: f64,
    fill_time_sec: Option<f64>,
    tool: String, // LI.FI の実経路（例 relaydepository）。Relay は "relay"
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
        tool: "relay".to_string(),
    })
}

fn parse_lifi(body: &Value) -> Result<Quote, String> {
    let est = &body["estimate"];
    let out_raw = parse_f64(&est["toAmount"]).ok_or_else(|| {
        body["message"]
            .as_str()
            .unwrap_or("toAmount missing")
            .to_string()
    })?;
    // gasCosts は起点 tx ガスの USD 換算（feeCosts は着金額に控除済みのため足さない）
    let gas_usd = est["gasCosts"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|g| parse_f64(&g["amountUSD"]))
                .sum::<f64>()
        })
        .unwrap_or(0.0);
    Ok(Quote {
        amount_out_usd: out_raw / 10f64.powi(DECIMALS as i32),
        gas_usd,
        fill_time_sec: parse_f64(&est["executionDuration"]),
        tool: body["tool"].as_str().unwrap_or("lifi").to_string(),
    })
}

async fn send_json(req: reqwest::RequestBuilder) -> Result<Value, String> {
    // 取得失敗は最大3回再試行。ただし 403/429 と未対応（400/404）は再試行せず
    // 即記録する（レート制限・未対応経路を叩き続けず、Fail Fast 材料として可視化）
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

async fn fetch_lifi(client: &reqwest::Client, from: &Chain, to: &Chain) -> Result<Quote, String> {
    let amount = (TRADE_USD * 10f64.powi(DECIMALS as i32)) as u64;
    let url = format!(
        "{LIFI_QUOTE}?fromChain={}&toChain={}&fromToken={}&toToken={}\
         &fromAmount={amount}&fromAddress={DUMMY_USER}",
        from.chain_id, to.chain_id, from.usdc, to.usdc
    );
    let body = send_json(client.get(&url)).await?;
    parse_lifi(&body)
}

struct Row {
    provider: &'static str,
    from: &'static Chain,
    to: &'static Chain,
    quote: Result<Quote, String>,
}

/// 公式ブリッジが直接つなぐ相手か（Ethereum ⇔ 非対称L2 のみ true）。
/// Base 経由は公式 par と直接比べられないため canon_direct=0 の参照扱い。
fn canon_direct(from: &Chain, to: &Chain) -> bool {
    (from.id == "ethereum" && (to.id == "soneium" || to.id == "abstract"))
        || (to.id == "ethereum" && (from.id == "soneium" || from.id == "abstract"))
}

/// 公式出金の目安時間。出口方向（非対称L2→Ethereum）のみ値を持ち、
/// 入口・Base 経由は 0（公式遅延の対象ではない）。
fn canon_delay_h(from: &Chain, to: &Chain) -> f64 {
    if to.id == "ethereum" {
        from.canon_exit_delay_h
    } else {
        0.0
    }
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 10080); // 7日 × 1440回/日
    let interval_sec = env_u64("INTERVAL_SEC", 60);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let claim_gas = env_f64("CANON_CLAIM_GAS_USD", DEFAULT_CANON_CLAIM_GAS_USD);
    let relay_interval_ms = env_u64("RELAY_INTERVAL_MS", DEFAULT_RELAY_INTERVAL_MS);
    let lifi_interval_ms = env_u64("LIFI_INTERVAL_MS", DEFAULT_LIFI_INTERVAL_MS);
    let circuit_trip = env_u64_alias(
        "CIRCUIT_429_TRIP",
        "RELAY_429_TRIP",
        DEFAULT_CIRCUIT_429_TRIP,
    )
    .max(1);
    let circuit_cooldown = env_u64_alias(
        "CIRCUIT_COOLDOWN_ROUNDS",
        "RELAY_COOLDOWN_ROUNDS",
        DEFAULT_CIRCUIT_COOLDOWN_ROUNDS,
    );
    let probe_every = env_u64(
        "ABSTRACT_PROBE_EVERY_ROUNDS",
        DEFAULT_ABSTRACT_PROBE_EVERY_ROUNDS,
    )
    .max(1);
    let lifi_probe_every =
        env_u64("LIFI_PROBE_EVERY_ROUNDS", DEFAULT_LIFI_PROBE_EVERY_ROUNDS).max(1);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-022 asymmetric-l2-canon-gap: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% candidate={candidate}% trade=${TRADE_USD} \
         claim_gas=${claim_gas} relay_interval={relay_interval_ms}ms \
         lifi_interval={lifi_interval_ms}ms circuit_trip={circuit_trip} \
         circuit_cooldown={circuit_cooldown}rounds abstract_probe_every={probe_every}rounds \
         lifi_probe_every={lifi_probe_every}rounds \
         source_type={SOURCE_TYPE} -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("asymmetric-l2-canon-gap/0.1")
        .build()
        .expect("client");

    // 経路別サーキットブレーカー: "provider:from->to" -> 状態
    let mut circuits: HashMap<String, RouteCircuit> = HashMap::new();
    // 前ラウンドに閾値超えだったキー（エピソード開始の判定用）
    let mut above_prev: HashSet<String> = HashSet::new();
    // 累計（Fail Fast / skipped 率の途中経過を標準出力で見えるようにする）
    let mut total_rows = 0usize;
    let mut total_errors = 0usize;
    let mut total_skipped = 0usize;
    let mut total_episodes = 0usize;
    let mut best_roundtrip = f64::MIN;

    for round in 1..=rounds {
        let ts = now_unix();

        // 本測定: Soneium ⇔ Ethereum / Base の両方向 × Relay = 4行/ラウンド。
        // LI.FI は鍵なしレート制限が厳しいため360ラウンドに1回だけ
        // クロスチェック用に同じ4経路を追加する。Abstract プローブ
        // （60ラウンドに1回）は Relay のみ（LI.FI 未対応で枠を浪費しない）。
        let main_routes: Vec<(&Chain, &Chain)> = vec![
            (&ETHEREUM, &SONEIUM),
            (&SONEIUM, &ETHEREUM),
            (&BASE, &SONEIUM),
            (&SONEIUM, &BASE),
        ];
        let mut routes: Vec<(&Chain, &Chain, &[&str])> = main_routes
            .iter()
            .map(|&(f, t)| (f, t, &["relay"][..]))
            .collect();
        if round % lifi_probe_every == 1 % lifi_probe_every {
            for &(f, t) in &main_routes {
                routes.push((f, t, &["lifi"][..]));
            }
        }
        if round % probe_every == 1 % probe_every {
            routes.push((&ETHEREUM, &ABSTRACT, &["relay"][..]));
            routes.push((&ABSTRACT, &ETHEREUM, &["relay"][..]));
        }

        let mut rows: Vec<Row> = Vec::new();
        for (from, to, providers) in routes {
            for &provider in providers {
                let route = format!("{provider}:{}->{}", from.id, to.id);
                let circuit = circuits.entry(route).or_default();
                let quote = if circuit.should_skip(round) {
                    Err(format!(
                        "skipped: {provider} circuit open (429 x{circuit_trip}; probe at round {})",
                        circuit.skip_until_round
                    ))
                } else {
                    let wait_ms = if provider == "relay" {
                        relay_interval_ms
                    } else {
                        lifi_interval_ms
                    };
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                    let q = if provider == "relay" {
                        fetch_relay(&client, from, to).await
                    } else {
                        fetch_lifi(&client, from, to).await
                    };
                    // 未対応は skipped に分離（error 率・欠測内訳を混ぜない）。
                    // ただしサーキット判定は生の結果（429 か否か）で行う。
                    let is_429 = q.as_ref().err().map(|e| is_http_429(e)).unwrap_or(false);
                    circuit.record(round, is_429, circuit_trip, circuit_cooldown);
                    match q {
                        Err(e) if is_unsupported(&e) => Err(format!("skipped: unsupported ({e})")),
                        other => other,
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

        let mut above_now: HashSet<String> = HashSet::new();
        let mut episodes_now = 0usize;
        let mut best_line = String::new();
        let mut best_net = f64::MIN;
        let mut errors = 0usize;
        let mut skipped = 0usize;

        for r in &rows {
            let key = format!("{}:{}->{}", r.provider, r.from.id, r.to.id);
            match &r.quote {
                Ok(q) => {
                    let oneway = oneway_net_pct(q.amount_out_usd, q.gas_usd);
                    // 出口込み往復: 復路は最良プロバイダ（同一でも別でも可）
                    let mut rt_best: Option<(f64, &'static str)> = None;
                    for rev_provider in ["relay", "lifi"] {
                        if let Some(&(out_rev, gas_rev)) =
                            index.get(&(r.to.id, r.from.id, rev_provider))
                        {
                            let rt =
                                roundtrip_net_pct(q.amount_out_usd, out_rev, q.gas_usd, gas_rev);
                            if rt_best.map(|(b, _)| rt > b).unwrap_or(true) {
                                rt_best = Some((rt, rev_provider));
                            }
                        }
                    }
                    let (rt_net, rt_via) = match rt_best {
                        Some((v, p)) => (Some(v), p),
                        None => (None, ""),
                    };
                    let above_candidate = rt_net.map(|n| n >= candidate).unwrap_or(false);
                    let above_threshold = rt_net.map(|n| n >= threshold).unwrap_or(false);
                    let episode_first =
                        is_episode_first(above_threshold, above_prev.contains(&key));
                    if above_threshold {
                        above_now.insert(key.clone());
                    }
                    if episode_first {
                        episodes_now += 1;
                    }
                    if let Some(n) = rt_net {
                        if n > best_net {
                            best_net = n;
                            best_line = format!(
                                "top {key} roundtrip {:+.3}% (via {rt_via}) \
                                 canon_gap {:+.3}% oneway {:+.3}%",
                                n,
                                canon_gap_pct(q.amount_out_usd),
                                oneway
                            );
                        }
                        if n > best_roundtrip {
                            best_roundtrip = n;
                        }
                    }
                    // 公式出口込み net は Ethereum→非対称L2 の入口行のみ
                    // （出口が公式 par で Ethereum に戻る形。Base 入口は対象外）
                    let canon_exit = if r.from.id == "ethereum" && r.to.id != "ethereum" {
                        Some(canon_exit_net_pct(q.amount_out_usd, q.gas_usd, claim_gas))
                    } else {
                        None
                    };
                    let fmt = |v: Option<f64>, prec: usize| match v {
                        Some(x) => format!("{x:.prec$}"),
                        None => String::new(),
                    };
                    let _ = writeln!(
                        file,
                        "{ts},{},{},{},{},{},{:.2},{:.6},{:.4},{:.4},{:.4},{},{:.2},{:.4},{},{:.1},{},{},{},{},{},{},",
                        r.provider,
                        q.tool.replace(',', ";"),
                        SOURCE_TYPE,
                        r.from.id,
                        r.to.id,
                        TRADE_USD,
                        q.amount_out_usd,
                        raw_spread_pct(q.amount_out_usd),
                        oneway,
                        q.gas_usd,
                        fmt(q.fill_time_sec, 0),
                        TRADE_USD,
                        canon_gap_pct(q.amount_out_usd),
                        if canon_direct(r.from, r.to) { 1 } else { 0 },
                        canon_delay_h(r.from, r.to),
                        fmt(canon_exit, 4),
                        fmt(rt_net, 4),
                        rt_via,
                        if above_candidate { 1 } else { 0 },
                        if above_threshold { 1 } else { 0 },
                        if episode_first { 1 } else { 0 }
                    );
                }
                Err(e) => {
                    if e.starts_with("skipped:") {
                        skipped += 1;
                    } else {
                        errors += 1;
                    }
                    // 失敗を空欄でなく error 列に残す（列数23を保つ:
                    // 数値列は空欄、canon 参照列とフラグは実値を入れる）
                    let _ = writeln!(
                        file,
                        "{ts},{},,{},{},{},{:.2},,,,,,{:.2},,{},{:.1},,,,0,0,0,{}",
                        r.provider,
                        SOURCE_TYPE,
                        r.from.id,
                        r.to.id,
                        TRADE_USD,
                        TRADE_USD,
                        if canon_direct(r.from, r.to) { 1 } else { 0 },
                        canon_delay_h(r.from, r.to),
                        e.replace(',', ";")
                    );
                }
            }
        }

        above_prev = above_now;
        total_rows += rows.len();
        total_errors += errors;
        total_skipped += skipped;
        total_episodes += episodes_now;
        println!(
            "[{round}/{rounds}] ts={ts} 閾値超え{}件 episode開始{}件 errors={errors} \
             skipped={skipped} | 累計 rows={total_rows} errors={total_errors} \
             skipped={total_skipped} ({:.1}%) 欠測{:.1}% episodes={total_episodes} \
             best_roundtrip={} | {}",
            above_prev.len(),
            episodes_now,
            if total_rows > 0 {
                total_skipped as f64 / total_rows as f64 * 100.0
            } else {
                0.0
            },
            missing_ratio(total_errors, total_skipped, total_rows) * 100.0,
            if best_roundtrip == f64::MIN {
                "n/a".to_string()
            } else {
                format!("{best_roundtrip:+.3}%")
            },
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
    println!(
        "done rows={total_rows} errors={total_errors} skipped={total_skipped} \
         episodes={total_episodes} -> {path}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canon_gap_and_roundtrip_net() {
        // 2026-12-20 実測: Soneium->Base Relay 着金 64.849376 は par 比 +0.232% の目減り
        assert!((canon_gap_pct(64.849376) - 0.2317).abs() < 0.001);
        // 入口 Base->Soneium 64.971843 の canon_gap は +0.043%
        assert!((canon_gap_pct(64.971843) - 0.0433).abs() < 0.001);
        // 出口込み往復（入口 64.971843 / 出口 64.849376 / ガス計 $0.002427）は約 -0.278%
        let rt = roundtrip_net_pct(64.971843, 64.849376, 0.000762, 0.001665);
        assert!((rt - (-0.2782)).abs() < 0.001, "rt={rt}");
        // 合格水準の例: 入口 65.20 / 出口 65.05 / ガス計 $0.02 で +0.35% 超
        assert!(roundtrip_net_pct(65.20, 65.05, 0.01, 0.01) >= DEFAULT_THRESHOLD_PCT);
        // 平常時（両方向とも目減り）はマイナス
        assert!(roundtrip_net_pct(64.99, 64.99, 0.01, 0.01) < 0.0);
    }

    #[test]
    fn canon_exit_net_uses_par_and_claim_gas() {
        // 入口着金 64.971843・入口ガス $0.012041・claim $0.05: 約 -0.139%
        let n = canon_exit_net_pct(64.971843, 0.012041, 0.05);
        assert!((n - (-0.1388)).abs() < 0.001, "n={n}");
        // claim ガスを増やすとその分だけ悪化する
        assert!(canon_exit_net_pct(64.971843, 0.012041, 0.50) < n);
    }

    #[test]
    fn episode_first_counts_starts_not_rows() {
        assert!(is_episode_first(true, false));
        assert!(!is_episode_first(true, true)); // 連続行は同一エピソード
        assert!(!is_episode_first(false, false));
        assert!(!is_episode_first(false, true));
    }

    #[test]
    fn missing_and_skipped_ratios_are_separate() {
        // error 10 + skipped 30 / 100行: 欠測40%、skipped単独30%
        assert!((missing_ratio(10, 30, 100) - 0.40).abs() < 1e-9);
        assert_eq!(missing_ratio(0, 0, 0), 0.0);
    }

    #[test]
    fn parse_relay_sample() {
        // 2026-12-20 実測レスポンス（Soneium->Base）の抜粋
        let body: Value = serde_json::json!({
            "details": {
                "currencyOut": {"amountFormatted": "64.849376"},
                "timeEstimate": 1
            },
            "fees": {"gas": {"amountUsd": "0.001665"}}
        });
        let q = parse_relay(&body).unwrap();
        assert!((q.amount_out_usd - 64.849376).abs() < 1e-9);
        assert!((q.gas_usd - 0.001665).abs() < 1e-9);
        assert_eq!(q.tool, "relay");
    }

    #[test]
    fn parse_lifi_sample() {
        // 2026-12-20 実測レスポンス（Base->Soneium）の抜粋。
        // feeCosts（LI.FI 固定0.25%等）は着金額に控除済みで gas に足さない
        let body: Value = serde_json::json!({
            "tool": "relaydepository",
            "estimate": {
                "toAmount": "64809360",
                "executionDuration": 2,
                "gasCosts": [{"amountUSD": "0.0043"}],
                "feeCosts": [{"amountUSD": "0.1621", "included": true}]
            }
        });
        let q = parse_lifi(&body).unwrap();
        assert!((q.amount_out_usd - 64.809360).abs() < 1e-9);
        assert!((q.gas_usd - 0.0043).abs() < 1e-9);
        assert_eq!(q.tool, "relaydepository");
        assert_eq!(q.fill_time_sec, Some(2.0));
    }

    #[test]
    fn unsupported_is_classified_as_skipped_not_error() {
        // Relay Abstract 実測応答と LI.FI Abstract 実測応答
        assert!(is_unsupported(
            "http 400 Bad Request: {\"message\":\"Unsupported chain\",\"errorCode\":\"UNSUPPORTED_CHAIN\"}"
        ));
        assert!(is_unsupported(
            "http 400 Bad Request: {\"message\":\"/toChain must be equal to one of the allowed values\"}"
        ));
        // 429 / 403 は未対応ではない（error として残す）
        assert!(!is_unsupported("http 429 Too Many Requests"));
        assert!(!is_unsupported("http 403 Forbidden"));
    }

    #[test]
    fn circuit_trips_and_probes() {
        let mut c = RouteCircuit::default();
        c.record(1, true, 3, 30);
        c.record(2, true, 3, 30);
        assert!(!c.should_skip(3));
        c.record(3, true, 3, 30);
        assert!(c.should_skip(4));
        assert!(c.should_skip(32));
        assert!(!c.should_skip(33));
        // プローブで再び429なら即再停止、成功で通常復帰
        c.record(33, true, 3, 30);
        assert!(c.should_skip(34));
        c.record(63, false, 3, 30);
        assert!(!c.should_skip(64));
        assert!(is_http_429("http 429 Too Many Requests"));
        assert!(!is_http_429("http 403 Forbidden"));
    }

    #[test]
    fn csv_header_has_23_columns_and_market_ref() {
        assert_eq!(CSV_HEADER.split(',').count(), 23);
        assert!(CSV_HEADER.contains("source_type"));
        assert!(CSV_HEADER.contains("canon_gap_pct"));
        assert!(CSV_HEADER.contains("episode_first"));
        assert_eq!(SOURCE_TYPE, "market_ref");
        // エラー行フォーマットの列数も23
        let row = format!(
            "{},{},,{},{},{},{:.2},,,,,,{:.2},,{},{:.1},,,,0,0,0,{}",
            123,
            "relay",
            SOURCE_TYPE,
            "abstract",
            "ethereum",
            TRADE_USD,
            TRADE_USD,
            1,
            24.0,
            "skipped: unsupported"
        );
        assert_eq!(row.split(',').count(), 23, "row={row}");
    }

    #[test]
    fn canon_direct_and_delay_shape() {
        // 公式ブリッジは Ethereum ⇔ 非対称L2 のみ直接。Base 経由は参照扱い
        assert!(canon_direct(&ETHEREUM, &SONEIUM));
        assert!(canon_direct(&ABSTRACT, &ETHEREUM));
        assert!(!canon_direct(&BASE, &SONEIUM));
        assert!(!canon_direct(&SONEIUM, &BASE));
        // 遅延は出口方向のみ: Soneium 約7日=168h、Abstract 最大約24h、入口は0
        assert_eq!(canon_delay_h(&SONEIUM, &ETHEREUM), 168.0);
        assert_eq!(canon_delay_h(&ABSTRACT, &ETHEREUM), 24.0);
        assert_eq!(canon_delay_h(&ETHEREUM, &SONEIUM), 0.0);
        assert_eq!(canon_delay_h(&SONEIUM, &BASE), 0.0);
    }
}
