// 実験002: CEX間スポット価格差モニター（GMOコイン ↔ bitbank、BTC/JPY）
// 両取引所の公開API（鍵なし）で板を取り、「見えた差」ではなく「取れる分」を測る:
//   - 板を ¥10,000 / ¥100,000 分食ったときの実効価格（VWAP）で方向別の差を計算
//   - 手数料（taker: bitbank 0.10% / GMO 0.05%、2026-12-16確認）を引いた net を記録
//   - net がプラスの回だけ 2秒後・10秒後に再取得し、差が残っているか（持続率）を記録
// 板価格は約定ではない。読み取り専用・dry-run。鍵・発注コードなし。
// 使い方: cargo run（ROUNDS / INTERVAL_SEC は環境変数で変更可。既定 3600回 × 5秒 ≒ 5時間）
//         動作確認だけなら ROUNDS=3 cargo run
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---- 定数（取引所固有の値はここと取得層に閉じ込める）----
const BITBANK_DEPTH_URL: &str = "https://public.bitbank.cc/btc_jpy/depth";
const GMO_ORDERBOOKS_URL: &str = "https://api.coin.z.com/public/v1/orderbooks?symbol=BTC";
// taker手数料（成行どうしの前提）。改定されたらここだけ直す
const BITBANK_TAKER_FEE: f64 = 0.0010; // 0.10%
const GMO_TAKER_FEE: f64 = 0.0005; // 0.05%
const SIZES_JPY: [f64; 2] = [10_000.0, 100_000.0]; // 板厚を見るサイズ（panel追加項目）

const CSV_HEADER: &str = "timestamp,bitbank_bid,bitbank_ask,gmo_bid,gmo_ask,direction,\
gross_gap_pct_10k,net_gap_pct_10k,net_jpy_10k,net_gap_pct_100k,\
persist_2s_net_pct,persist_10s_net_pct,error";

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

// 板1枚分: (価格, 数量BTC) の並び。asks は安い順、bids は高い順に並んでいる前提
#[derive(Clone, Default)]
struct Book {
    asks: Vec<(f64, f64)>,
    bids: Vec<(f64, f64)>,
}

impl Book {
    fn best_ask(&self) -> Option<f64> {
        self.asks.first().map(|l| l.0)
    }
    fn best_bid(&self) -> Option<f64> {
        self.bids.first().map(|l| l.0)
    }
    // ¥amount 分を成行で買ったときの実効価格（asksを安い順に食うVWAP）
    fn buy_vwap(&self, amount_jpy: f64) -> Option<f64> {
        vwap_for_jpy(&self.asks, amount_jpy)
    }
    // ¥amount 相当を成行で売ったときの実効価格（bidsを高い順に食うVWAP）
    fn sell_vwap(&self, amount_jpy: f64) -> Option<f64> {
        vwap_for_jpy(&self.bids, amount_jpy)
    }
}

fn vwap_for_jpy(levels: &[(f64, f64)], amount_jpy: f64) -> Option<f64> {
    let mut remaining = amount_jpy;
    let mut btc_total = 0.0;
    for &(price, size_btc) in levels {
        if price <= 0.0 || size_btc <= 0.0 {
            continue;
        }
        let level_jpy = price * size_btc;
        let take_jpy = remaining.min(level_jpy);
        btc_total += take_jpy / price;
        remaining -= take_jpy;
        if remaining <= 0.0 {
            break;
        }
    }
    if remaining > 0.0 || btc_total <= 0.0 {
        return None; // 板が薄くてこのサイズは食えない
    }
    Some(amount_jpy / btc_total)
}

// 方向1つ分の評価: buy側で買って sell側で売る
struct DirectionEval {
    name: &'static str,
    gross_pct: f64, // 手数料前（¥10k VWAPどうし）
    net_pct: [f64; 2], // 手数料後（¥10k, ¥100k）
}

fn eval_direction(
    name: &'static str,
    buy: &Book,
    buy_fee: f64,
    sell: &Book,
    sell_fee: f64,
) -> Option<DirectionEval> {
    let mut net_pct = [f64::NAN; 2];
    let mut gross_pct = f64::NAN;
    for (i, &size) in SIZES_JPY.iter().enumerate() {
        let buy_price = buy.buy_vwap(size)?;
        let sell_price = sell.sell_vwap(size)?;
        if i == 0 {
            gross_pct = (sell_price / buy_price - 1.0) * 100.0;
        }
        // 実効: 買いは手数料分だけ高く、売りは手数料分だけ安くなる
        net_pct[i] = (sell_price * (1.0 - sell_fee) / (buy_price * (1.0 + buy_fee)) - 1.0) * 100.0;
    }
    Some(DirectionEval {
        name,
        gross_pct,
        net_pct,
    })
}

// 両方向を評価し、¥10k net が大きい方を返す
fn best_direction(bitbank: &Book, gmo: &Book) -> Option<DirectionEval> {
    let a = eval_direction("buy_bitbank_sell_gmo", bitbank, BITBANK_TAKER_FEE, gmo, GMO_TAKER_FEE);
    let b = eval_direction("buy_gmo_sell_bitbank", gmo, GMO_TAKER_FEE, bitbank, BITBANK_TAKER_FEE);
    match (a, b) {
        (Some(a), Some(b)) => Some(if a.net_pct[0] >= b.net_pct[0] { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

// ---- 取得層（公開API・鍵なし。失敗したら Err を返してその回は空欄記録）----
async fn fetch_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let resp = client
        .get(url)
        .header("User-Agent", "cex-gap/0.1 (dry-run monitor)")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let text = resp.text().await.map_err(|e| e.to_string())?;
    serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())
}

fn parse_f64(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

// bitbank: {"success":1,"data":{"asks":[["価格","数量"],...],"bids":[...]}}
async fn fetch_bitbank(client: &reqwest::Client) -> Result<Book, String> {
    let v = fetch_json(client, BITBANK_DEPTH_URL).await?;
    let data = v.get("data").ok_or("bitbank: dataなし")?;
    let parse_side = |key: &str| -> Vec<(f64, f64)> {
        data.get(key)
            .and_then(|s| s.as_array())
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(|l| {
                        let arr = l.as_array()?;
                        Some((parse_f64(arr.first()?)?, parse_f64(arr.get(1)?)?))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let book = Book {
        asks: parse_side("asks"),
        bids: parse_side("bids"),
    };
    if book.asks.is_empty() || book.bids.is_empty() {
        return Err("bitbank: 板が空".to_string());
    }
    Ok(book)
}

// GMO: {"status":0,"data":{"asks":[{"price":"...","size":"..."},...],"bids":[...]}}
async fn fetch_gmo(client: &reqwest::Client) -> Result<Book, String> {
    let v = fetch_json(client, GMO_ORDERBOOKS_URL).await?;
    let data = v.get("data").ok_or("gmo: dataなし")?;
    let parse_side = |key: &str| -> Vec<(f64, f64)> {
        data.get(key)
            .and_then(|s| s.as_array())
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(|l| {
                        Some((parse_f64(l.get("price")?)?, parse_f64(l.get("size")?)?))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let book = Book {
        asks: parse_side("asks"),
        bids: parse_side("bids"),
    };
    if book.asks.is_empty() || book.bids.is_empty() {
        return Err("gmo: 板が空".to_string());
    }
    Ok(book)
}

async fn fetch_both(client: &reqwest::Client) -> Result<(Book, Book), String> {
    // 2つの板はできるだけ同時刻に取りたいので並行取得
    let (bb, gmo) = tokio::join!(fetch_bitbank(client), fetch_gmo(client));
    Ok((bb?, gmo?))
}

fn fmt_opt(v: Option<f64>, digits: usize) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.*}", digits, x),
        _ => String::new(),
    }
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 3600);
    let interval_sec = env_u64("INTERVAL_SEC", 5);
    let client = reqwest::Client::new();

    // 出力は実行ごとに分ける（data/run-<起動時刻>.csv）。他実験と同じ競合回避の形
    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("CSVを開けない");
    if file.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
        writeln!(file, "{}", CSV_HEADER).expect("ヘッダー書き込み失敗");
    }
    println!(
        "exp-002 開始: {}回 × {}秒間隔 → {}（Ctrl+Cで止めてもCSVは残る）",
        rounds, interval_sec, path
    );

    let mut net_positive = 0u64;
    let mut measured = 0u64;

    for round in 1..=rounds {
        let ts = now_unix();
        match fetch_both(&client).await {
            Ok((bitbank, gmo)) => {
                let best = best_direction(&bitbank, &gmo);
                let (direction, gross, net10k, net100k) = match &best {
                    Some(d) => (d.name, Some(d.gross_pct), Some(d.net_pct[0]), Some(d.net_pct[1])),
                    None => ("", None, None, None),
                };
                measured += 1;

                // netプラスなら持続率チェック: 2秒後・10秒後に同じ方向のnetを再測
                let (mut persist_2s, mut persist_10s) = (None, None);
                if let Some(d) = &best {
                    if d.net_pct[0] > 0.0 {
                        net_positive += 1;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        if let Ok((bb2, gmo2)) = fetch_both(&client).await {
                            persist_2s = same_direction_net(d.name, &bb2, &gmo2);
                        }
                        tokio::time::sleep(Duration::from_secs(8)).await;
                        if let Ok((bb3, gmo3)) = fetch_both(&client).await {
                            persist_10s = same_direction_net(d.name, &bb3, &gmo3);
                        }
                    }
                }

                let net_jpy_10k = net10k.map(|p| SIZES_JPY[0] * p / 100.0);
                writeln!(
                    file,
                    "{},{},{},{},{},{},{},{},{},{},{},{},",
                    ts,
                    fmt_opt(bitbank.best_bid(), 0),
                    fmt_opt(bitbank.best_ask(), 0),
                    fmt_opt(gmo.best_bid(), 0),
                    fmt_opt(gmo.best_ask(), 0),
                    direction,
                    fmt_opt(gross, 4),
                    fmt_opt(net10k, 4),
                    fmt_opt(net_jpy_10k, 2),
                    fmt_opt(net100k, 4),
                    fmt_opt(persist_2s, 4),
                    fmt_opt(persist_10s, 4),
                )
                .expect("CSV書き込み失敗");
                let _ = file.flush();
                println!(
                    "[{}/{}] net10k={} direction={} (netプラス {}/{})",
                    round,
                    rounds,
                    fmt_opt(net10k, 4),
                    direction,
                    net_positive,
                    measured
                );
            }
            Err(e) => {
                // 失敗した回も記録に残す（「取れなかった記録」も資産）
                let msg = e.replace(',', ";");
                writeln!(file, "{},,,,,,,,,,,{}", ts, msg).expect("CSV書き込み失敗");
                let _ = file.flush();
                println!("[{}/{}] 取得失敗: {}", round, rounds, e);
            }
        }
        if round < rounds {
            tokio::time::sleep(Duration::from_secs(interval_sec)).await;
        }
    }
    println!(
        "完了: 測定{}回中 netプラス{}回 → {}",
        measured, net_positive, path
    );
}

// 持続率チェック用: t0と同じ方向の ¥10k net だけを返す
fn same_direction_net(direction: &str, bitbank: &Book, gmo: &Book) -> Option<f64> {
    let d = if direction == "buy_bitbank_sell_gmo" {
        eval_direction("buy_bitbank_sell_gmo", bitbank, BITBANK_TAKER_FEE, gmo, GMO_TAKER_FEE)
    } else {
        eval_direction("buy_gmo_sell_bitbank", gmo, GMO_TAKER_FEE, bitbank, BITBANK_TAKER_FEE)
    }?;
    Some(d.net_pct[0])
}
