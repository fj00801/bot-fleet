// 実験010: ブリッジ遅延・リレイヤー在庫偏りモニター（型④、2026-12-18 panel 新ネタA）
// Across / Relay の見積もりAPI（鍵なし）をポーリングし、L2間 USDC $65 の
// 着金額を全方向で記録する。リレイヤーの在庫が偏ると、片方向の着金額が
// 送金額を超える（>1.0 レート）局面がありうる、という仮説の検証。
//   oneway_net_pct        = (着金額/65 - 1)*100 - 起点ガス%
//   roundtrip_best_net_pct = 往路 quote × 復路 quote（最良プロバイダ）- ガス2tx%
// 教訓（2026-12-16 判定）: 合格の形は quote 差ではなく手数料後往復 net で書く。
// 合格の形: roundtrip net +0.30%以上が3分持続するエピソードが週3回以上。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし（見積もり取得のみ）。
// 2026-12-19 panel 結論: 初夜 Relay 12経路中7経路が全ラウンド429・
// エラー率29.2%（Across は正常、往復net最大 −0.052%・候補0件）。
// 全429経路は初夜CSVが手元になく特定できないため、経路別サーキット
// ブレーカー（連続429で一時停止→定期プローブ）＋Relay 呼び出し間隔延長で
// 実APIエラー率5%未満を目指す。停止中の行は error 列に skipped と明記し、
// 「取得失敗」と「意図的停止」を集計で区別できるようにする。
// 使い方: cargo run --release（ROUNDS / INTERVAL_SEC は環境変数で変更可。
//         既定 20160回 × 60秒 = 14日分。動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ACROSS_BASE: &str = "https://app.across.to/api/suggested-fees";
const RELAY_QUOTE: &str = "https://api.relay.link/quote";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DECIMALS: u32 = 6; // 全対象 USDC 6桁
const DEFAULT_THRESHOLD_PCT: f64 = 0.30; // 合格の形: 往復 net +0.30%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.20; // 候補帯（Fail Fast 判定用）
const PERSIST_SEC: u64 = 180; // 合格の形: 3分持続
                              // Across は起点 tx ガスを見積もりに含めない（relayGasFee は着金額から控除済み）。
                              // 起点ガスは L2 の通常値として仮定し、環境変数で上書き可（DESIGN の留保参照）。
const DEFAULT_ORIGIN_GAS_USD: f64 = 0.01;
// Relay 対策（2026-12-19 panel）: 呼び出し前間隔と経路別サーキットブレーカー。
// env で上書き可: RELAY_INTERVAL_MS / RELAY_429_TRIP / RELAY_COOLDOWN_ROUNDS
const DEFAULT_RELAY_INTERVAL_MS: u64 = 1500; // 旧: 全provider共通300ms
const DEFAULT_RELAY_429_TRIP: u64 = 3; // 連続429この回数で経路を一時停止
const DEFAULT_RELAY_COOLDOWN_ROUNDS: u64 = 30; // 停止ラウンド数（約30分）後に1回プローブ
                                               // Relay quote は user アドレス必須だが見積もりのみで署名・残高は不要（実測確認済み）
const DUMMY_USER: &str = "0x0000000000000000000000000000000000000001";

const CSV_HEADER: &str = "timestamp,provider,from_chain,to_chain,amount_in_usd,\
amount_out_usd,oneway_net_pct,gas_usd,fill_time_sec,roundtrip_best_net_pct,\
roundtrip_via,above_candidate,qualified_persist,error";

struct Chain {
    id: &'static str,
    chain_id: u64,
    usdc: &'static str,
}

// 対象4チェーン（2026-12-18 curl 実測: Across / Relay とも全方向 quote 可）
const CHAINS: &[Chain] = &[
    Chain {
        id: "base",
        chain_id: 8453,
        usdc: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
    },
    Chain {
        id: "arbitrum",
        chain_id: 42161,
        usdc: "0xaf88d065e77c8cC2239327C5EDb3A432268e5831",
    },
    Chain {
        id: "optimism",
        chain_id: 10,
        usdc: "0x0b2C639c533813f4Aa9D7837CAf62653d097Ff85",
    },
    Chain {
        id: "unichain",
        chain_id: 130,
        usdc: "0x078d782b760474a361dda0af3839290b0ef57ad6",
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

/// 往復 net%: 往路・復路とも $65 quote の着金額比を掛け、ガス2tx分を引く
fn roundtrip_net_pct(out_fwd: f64, out_rev: f64, gas_fwd: f64, gas_rev: f64) -> f64 {
    ((out_fwd / TRADE_USD) * (out_rev / TRADE_USD) - 1.0) * 100.0
        - (gas_fwd + gas_rev) / TRADE_USD * 100.0
}

/// 合格判定: 往復 net が閾値以上で PERSIST_SEC 以上続いているか
fn is_qualified(net_pct: f64, threshold: f64, since: Option<u64>, now: u64) -> bool {
    net_pct >= threshold
        && since
            .map(|s| now.saturating_sub(s) >= PERSIST_SEC)
            .unwrap_or(false)
}

/// 経路別サーキットブレーカー（Relay 429 対策）。
/// 連続429が trip 回に達した経路は cooldown ラウンド停止し、その後
/// 1回だけプローブする。プローブ成功で通常復帰、再び429なら再停止。
/// 全429経路を叩き続けず、正常経路（Across 含む）の測定は止めないための仕組み。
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
        "exp-010 bridge-delay: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% candidate={candidate}% trade=${TRADE_USD} \
         relay_interval={relay_interval_ms}ms relay_429_trip={relay_429_trip} \
         relay_cooldown={relay_cooldown}rounds -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("bridge-delay/0.1")
        .build()
        .expect("client");

    // 持続追跡: "provider:from->to" -> 往復 net が閾値超えを続けている開始時刻
    let mut above_since: HashMap<String, u64> = HashMap::new();
    // Relay 経路別サーキットブレーカー: "from->to" -> 状態（Across には適用しない）
    let mut relay_circuits: HashMap<String, RouteCircuit> = HashMap::new();

    for round in 1..=rounds {
        let ts = now_unix();

        // 全方向 × 2プロバイダの quote を先に集める（往復計算に復路が要る）
        let mut rows: Vec<Row> = Vec::new();
        for from in CHAINS {
            for to in CHAINS {
                if from.chain_id == to.chain_id {
                    continue;
                }
                for provider in ["across", "relay"] {
                    let quote = if provider == "across" {
                        // Across は初夜正常。従来どおり300ms間隔で壊さない
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        fetch_across(&client, from, to, origin_gas).await
                    } else {
                        let route = format!("{}->{}", from.id, to.id);
                        let circuit = relay_circuits.entry(route).or_default();
                        if circuit.should_skip(round) {
                            // 意図的停止。APIエラーと区別できるよう skipped と明記する
                            // （集計では実APIエラー率の分母から除き、停止経路数として別掲）
                            Err(format!(
                                "skipped: relay circuit open (429 x{relay_429_trip}; probe at round {})",
                                circuit.skip_until_round
                            ))
                        } else {
                            // Relay は間隔を延長して呼ぶ（初夜429対策）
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
            match &r.quote {
                Ok(q) => {
                    let oneway = oneway_net_pct(q.amount_out_usd, q.gas_usd);
                    // 復路は最良プロバイダ（同一でも別でも可）で往復 net を出す
                    let mut rt_best: Option<(f64, &'static str)> = None;
                    for rev_provider in ["across", "relay"] {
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
                                "top {key} roundtrip {:+.3}% (via {rt_via}) oneway {:+.3}%",
                                n, oneway
                            );
                        }
                    }
                    let fmt = |v: Option<f64>, prec: usize| match v {
                        Some(x) => format!("{x:.prec$}"),
                        None => String::new(),
                    };
                    let _ = writeln!(
                        file,
                        "{ts},{},{},{},{:.2},{:.6},{:.4},{:.4},{},{},{},{},{},",
                        r.provider,
                        r.from.id,
                        r.to.id,
                        TRADE_USD,
                        q.amount_out_usd,
                        oneway,
                        q.gas_usd,
                        fmt(q.fill_time_sec, 0),
                        fmt(rt_net, 4),
                        rt_via,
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
                    // 列数14を保つ: 数値列は空欄、above/qualified は 0）
                    let _ = writeln!(
                        file,
                        "{ts},{},{},{},{:.2},,,,,,,0,0,{}",
                        r.provider,
                        r.from.id,
                        r.to.id,
                        TRADE_USD,
                        e.replace(',', ";")
                    );
                }
            }
        }

        // 持続追跡の更新（合格の形は3分持続）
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
            "[{round}/{rounds}] ts={ts} 閾値超え{}件 3分持続{:?} errors={errors} skipped={skipped} | {}",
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
        // 往路 65.30 / 復路 64.95 / ガス計 $0.02: 往復 約 +0.353%
        let rt = roundtrip_net_pct(65.30, 64.95, 0.01, 0.01);
        assert!((rt - 0.3531).abs() < 0.001, "rt={rt}");
        // 平常時（両方向とも手数料で目減り）はマイナス
        assert!(roundtrip_net_pct(64.99, 64.99, 0.01, 0.01) < 0.0);
    }

    #[test]
    fn qualified_needs_threshold_and_persist() {
        // 閾値超えでも持続不足なら不合格
        assert!(!is_qualified(0.35, 0.30, Some(1000), 1000 + 179));
        // 3分持続で合格
        assert!(is_qualified(0.35, 0.30, Some(1000), 1000 + 180));
        // 持続しても閾値未満は不合格
        assert!(!is_qualified(0.29, 0.30, Some(1000), 1000 + 600));
        // 開始時刻なし（初回検知ラウンド）は不合格
        assert!(!is_qualified(0.35, 0.30, None, 2000));
    }

    #[test]
    fn parse_across_sample() {
        // 2026-12-18 実測レスポンス（Base->Arbitrum）の抜粋
        let body: Value = serde_json::json!({
            "estimatedFillTimeSec": 0,
            "outputAmount": "64988283"
        });
        let q = parse_across(&body, 0.01).unwrap();
        assert!((q.amount_out_usd - 64.988283).abs() < 1e-9);
        assert_eq!(q.gas_usd, 0.01);
        // エラー応答は message を返す
        let err: Value = serde_json::json!({"message": "Unsupported token"});
        assert_eq!(parse_across(&err, 0.01).err().unwrap(), "Unsupported token");
    }

    #[test]
    fn parse_relay_sample() {
        // 2026-12-18 実測レスポンス（Base->Arbitrum）の抜粋
        let body: Value = serde_json::json!({
            "details": {
                "currencyOut": {"amountFormatted": "64.971777"},
                "timeEstimate": 1
            },
            "fees": {"gas": {"amountUsd": "0.000738"}}
        });
        let q = parse_relay(&body).unwrap();
        assert!((q.amount_out_usd - 64.971777).abs() < 1e-9);
        assert!((q.gas_usd - 0.000738).abs() < 1e-9);
        assert_eq!(q.fill_time_sec, Some(1.0));
    }

    #[test]
    fn relay_circuit_trips_and_probes() {
        let mut c = RouteCircuit::default();
        // 連続2回までは停止しない
        c.record(1, true, 3, 30);
        c.record(2, true, 3, 30);
        assert!(!c.should_skip(3));
        // 3回目で停止し、round 33 未満はスキップ、33 でプローブ
        c.record(3, true, 3, 30);
        assert!(c.should_skip(4));
        assert!(c.should_skip(32));
        assert!(!c.should_skip(33));
        // プローブで再び429なら即再停止
        c.record(33, true, 3, 30);
        assert!(c.should_skip(34));
        assert!(!c.should_skip(63));
        // プローブ成功で通常復帰し、連続カウントもリセット
        c.record(63, false, 3, 30);
        assert!(!c.should_skip(64));
        c.record(64, true, 3, 30);
        assert!(!c.should_skip(65));
    }

    #[test]
    fn relay_circuit_ignores_non_429() {
        let mut c = RouteCircuit::default();
        c.record(1, true, 3, 30);
        c.record(2, true, 3, 30);
        // 429 以外（成功・他エラー）で連続カウントが切れる
        c.record(3, false, 3, 30);
        c.record(4, true, 3, 30);
        c.record(5, true, 3, 30);
        assert!(!c.should_skip(6));
        assert!(is_http_429("http 429 Too Many Requests"));
        assert!(!is_http_429("http 403 Forbidden"));
    }

    #[test]
    fn csv_header_has_14_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 14);
        // エラー行フォーマットの列数も14（数値列空欄・above/qualified=0）
        let row = format!(
            "{},{},{},{},{:.2},,,,,,,0,0,{}",
            123, "across", "base", "arbitrum", TRADE_USD, "http 429"
        );
        assert_eq!(row.split(',').count(), 14, "row={row}");
    }
}
