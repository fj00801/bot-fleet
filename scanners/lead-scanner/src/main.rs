// lead-scanner: ネタ流入の自動供給源（crypto-idea-panel 改善A、2026-12-10 採用）
// GeckoTerminal 無料 API で solana / base / arbitrum の新規プールを1日1回巡回し、
// フィルターを通った候補を digests/YYYY-MM-DD.md に表で出す。
// 土曜バッチで FJ とむぎがこのダイジェストを見て、パネルに諮る候補を選ぶ。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run（DIGEST_DATE=YYYY-MM-DD で出力日付を指定可。既定は起動時刻の UTC 日付）
use serde::Deserialize;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

const API_BASE: &str = "https://api.geckoterminal.com/api/v2";
const NETWORKS: [&str; 3] = ["solana", "base", "arbitrum"];

// フィルター（新規プールは詐欺・rug の巣でもあるため、素性の最低条件を入れる）
const MIN_RESERVE_USD: f64 = 10_000.0; // 流動性の下限
const MAX_RESERVE_USD: f64 = 500_000.0; // 競争が薄い規模の上限
const MAX_AGE_DAYS: f64 = 7.0; // 新規ローンチ初期だけを見る
const MIN_TXNS_H24: u64 = 50; // 取引が実際に起きていること
const TOP_N: usize = 5; // ネットワークごとの掲載上限

#[derive(Deserialize)]
struct ApiResponse {
    data: Vec<Pool>,
}

#[derive(Deserialize)]
struct Pool {
    attributes: Attributes,
}

#[derive(Deserialize)]
struct Attributes {
    name: String,
    address: String,
    pool_created_at: Option<String>,
    reserve_in_usd: Option<String>,
    volume_usd: Option<Volume>,
    transactions: Option<Transactions>,
    price_change_percentage: Option<PriceChange>,
}

#[derive(Deserialize)]
struct Volume {
    h24: Option<String>,
}

#[derive(Deserialize)]
struct Transactions {
    h24: Option<TxnCount>,
}

#[derive(Deserialize)]
struct TxnCount {
    buys: u64,
    sells: u64,
}

#[derive(Deserialize)]
struct PriceChange {
    h24: Option<String>,
}

struct Candidate {
    network: String,
    name: String,
    address: String,
    age_days: f64,
    reserve_usd: f64,
    volume_h24_usd: f64,
    turnover: f64, // 出来高/流動性（回転率）
    txns_h24: u64,
    price_change_h24: Option<f64>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// "2026-12-10T11:48:36Z" → unix 秒。パース失敗は None。
fn parse_iso8601(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |from: usize, len: usize| -> Option<i64> {
        std::str::from_utf8(&b[from..from + len]).ok()?.parse().ok()
    };
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, sec) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    // days from civil（Howard Hinnant のアルゴリズム）
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + sec)
}

// unix 秒 → "YYYY-MM-DD"（UTC）
fn date_string(unix: u64) -> String {
    let days = (unix / 86400) as i64 + 719468;
    let era = if days >= 0 { days } else { days - 146096 } / 146097;
    let doe = days - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}", y, mo, d)
}

async fn fetch_new_pools(
    client: &reqwest::Client,
    network: &str,
) -> Result<Vec<Pool>, String> {
    let url = format!("{}/networks/{}/new_pools?page=1", API_BASE, network);
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("HTTP取得に失敗: {}", e))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("本文の取得に失敗: {}", e))?;
    if !status.is_success() {
        let head: String = body.chars().take(100).collect();
        return Err(format!("HTTP {}: {}", status.as_u16(), head));
    }
    let parsed: ApiResponse =
        serde_json::from_str(&body).map_err(|e| format!("JSONの解釈に失敗: {}", e))?;
    Ok(parsed.data)
}

fn to_candidate(network: &str, pool: &Pool, now: u64) -> Option<Candidate> {
    let a = &pool.attributes;
    let reserve: f64 = a.reserve_in_usd.as_ref()?.parse().ok()?;
    if !(MIN_RESERVE_USD..=MAX_RESERVE_USD).contains(&reserve) {
        return None;
    }
    let created = parse_iso8601(a.pool_created_at.as_ref()?)?;
    let age_days = (now as i64 - created) as f64 / 86400.0;
    if age_days < 0.0 || age_days > MAX_AGE_DAYS {
        return None;
    }
    let txns = a
        .transactions
        .as_ref()
        .and_then(|t| t.h24.as_ref())
        .map(|c| c.buys + c.sells)
        .unwrap_or(0);
    if txns < MIN_TXNS_H24 {
        return None;
    }
    let volume: f64 = a
        .volume_usd
        .as_ref()
        .and_then(|v| v.h24.as_ref())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    let price_change = a
        .price_change_percentage
        .as_ref()
        .and_then(|p| p.h24.as_ref())
        .and_then(|s| s.parse().ok());
    Some(Candidate {
        network: network.to_string(),
        name: a.name.clone(),
        address: a.address.clone(),
        age_days,
        reserve_usd: reserve,
        volume_h24_usd: volume,
        turnover: volume / reserve,
        txns_h24: txns,
        price_change_h24: price_change,
    })
}

#[tokio::main]
async fn main() {
    let now = now_unix();
    let date = std::env::var("DIGEST_DATE").unwrap_or_else(|_| date_string(now));

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("HTTP クライアントを作れませんでした: {}", e);
            std::process::exit(1);
        }
    };

    let mut out = String::new();
    out.push_str(&format!("# lead-scanner ダイジェスト {}\n\n", date));
    out.push_str(&format!(
        "フィルター: 流動性 ${}〜${} / 年齢 {}日以内 / 24h取引 {}件以上。回転率（出来高/流動性）順に各ネットワーク上位{}件。\n",
        MIN_RESERVE_USD as u64, MAX_RESERVE_USD as u64, MAX_AGE_DAYS as u64, MIN_TXNS_H24, TOP_N
    ));
    out.push_str("注意: 新規プールは詐欺・rug の巣でもある。候補は「見る価値」までで、素性チェックなしに実験化しない。\n\n");

    for network in NETWORKS {
        out.push_str(&format!("## {}\n\n", network));
        match fetch_new_pools(&client, network).await {
            Ok(pools) => {
                let total = pools.len();
                let mut cands: Vec<Candidate> = pools
                    .iter()
                    .filter_map(|p| to_candidate(network, p, now))
                    .collect();
                cands.sort_by(|x, y| y.turnover.partial_cmp(&x.turnover).unwrap());
                out.push_str(&format!(
                    "新規プール {}件中、フィルター通過 {}件。\n\n",
                    total,
                    cands.len()
                ));
                if !cands.is_empty() {
                    out.push_str("| プール | 年齢(日) | 流動性$ | 出来高24h$ | 回転率 | 取引24h | 価格変化24h% |\n");
                    out.push_str("|---|---|---|---|---|---|---|\n");
                    for c in cands.iter().take(TOP_N) {
                        out.push_str(&format!(
                            "| {} (`{}`) | {:.1} | {:.0} | {:.0} | {:.2} | {} | {} |\n",
                            c.name,
                            c.address,
                            c.age_days,
                            c.reserve_usd,
                            c.volume_h24_usd,
                            c.turnover,
                            c.txns_h24,
                            c.price_change_h24
                                .map(|v| format!("{:.1}", v))
                                .unwrap_or_default()
                        ));
                    }
                    out.push('\n');
                }
            }
            Err(e) => {
                eprintln!("{} 取得失敗: {}", network, e);
                out.push_str(&format!("取得失敗: {}\n\n", e));
            }
        }
        // 無料 API のレート制限に配慮して間隔を空ける
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }

    if let Err(e) = fs::create_dir_all("digests") {
        eprintln!("digests/ を作れませんでした: {}", e);
        std::process::exit(1);
    }
    let path = format!("digests/{}.md", date);
    if let Err(e) = fs::write(&path, &out) {
        eprintln!("{} 書き込み失敗: {}", path, e);
        std::process::exit(1);
    }
    println!("完了。{} に書いた。", path);
    print!("{}", out);
}
