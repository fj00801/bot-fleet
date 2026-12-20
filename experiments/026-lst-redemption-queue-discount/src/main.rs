// 実験026: Solana LST 償還キュー割引（型④ 時間・キュー遅延）
// DEX で割安に買った LST を、即時売却ではなく償還キュー（unstake、
// epoch 待ち）で原資産に戻す想定の net を測る。キュー待ちが「時間の
// ブリッジ」として割引を残す、という型④の仮説。誰が損をするか:
// 今すぐ SOL が欲しくて epoch 待ちできない売り手。
//   raw_spread_pct    = 参照レート比の割安度（コスト控除前、併記義務）
//   roundtrip_net_pct = 償還想定 net（判定値）
//                     = raw 相当の得 − unstake手数料前提 − キュー拘束コスト
//                       − ガス前提
//   exit_sellback_net_pct = 即時売り戻し quote の net（出口の床。参考）
// 参照レートは DefiLlama coins の市場価格比であり償還レートそのもの
// ではない（exp-011 と同じ留保）。source_type=aggregator_best
// （Jupiter 最良 quote）+ 市場参照のため、合格しても仮昇格で、
// 実際の unstake レート・手数料・待ち日数の裏取り再測が要る。
// EVM LST は $65 規模では mainnet 償還ガスが net を支配するため v1 対象外。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run --release（既定 2880回 × 300秒 = 10日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_QUOTE_URL: &str = "https://lite-api.jup.ag/swap/v1/quote";
const LLAMA_COINS: &str = "https://coins.llama.fi/prices/current";
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
const TRADE_USD: f64 = 65.0;
const DEFAULT_THRESHOLD_PCT: f64 = 0.20; // 合格の形: 償還想定 net +0.20%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.10;
const DEFAULT_QUEUE_DAYS: f64 = 3.0; // epoch 待ち前提（実測でなく前提、warn 明記）
const DEFAULT_QUEUE_APR_PCT: f64 = 5.0; // 拘束中の機会コスト年率前提
const DEFAULT_UNSTAKE_FEE_PCT: f64 = 0.10; // unstake 手数料前提（要裏取り）
const DEFAULT_GAS_PCT: f64 = 0.02; // 買い+償還請求のガス前提（$65想定）
const EPISODE_GAP_SEC: u64 = 3600; // 同一対象の再発を別エピソードとする最小の途切れ

const CSV_HEADER: &str = "timestamp,target,mint,sol_usd,ref_rate_sol,buy_rate_sol,\
lst_amount,start_sol,raw_spread_pct,unstake_fee_pct,queue_days,queue_cost_pct,\
gas_pct,roundtrip_net_pct,exit_sellback_net_pct,candidate,qualified,is_episode,\
episode_id,source_type,error,warn";

// mint は exp-018 で DefiLlama yields により確認済みの6 LST
const TARGETS: &[(&str, &str)] = &[
    ("jitoSOL", "J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn"),
    ("mSOL", "mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So"),
    ("bSOL", "bSo13r4TkiE4KumL71LsHTPpL2euBYLFx6h9HP3piy1"),
    ("INF", "5oVNBeEEQvYi1cX3ir8Dx5n1P7pdxydbGF2X4TxVusJm"),
    ("JupSOL", "jupSoLaHXQiZZTSfEWMTRRgpnyFm8f6sZdosWBjx93v"),
    ("dSOL", "Dso1bDeDjCQxTrWHqUUi63oBvV7Mdm6WaobLbQ7gnPQ"),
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

/// raw_spread: 参照レート比で買いが何%割安か（正 = 割引）
fn raw_spread_pct(ref_rate: f64, buy_rate: f64) -> f64 {
    (ref_rate - buy_rate) / ref_rate * 100.0
}
/// キュー拘束コスト: 年率前提 × 待ち日数 / 365
fn queue_cost_pct(queue_days: f64, apr_pct: f64) -> f64 {
    apr_pct * queue_days / 365.0
}
/// 償還想定 net（判定値）。lst を参照レートで償還できた場合の得から
/// unstake手数料・キュー拘束・ガス前提を引く。
fn redemption_net_pct(
    start_sol: f64,
    lst_amount: f64,
    ref_rate: f64,
    unstake_fee_pct: f64,
    queue_cost_pct: f64,
    gas_pct: f64,
) -> f64 {
    (lst_amount * ref_rate / start_sol - 1.0) * 100.0 - unstake_fee_pct - queue_cost_pct - gas_pct
}
/// 即時売り戻し net（出口の床、参考値）
fn sellback_net_pct(start_sol: f64, back_sol: f64, gas_pct: f64) -> f64 {
    (back_sol / start_sol - 1.0) * 100.0 - gas_pct
}

/// エピソード追跡: 同一キーで qualified が EPISODE_GAP_SEC 超途切れて
/// 再発したら別エピソード。行数でなくエピソード数で数える。
#[derive(Default)]
struct Episodes {
    active: HashMap<String, (u64, u64)>, // key -> (episode_id, last_qualified_ts)
    next_id: u64,
}
impl Episodes {
    fn update(&mut self, key: &str, qualified: bool, ts: u64) -> (bool, Option<u64>) {
        if !qualified {
            return (false, None);
        }
        if let Some(&(id, last)) = self.active.get(key) {
            if ts.saturating_sub(last) <= EPISODE_GAP_SEC {
                self.active.insert(key.to_string(), (id, ts));
                return (false, Some(id));
            }
        }
        self.next_id += 1;
        let id = self.next_id;
        self.active.insert(key.to_string(), (id, ts));
        (true, Some(id))
    }
}

/// 429 サーキットブレーカー（exp-011 形式）。連続429で対象を一時停止し、
/// 停止中の行は error 列に skipped: と明記して実エラーと分けて数える。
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
    // 403/429 は再試行せず即記録（exp-010 の教訓）。他は最大3回。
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
    let mut keys = vec!["coingecko:solana".to_string()];
    for (_, mint) in TARGETS {
        keys.push(format!("solana:{mint}"));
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

/// Jupiter 最良 quote。戻り値は outAmount（最小単位、SOL/LST とも9桁前提）。
fn parse_jup_quote(body: &Value) -> Result<u64, String> {
    body["outAmount"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .filter(|&x: &u64| x > 0)
        .ok_or_else(|| {
            body["error"]
                .as_str()
                .unwrap_or("outAmount missing")
                .to_string()
        })
}

async fn fetch_quote(
    client: &reqwest::Client,
    input: &str,
    output: &str,
    amount: u64,
) -> Result<u64, String> {
    let base = env_str("JUP_QUOTE_URL", DEFAULT_QUOTE_URL);
    let url =
        format!("{base}?inputMint={input}&outputMint={output}&amount={amount}&slippageBps=50");
    let body = get_json(client, &url).await?;
    parse_jup_quote(&body)
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 2880); // 10日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let queue_days = env_f64("QUEUE_DAYS", DEFAULT_QUEUE_DAYS);
    let queue_apr = env_f64("QUEUE_APR_PCT", DEFAULT_QUEUE_APR_PCT);
    let unstake_fee = env_f64("UNSTAKE_FEE_PCT", DEFAULT_UNSTAKE_FEE_PCT);
    let gas_pct = env_f64("GAS_PCT", DEFAULT_GAS_PCT);
    let quote_interval_ms = env_u64("QUOTE_INTERVAL_MS", 1200);
    let trip = env_u64("JUP_429_TRIP", 3).max(1);
    let cooldown = env_u64("JUP_COOLDOWN_ROUNDS", 6);
    let qcost = queue_cost_pct(queue_days, queue_apr);

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-026 lst-redemption-queue-discount: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% queue_days={queue_days} queue_cost={qcost:.4}% -> {path}"
    );

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("lst-redemption-queue-discount/0.1")
        .build()
        .expect("client");
    let mut episodes = Episodes::default();
    let mut circuits: HashMap<&str, Circuit> = HashMap::new();
    let mut last_sol_usd: Option<f64> = None;

    for round in 1..=rounds {
        let ts = now_unix();
        let (prices, ref_err) = match fetch_ref_prices(&client).await {
            Ok(p) => (p, String::new()),
            Err(e) => (HashMap::new(), format!("ref: {e}")),
        };
        if let Some(p) = prices.get("coingecko:solana") {
            last_sol_usd = Some(*p);
        }
        let sol_usd = prices.get("coingecko:solana").copied().or(last_sol_usd);
        let mut errors = 0usize;
        let mut skipped = 0usize;
        let mut best = String::new();
        let mut best_net = f64::MIN;

        for (name, mint) in TARGETS {
            let warn = "queue_days/unstake_fee assumed; ref is market price not redemption rate";
            let write_row = |file: &mut std::fs::File,
                             sol_usd: Option<f64>,
                             ref_rate: Option<f64>,
                             buy_rate: Option<f64>,
                             lst: Option<f64>,
                             start: Option<f64>,
                             raw: Option<f64>,
                             net: Option<f64>,
                             sellback: Option<f64>,
                             cand: bool,
                             qual: bool,
                             is_ep: bool,
                             ep_id: Option<u64>,
                             error: &str| {
                let _ = writeln!(
                    file,
                    "{ts},{name},{mint},{},{},{},{},{},{},{unstake_fee:.4},{queue_days:.2},\
                     {qcost:.4},{gas_pct:.4},{},{},{},{},{},{},aggregator_best,{},{}",
                    cell(sol_usd, 4),
                    cell(ref_rate, 8),
                    cell(buy_rate, 8),
                    cell(lst, 8),
                    cell(start, 8),
                    cell(raw, 4),
                    cell(net, 4),
                    cell(sellback, 4),
                    cand as u8,
                    qual as u8,
                    is_ep as u8,
                    ep_id.map(|i| i.to_string()).unwrap_or_default(),
                    esc(error),
                    esc(warn),
                );
            };

            let Some(sol_price) = sol_usd else {
                errors += 1;
                write_row(
                    &mut file,
                    None,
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
                    &format!("no sol price yet; {ref_err}"),
                );
                continue;
            };
            let start_sol = TRADE_USD / sol_price;
            let start_lamports = (start_sol * 1e9) as u64;
            let ref_rate = match (
                prices.get(&format!("solana:{mint}")),
                prices.get("coingecko:solana"),
            ) {
                (Some(l), Some(s)) if *s > 0.0 => Some(l / s),
                _ => None,
            };

            let circuit = circuits.entry(name).or_default();
            if circuit.should_skip(round) {
                skipped += 1;
                write_row(
                    &mut file,
                    Some(sol_price),
                    ref_rate,
                    None,
                    None,
                    Some(start_sol),
                    None,
                    None,
                    None,
                    false,
                    false,
                    false,
                    None,
                    &format!(
                        "skipped: jupiter circuit open (429; probe at round {})",
                        circuit.skip_until_round
                    ),
                );
                continue;
            }

            // 買い quote（SOL -> LST）
            let buy = fetch_quote(&client, SOL_MINT, mint, start_lamports).await;
            tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
            let buy_out = match buy {
                Ok(x) => {
                    circuits
                        .entry(name)
                        .or_default()
                        .record(round, false, trip, cooldown);
                    x
                }
                Err(e) => {
                    let c = circuits.entry(name).or_default();
                    c.record(round, is_429(&e), trip, cooldown);
                    errors += 1;
                    write_row(
                        &mut file,
                        Some(sol_price),
                        ref_rate,
                        None,
                        None,
                        Some(start_sol),
                        None,
                        None,
                        None,
                        false,
                        false,
                        false,
                        None,
                        &format!("buy quote: {e}"),
                    );
                    continue;
                }
            };
            let lst_amount = buy_out as f64 / 1e9;
            let buy_rate = start_sol / lst_amount;

            // 即時売り戻し quote（出口の床）。失敗しても償還 net は残し warn 側へ
            let sell = fetch_quote(&client, mint, SOL_MINT, buy_out).await;
            tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
            let (sellback_net, sell_err) = match sell {
                Ok(back) => (
                    Some(sellback_net_pct(start_sol, back as f64 / 1e9, gas_pct)),
                    String::new(),
                ),
                Err(e) => {
                    circuits
                        .entry(name)
                        .or_default()
                        .record(round, is_429(&e), trip, cooldown);
                    (None, format!("sellback quote: {e}"))
                }
            };

            let (raw, net) = match ref_rate {
                Some(r) => (
                    Some(raw_spread_pct(r, buy_rate)),
                    Some(redemption_net_pct(
                        start_sol,
                        lst_amount,
                        r,
                        unstake_fee,
                        qcost,
                        gas_pct,
                    )),
                ),
                None => (None, None),
            };
            let error = if net.is_none() {
                errors += 1;
                format!("ref rate missing; {ref_err}")
            } else if !sell_err.is_empty() {
                sell_err
            } else {
                String::new()
            };
            let cand = net.map(|n| n >= candidate_pct).unwrap_or(false);
            let qual = net.map(|n| n >= threshold).unwrap_or(false);
            let (is_ep, ep_id) = episodes.update(name, qual, ts);
            if let Some(n) = net {
                if n > best_net {
                    best_net = n;
                    best = format!("{name} net={n:.4}% raw={:.4}%", raw.unwrap_or(f64::NAN));
                }
            }
            write_row(
                &mut file,
                Some(sol_price),
                ref_rate,
                Some(buy_rate),
                Some(lst_amount),
                Some(start_sol),
                raw,
                net,
                sellback_net,
                cand,
                qual,
                is_ep,
                ep_id,
                &error,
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
    fn raw_and_redemption_net() {
        // 参照レート 1.10 SOL、買い実効 1.089 SOL（1%割安）
        assert!((raw_spread_pct(1.10, 1.089) - 1.0).abs() < 1e-9);
        assert!(raw_spread_pct(1.10, 1.111) < 0.0);
        // キュー拘束: 年5% × 3日 / 365 = 0.0411%
        assert!((queue_cost_pct(3.0, 5.0) - 0.0411).abs() < 0.0001);
        // 開始1.0 SOL で 0.918 LST（実効1.089）、参照1.10で償還想定
        // 得 = 0.918*1.10-1 = +0.98%、手数料0.10+拘束0.041+ガス0.02 を引く
        let n = redemption_net_pct(1.0, 0.918, 1.10, 0.10, queue_cost_pct(3.0, 5.0), 0.02);
        assert!((n - 0.819).abs() < 0.01, "net={n}");
        assert!(n >= DEFAULT_THRESHOLD_PCT);
        // 割引が薄ければ合格帯に届かない
        let thin = redemption_net_pct(1.0, 0.907, 1.10, 0.10, queue_cost_pct(3.0, 5.0), 0.02);
        assert!(thin < DEFAULT_THRESHOLD_PCT);
        // 即時売り戻しは床として負になりうる（出口で消える構造の記録）
        assert!(sellback_net_pct(1.0, 0.998, 0.02) < 0.0);
    }

    #[test]
    fn episodes_count_gap_not_rows() {
        let mut e = Episodes::default();
        let (is1, id1) = e.update("mSOL", true, 10_000);
        assert!(is1);
        // 1時間以内の連続 qualified は同一エピソード
        let (is2, id2) = e.update("mSOL", true, 10_300);
        assert!(!is2 && id1 == id2);
        // 非 qualified 行では数えない
        assert_eq!(e.update("mSOL", false, 10_600), (false, None));
        // 1時間超の途切れ後の再発は別エピソード
        let (is3, id3) = e.update("mSOL", true, 10_300 + 3601);
        assert!(is3 && id3 != id1);
        // 別対象は別エピソード
        assert!(e.update("jitoSOL", true, 10_300).0);
    }

    #[test]
    fn circuit_trips_and_probes() {
        let mut c = Circuit::default();
        c.record(1, true, 3, 6);
        c.record(2, true, 3, 6);
        assert!(!c.should_skip(3));
        c.record(3, true, 3, 6);
        assert!(c.should_skip(4) && c.should_skip(8) && !c.should_skip(9));
        c.record(9, false, 3, 6);
        assert!(!c.should_skip(10));
        assert!(is_429("buy quote: http 429 Too Many Requests"));
        assert!(!is_429("http 403 Forbidden"));
    }

    #[test]
    fn parse_samples() {
        let q: Value = serde_json::json!({"outAmount": "918000000"});
        assert_eq!(parse_jup_quote(&q).unwrap(), 918_000_000);
        let err: Value = serde_json::json!({"error": "NO_ROUTES_FOUND"});
        assert_eq!(parse_jup_quote(&err).err().unwrap(), "NO_ROUTES_FOUND");
        let body: Value = serde_json::json!({"coins": {
            "coingecko:solana": {"price": 59.36},
            "solana:mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So": {"price": 65.0}
        }});
        let p = parse_llama_prices(&body);
        assert_eq!(p["coingecko:solana"], 59.36);
    }

    #[test]
    fn csv_header_has_mandatory_columns() {
        assert_eq!(CSV_HEADER.split(',').count(), 22);
        for col in [
            "raw_spread_pct",
            "roundtrip_net_pct",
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
