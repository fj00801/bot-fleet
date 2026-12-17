// lead-scanner: ネタ流入の自動供給源（crypto-idea-panel 改善A、2026-12-10 採用）
// GeckoTerminal 無料 API で solana / base / arbitrum の新規プールを1日1回巡回し、
// フィルターを通った候補を digests/YYYY-MM-DD.md に表で出す。
// 土曜バッチで FJ とむぎがこのダイジェストを見て、パネルに諮る候補を選ぶ。
// 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。
// 使い方: cargo run（DIGEST_DATE=YYYY-MM-DD で出力日付を指定可。既定は起動時刻の UTC 日付）
//
// 第0関門（素性フィルター、2026-12-16 panel 改善提案で追加）:
// SUPERIOR / DELA のような素性不良候補（LP未ロック・honeypot・impersonation）を
// 人手の素性チェック前に機械的に足切りするため、GoPlus Security API（鍵なし）で
// 候補トークンの LPロック率 / contract検証 / honeypot・売却可否 / 上位保有率を
// 自動付記し、閾値を割ったものを「除外（参考ログのみ）」に分類する。
// 取得失敗・フィールド欠落は ⚠️不明 として明示する（空欄で「問題なし」に見せない）。
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

const API_BASE: &str = "https://api.geckoterminal.com/api/v2";
const GOPLUS_BASE: &str = "https://api.gopluslabs.io/api/v1";
const NETWORKS: [&str; 3] = ["solana", "base", "arbitrum"];

// フィルター（新規プールは詐欺・rug の巣でもあるため、素性の最低条件を入れる）
const MIN_RESERVE_USD: f64 = 10_000.0; // 流動性の下限
const MAX_RESERVE_USD: f64 = 500_000.0; // 競争が薄い規模の上限
const MAX_AGE_DAYS: f64 = 7.0; // 新規ローンチ初期だけを見る
const MIN_TXNS_H24: u64 = 50; // 取引が実際に起きていること
const TOP_N: usize = 5; // ネットワークごとの候補掲載上限
const SECURITY_CHECK_N: usize = 10; // 素性チェックする上位件数（除外で減る分を見込む）

// 第0関門の閾値（panel 2026-12-16。初期値、運用しながら調整する）
const LP_LOCK_EXCLUDE_PCT: f64 = 10.0; // LPロック率がこれ未満（かつEOA未ロック保有あり）で除外
const LP_EOA_UNLOCKED_EXCLUDE_PCT: f64 = 10.0; // EOAが未ロックで握るLP割合の除外ライン
const LP_LOCK_WARN_PCT: f64 = 50.0; // LPロック率がこれ未満で警告
const TOP10_EOA_EXCLUDE_PCT: f64 = 50.0; // 上位10 EOA保有率（LPプール・コントラクト除く）除外ライン
const TOP10_EOA_WARN_PCT: f64 = 30.0;
const SELL_TAX_EXCLUDE_PCT: f64 = 50.0; // 売却税がこれ以上は実質売却不可として除外
const SELL_TAX_WARN_PCT: f64 = 10.0;
const UNKNOWN_EXCLUDE_N: usize = 3; // ⚠️不明項目がこれ以上重なったら参考ログへ（2026-12-17）

#[derive(Deserialize)]
struct ApiResponse {
    data: Vec<Pool>,
}

#[derive(Deserialize)]
struct Pool {
    attributes: Attributes,
    relationships: Option<Relationships>,
}

#[derive(Deserialize)]
struct Relationships {
    base_token: Option<RelData>,
    quote_token: Option<RelData>,
}

#[derive(Deserialize)]
struct RelData {
    data: Option<RelId>,
}

#[derive(Deserialize)]
struct RelId {
    id: String,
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
    name: String,
    address: String,
    token_address: Option<String>, // 素性チェック対象トークン（通常 base、base がメジャーなら quote）
    age_days: f64,
    reserve_usd: f64,
    volume_h24_usd: f64,
    turnover: f64, // 出来高/流動性（回転率）
    txns_h24: u64,
    price_change_h24: Option<f64>,
}

/// GoPlus から得た素性情報。None は「取得できなかった/フィールドが無い」= ⚠️不明。
#[derive(Default)]
struct Security {
    lp_lock_pct: Option<f64>,         // EVM: LPロック+バーン率%
    lp_eoa_unlocked_pct: Option<f64>, // EVM: EOAが未ロックで握るLP割合%
    lp_burn_pct: Option<f64>,         // Solana: dex の burn_percent 最大値%
    contract_verified: Option<bool>,  // EVM: is_open_source
    honeypot: Option<bool>,           // EVM: is_honeypot
    cannot_sell_all: Option<bool>,    // EVM
    sell_tax_pct: Option<f64>,        // EVM
    top10_eoa_pct: Option<f64>,       // 上位10保有率%（EVMはコントラクト・タグ付き除外、Solanaは生値）
    mintable: Option<bool>,           // Solana
    freezable: Option<bool>,          // Solana
    non_transferable: Option<bool>,   // Solana
    fetch_error: Option<String>,
}

struct Verdict {
    excluded: bool,
    reasons: Vec<String>,  // 除外理由
    warnings: Vec<String>, // 警告（候補には残す）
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

// relationships の id（"arbitrum_0x..." / "solana_<mint>"）からアドレス部分を取り出す
fn rel_token_address(rel: &Option<RelData>) -> Option<String> {
    let id = &rel.as_ref()?.data.as_ref()?.id;
    id.split_once('_').map(|(_, addr)| addr.to_string())
}

// プール名 "SLVX / USDC 0.3%" から両側のシンボルを取り出す
fn pool_symbols(name: &str) -> (String, String) {
    let mut parts = name.split('/');
    let sym = |s: Option<&str>| {
        s.unwrap_or("")
            .trim()
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string()
    };
    (sym(parts.next()), sym(parts.next()))
}

fn is_major_symbol(sym: &str) -> bool {
    matches!(
        sym.to_ascii_uppercase().as_str(),
        "USDC" | "USDT" | "USDC.E" | "DAI" | "WETH" | "ETH" | "SOL" | "WSOL" | "WBTC"
            | "BTC" | "WSTETH" | "RETH" | "CBETH" | "WEETH" | "USDE" | "FDUSD"
    )
}

// 素性チェック対象: 通常は base トークン。base がメジャーで quote が無名なら quote 側を見る
// （例: "WETH / NEWTOKEN" のような並びでメジャー側を検査しても意味がないため）
fn check_token_address(pool: &Pool) -> Option<String> {
    let rel = pool.relationships.as_ref()?;
    let base = rel_token_address(&rel.base_token);
    let quote = rel_token_address(&rel.quote_token);
    let (base_sym, quote_sym) = pool_symbols(&pool.attributes.name);
    if is_major_symbol(&base_sym) && !is_major_symbol(&quote_sym) && quote.is_some() {
        quote
    } else {
        base
    }
}

fn to_candidate(_network: &str, pool: &Pool, now: u64) -> Option<Candidate> {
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
        name: a.name.clone(),
        address: a.address.clone(),
        token_address: check_token_address(pool),
        age_days,
        reserve_usd: reserve,
        volume_h24_usd: volume,
        turnover: volume / reserve,
        txns_h24: txns,
        price_change_h24: price_change,
    })
}

// ---- GoPlus 素性チェック ----

// GoPlus の percent は割合（0〜1）と %表記（0〜100）が混在する（実測: holders に 90.49 が出た）。
// 1以下は割合とみなして % に直し、1超は %表記のまま使う。
fn norm_pct(v: f64) -> f64 {
    if v <= 1.0 {
        v * 100.0
    } else {
        v
    }
}

// "1"/"0" 文字列・数値・真偽値のいずれでも来るフラグを読む。欠落・空は None（⚠️不明）。
fn flag(v: &Value, key: &str) -> Option<bool> {
    match v.get(key)? {
        Value::String(s) => match s.trim() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        },
        Value::Number(n) => n.as_i64().map(|i| i != 0),
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

// 数値文字列（"" のこともある）を読む。欠落・空・解釈不能は None。
fn num_str(v: &Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

fn is_burn_or_null_address(addr: &str) -> bool {
    let a = addr.to_ascii_lowercase();
    a == "0x0000000000000000000000000000000000000000"
        || a == "0x000000000000000000000000000000000000dead"
}

fn parse_evm_security(v: &Value) -> Security {
    let mut sec = Security {
        contract_verified: flag(v, "is_open_source"),
        honeypot: flag(v, "is_honeypot"),
        cannot_sell_all: flag(v, "cannot_sell_all"),
        sell_tax_pct: num_str(v, "sell_tax").map(norm_pct),
        ..Default::default()
    };
    // LP保有者: ロック済み割合と、EOAが未ロックで握る割合を分けて集計する。
    // UniV3 の LP NFT をコントラクトが保有するケースは is_locked=0 で出るため、
    // 「ロック率が低い」だけでは除外せず、EOA保有かどうかで分ける。
    if let Some(lp) = v.get("lp_holders").and_then(|x| x.as_array()) {
        if !lp.is_empty() {
            let mut locked = 0.0;
            let mut eoa_unlocked = 0.0;
            for h in lp {
                let pct = num_str(h, "percent").map(norm_pct).unwrap_or(0.0);
                let is_locked = flag(h, "is_locked").unwrap_or(false);
                let is_contract = flag(h, "is_contract").unwrap_or(false);
                if is_locked {
                    locked += pct;
                } else if !is_contract {
                    eoa_unlocked += pct;
                }
            }
            sec.lp_lock_pct = Some(locked);
            sec.lp_eoa_unlocked_pct = Some(eoa_unlocked);
        }
    }
    // 上位10 EOA保有率: コントラクト（LPプール・CEX等）とタグ付き・バーン先を除く
    if let Some(holders) = v.get("holders").and_then(|x| x.as_array()) {
        if !holders.is_empty() {
            let mut pcts: Vec<f64> = holders
                .iter()
                .filter(|h| {
                    let is_contract = flag(h, "is_contract").unwrap_or(false);
                    let tag = h.get("tag").and_then(|t| t.as_str()).unwrap_or("");
                    let addr = h.get("address").and_then(|t| t.as_str()).unwrap_or("");
                    !is_contract && tag.is_empty() && !is_burn_or_null_address(addr)
                })
                .filter_map(|h| num_str(h, "percent").map(norm_pct))
                .collect();
            pcts.sort_by(|a, b| b.partial_cmp(a).unwrap());
            sec.top10_eoa_pct = Some(pcts.iter().take(10).sum());
        }
    }
    sec
}

fn parse_solana_security(v: &Value) -> Security {
    let status = |key: &str| -> Option<bool> {
        let obj = v.get(key)?;
        flag(obj, "status")
    };
    let mut sec = Security {
        mintable: status("mintable"),
        freezable: status("freezable"),
        non_transferable: flag(v, "non_transferable"),
        ..Default::default()
    };
    // LPバーン率: dex ごとの burn_percent（%表記）の最大値。null ばかりなら不明。
    if let Some(dex) = v.get("dex").and_then(|x| x.as_array()) {
        sec.lp_burn_pct = dex
            .iter()
            .filter_map(|d| num_str(d, "burn_percent"))
            .fold(None, |acc: Option<f64>, x| Some(acc.map_or(x, |a| a.max(x))));
    }
    // 上位10保有率（生値。プール/ボンディングカーブ口座を判別できないため警告止まりにする）
    if let Some(holders) = v.get("holders").and_then(|x| x.as_array()) {
        if !holders.is_empty() {
            let mut pcts: Vec<f64> = holders
                .iter()
                .filter_map(|h| num_str(h, "percent").map(norm_pct))
                .collect();
            pcts.sort_by(|a, b| b.partial_cmp(a).unwrap());
            sec.top10_eoa_pct = Some(pcts.iter().take(10).sum());
        }
    }
    sec
}

async fn fetch_security(
    client: &reqwest::Client,
    network: &str,
    token: &str,
) -> Security {
    let url = match network {
        "solana" => format!(
            "{}/solana/token_security?contract_addresses={}",
            GOPLUS_BASE, token
        ),
        "base" => format!(
            "{}/token_security/8453?contract_addresses={}",
            GOPLUS_BASE, token
        ),
        "arbitrum" => format!(
            "{}/token_security/42161?contract_addresses={}",
            GOPLUS_BASE, token
        ),
        _ => {
            return Security {
                fetch_error: Some(format!("未対応ネットワーク: {}", network)),
                ..Default::default()
            }
        }
    };
    // 一括クエリは鍵なしでは1件しか返らない（実測）ため、候補ごとに1リクエスト。
    // 失敗時は間隔を空けて最大3回まで再試行し、それでも駄目なら ⚠️ として残す。
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(2 * attempt)).await;
        }
        match fetch_security_once(client, &url, network, token).await {
            Ok(sec) => return sec,
            Err(e) => last_err = e,
        }
    }
    Security {
        fetch_error: Some(last_err),
        ..Default::default()
    }
}

async fn fetch_security_once(
    client: &reqwest::Client,
    url: &str,
    network: &str,
    token: &str,
) -> Result<Security, String> {
    let resp = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("GoPlus HTTP取得に失敗: {}", e))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("GoPlus 本文の取得に失敗: {}", e))?;
    if !status.is_success() {
        let head: String = body.chars().take(100).collect();
        return Err(format!("GoPlus HTTP {}: {}", status.as_u16(), head));
    }
    let parsed: Value =
        serde_json::from_str(&body).map_err(|e| format!("GoPlus JSONの解釈に失敗: {}", e))?;
    if parsed.get("code").and_then(|c| c.as_i64()) != Some(1) {
        let msg = parsed
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("(messageなし)");
        return Err(format!("GoPlus code!=1: {}", msg));
    }
    let result = parsed
        .get("result")
        .and_then(|r| r.as_object())
        .ok_or_else(|| "GoPlus result が無い".to_string())?;
    // キーは小文字化されたアドレス等。対象トークンのものを優先し、無ければ先頭を使う。
    let entry = result
        .get(token)
        .or_else(|| result.get(&token.to_ascii_lowercase()))
        .or_else(|| result.values().next())
        .ok_or_else(|| "GoPlus result が空（未収録トークンの可能性）".to_string())?;
    Ok(if network == "solana" {
        parse_solana_security(entry)
    } else {
        parse_evm_security(entry)
    })
}

// 第0関門の判定。除外は「強制全損に直結する素性」に加え、
// ⚠️不明項目が3つ以上重なったもの（素性が分からなすぎる）も参考ログへ落とす。
// それ以外は警告付きで残す。不明項目は理由文に列挙する。
fn evaluate(network: &str, sec: &Security) -> Verdict {
    let mut reasons = Vec::new();
    let mut warnings = Vec::new();
    let mut unknowns: Vec<&str> = Vec::new();
    if let Some(e) = &sec.fetch_error {
        // 取得失敗は全項目不明と同じ扱い。参考ログには残るので後から拾い直せる。
        reasons.push(format!("⚠️素性取得失敗（全項目不明: {}）", e));
        return Verdict {
            excluded: true,
            reasons,
            warnings,
        };
    }
    // 売却可否（SIMULATION_SELL 相当）
    match sec.honeypot {
        Some(true) => reasons.push("honeypot判定".to_string()),
        Some(false) => {}
        None => {
            if network != "solana" {
                warnings.push("⚠️honeypot判定なし".to_string());
                unknowns.push("honeypot判定")
            }
        }
    }
    if sec.cannot_sell_all == Some(true) {
        reasons.push("全量売却不可（cannot_sell_all）".to_string());
    }
    if sec.non_transferable == Some(true) {
        reasons.push("譲渡不可トークン（non_transferable）".to_string());
    }
    match sec.sell_tax_pct {
        Some(t) if t >= SELL_TAX_EXCLUDE_PCT => {
            reasons.push(format!("売却税{:.1}%（実質売却不可）", t))
        }
        Some(t) if t > SELL_TAX_WARN_PCT => warnings.push(format!("売却税{:.1}%", t)),
        Some(_) => {}
        None => {
            if network != "solana" {
                warnings.push("⚠️売却税不明".to_string());
                unknowns.push("売却税")
            }
        }
    }
    // LPロック率
    if network == "solana" {
        match sec.lp_burn_pct {
            Some(b) if b < LP_LOCK_EXCLUDE_PCT => {
                warnings.push(format!("LPバーン率{:.1}%と低い", b))
            }
            Some(_) => {}
            None => {
                warnings.push("⚠️LPバーン率不明".to_string());
                unknowns.push("LPバーン率");
            }
        }
        if sec.mintable == Some(true) {
            warnings.push("mint権限あり".to_string());
        } else if sec.mintable.is_none() {
            warnings.push("⚠️mint権限不明".to_string());
            unknowns.push("mint権限");
        }
        if sec.freezable == Some(true) {
            warnings.push("freeze権限あり".to_string());
        } else if sec.freezable.is_none() {
            warnings.push("⚠️freeze権限不明".to_string());
            unknowns.push("freeze権限");
        }
    } else {
        match (sec.lp_lock_pct, sec.lp_eoa_unlocked_pct) {
            (Some(lock), Some(eoa))
                if lock < LP_LOCK_EXCLUDE_PCT && eoa >= LP_EOA_UNLOCKED_EXCLUDE_PCT =>
            {
                reasons.push(format!(
                    "LPロック{:.1}%・EOA未ロック保有{:.1}%（流動性引出可能）",
                    lock, eoa
                ))
            }
            (Some(lock), _) if lock < LP_LOCK_WARN_PCT => {
                warnings.push(format!("LPロック{:.1}%と低い", lock))
            }
            (Some(_), _) => {}
            (None, _) => {
                warnings.push("⚠️LPロック情報なし".to_string());
                unknowns.push("LPロック");
            }
        }
        // contract検証
        match sec.contract_verified {
            Some(true) => {}
            Some(false) => warnings.push("contract未検証".to_string()),
            None => {
                warnings.push("⚠️contract検証不明".to_string());
                unknowns.push("contract検証");
            }
        }
    }
    // 上位10保有率
    match sec.top10_eoa_pct {
        Some(t) if t > TOP10_EOA_EXCLUDE_PCT => {
            if network == "solana" {
                // Solana はプール口座を判別できないため除外せず警告止まり
                warnings.push(format!("上位10保有{:.1}%（プール口座含む可能性）", t));
            } else {
                reasons.push(format!("上位10 EOA保有{:.1}%", t));
            }
        }
        Some(t) if t > TOP10_EOA_WARN_PCT => {
            warnings.push(format!("上位10保有{:.1}%", t))
        }
        Some(_) => {}
        None => {
            warnings.push("⚠️保有分布不明".to_string());
            unknowns.push("保有分布");
        }
    }
    // ⚠️不明の重なり（2026-12-17、Christmas型の穴ふさぎ）
    if unknowns.len() >= UNKNOWN_EXCLUDE_N {
        reasons.push(format!(
            "⚠️不明項目{}件（{}）",
            unknowns.len(),
            unknowns.join(" / ")
        ));
    }
    Verdict {
        excluded: !reasons.is_empty(),
        reasons,
        warnings,
    }
}

fn fmt_pct(v: Option<f64>) -> String {
    v.map(|x| format!("{:.1}%", x))
        .unwrap_or_else(|| "⚠️不明".to_string())
}

fn fmt_flag(v: Option<bool>, yes: &str, no: &str) -> String {
    match v {
        Some(true) => yes.to_string(),
        Some(false) => no.to_string(),
        None => "⚠️不明".to_string(),
    }
}

// 素性サマリ（1セルに圧縮。詳細な除外/警告理由は別列）
fn security_summary(network: &str, sec: &Security) -> String {
    if sec.fetch_error.is_some() {
        return "⚠️取得失敗".to_string();
    }
    if network == "solana" {
        format!(
            "LPバーン{} / mint{} / freeze{} / 上位10{}",
            fmt_pct(sec.lp_burn_pct),
            fmt_flag(sec.mintable, "可", "不可"),
            fmt_flag(sec.freezable, "可", "不可"),
            fmt_pct(sec.top10_eoa_pct),
        )
    } else {
        format!(
            "LPロック{}（EOA未ロック{}） / contract{} / honeypot{} / 売却税{} / 上位10EOA{}",
            fmt_pct(sec.lp_lock_pct),
            fmt_pct(sec.lp_eoa_unlocked_pct),
            fmt_flag(sec.contract_verified, "検証済", "未検証"),
            fmt_flag(sec.honeypot, "あり", "なし"),
            fmt_pct(sec.sell_tax_pct),
            fmt_pct(sec.top10_eoa_pct),
        )
    }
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
        "フィルター: 流動性 ${}〜${} / 年齢 {}日以内 / 24h取引 {}件以上。回転率（出来高/流動性）順に上位{}件を素性チェックし、候補は各ネットワーク上位{}件。\n",
        MIN_RESERVE_USD as u64, MAX_RESERVE_USD as u64, MAX_AGE_DAYS as u64, MIN_TXNS_H24,
        SECURITY_CHECK_N, TOP_N
    ));
    out.push_str(&format!(
        "第0関門（GoPlus素性フィルター）: honeypot / 全量売却不可 / 売却税{}%以上 / LPロック{}%未満かつEOA未ロック保有{}%以上 / 上位10 EOA保有{}%超 / ⚠️不明項目{}件以上 は「除外（参考ログのみ）」。⚠️は取得失敗・情報なしで「問題なし」ではない。\n",
        SELL_TAX_EXCLUDE_PCT as u64, LP_LOCK_EXCLUDE_PCT as u64,
        LP_EOA_UNLOCKED_EXCLUDE_PCT as u64, TOP10_EOA_EXCLUDE_PCT as u64,
        UNKNOWN_EXCLUDE_N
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
                let passing = cands.len();
                cands.truncate(SECURITY_CHECK_N);

                // 素性チェック（GoPlus 鍵なし、候補ごとに1リクエスト）
                let mut checked: Vec<(Candidate, Security, Verdict)> = Vec::new();
                for c in cands {
                    let sec = match &c.token_address {
                        Some(token) => fetch_security(&client, network, token).await,
                        None => Security {
                            fetch_error: Some(
                                "トークンアドレスを特定できない".to_string(),
                            ),
                            ..Default::default()
                        },
                    };
                    let verdict = evaluate(network, &sec);
                    checked.push((c, sec, verdict));
                    // 無料 API のレート制限に配慮して間隔を空ける
                    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                }
                let excluded_count = checked.iter().filter(|(_, _, v)| v.excluded).count();
                let warn_count = checked
                    .iter()
                    .filter(|(_, _, v)| !v.excluded && !v.warnings.is_empty())
                    .count();
                out.push_str(&format!(
                    "新規プール {}件中、フィルター通過 {}件。上位{}件を素性チェックし、候補 {}件（うち警告付き {}件）、除外 {}件。\n\n",
                    total,
                    passing,
                    checked.len(),
                    checked.len() - excluded_count,
                    warn_count,
                    excluded_count
                ));

                let row = |c: &Candidate, sec: &Security, note: &str| -> String {
                    format!(
                        "| {} (`{}`) | {:.1} | {:.0} | {:.0} | {:.2} | {} | {} | {} | {} |\n",
                        c.name,
                        c.token_address.as_deref().unwrap_or(&c.address),
                        c.age_days,
                        c.reserve_usd,
                        c.volume_h24_usd,
                        c.turnover,
                        c.txns_h24,
                        c.price_change_h24
                            .map(|v| format!("{:.1}", v))
                            .unwrap_or_else(|| "⚠️不明".to_string()),
                        security_summary(network, sec),
                        note,
                    )
                };
                let header = "| プール（検査トークン） | 年齢(日) | 流動性$ | 出来高24h$ | 回転率 | 取引24h | 価格変化24h% | 素性（GoPlus） | 警告・除外理由 |\n|---|---|---|---|---|---|---|---|---|\n";

                let candidates: Vec<_> =
                    checked.iter().filter(|(_, _, v)| !v.excluded).collect();
                if !candidates.is_empty() {
                    out.push_str("### 候補\n\n");
                    out.push_str(header);
                    for (c, sec, v) in candidates.iter().take(TOP_N) {
                        let note = if v.warnings.is_empty() {
                            "—".to_string()
                        } else {
                            v.warnings.join(" / ")
                        };
                        out.push_str(&row(c, sec, &note));
                    }
                    out.push('\n');
                }
                let excluded: Vec<_> =
                    checked.iter().filter(|(_, _, v)| v.excluded).collect();
                if !excluded.is_empty() {
                    out.push_str("### 除外（参考ログのみ）\n\n");
                    out.push_str(header);
                    for (c, sec, v) in &excluded {
                        let mut note = v.reasons.join(" / ");
                        if !v.warnings.is_empty() {
                            note.push_str(&format!("（警告: {}）", v.warnings.join(" / ")));
                        }
                        out.push_str(&row(c, sec, &note));
                    }
                    out.push('\n');
                }
            }
            Err(e) => {
                eprintln!("{} 取得失敗: {}", network, e);
                out.push_str(&format!("⚠️取得失敗: {}\n\n", e));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn evm(json: &str) -> Verdict {
        let v: Value = serde_json::from_str(json).unwrap();
        evaluate("arbitrum", &parse_evm_security(&v))
    }

    #[test]
    fn superior_like_is_excluded() {
        // LP 0%ロック・creator EOA が LP 99.9% 保有・contract未検証
        let v = evm(r#"{
            "is_open_source": "0", "is_honeypot": "0", "sell_tax": "0",
            "lp_holders": [
                {"address": "0xcreator", "percent": "0.999", "is_locked": 0, "is_contract": 0},
                {"address": "0x0000000000000000000000000000000000000000", "percent": "0.001", "is_locked": 1, "is_contract": 0}
            ],
            "holders": [{"address": "0xa", "percent": "0.1", "is_contract": 0, "tag": ""}]
        }"#);
        assert!(v.excluded, "reasons: {:?}", v.reasons);
    }

    #[test]
    fn dela_like_is_excluded() {
        // 1ウォレットで流動性100%引出可能・上位5で90%保有
        let v = evm(r#"{
            "is_open_source": "0", "sell_tax": "",
            "lp_holders": [
                {"address": "0xwhale", "percent": "1.0", "is_locked": 0, "is_contract": 0}
            ],
            "holders": [
                {"address": "0xa", "percent": "0.3", "is_contract": 0, "tag": ""},
                {"address": "0xb", "percent": "0.25", "is_contract": 0, "tag": ""},
                {"address": "0xc", "percent": "0.2", "is_contract": 0, "tag": ""},
                {"address": "0xd", "percent": "0.1", "is_contract": 0, "tag": ""},
                {"address": "0xe", "percent": "0.05", "is_contract": 0, "tag": ""},
                {"address": "0xpool", "percent": "0.05", "is_contract": 1, "tag": "SushiSwapV2"}
            ]
        }"#);
        assert!(v.excluded, "reasons: {:?}", v.reasons);
    }

    #[test]
    fn honeypot_is_excluded() {
        let v = evm(r#"{"is_open_source": "1", "is_honeypot": "1", "sell_tax": ""}"#);
        assert!(v.excluded);
    }

    #[test]
    fn v3_contract_held_lp_is_warning_not_excluded() {
        // UniV3 LP NFT をコントラクトが保有（is_locked=0）: 誤除外せず警告止まり
        let v = evm(r#"{
            "is_open_source": "1", "is_honeypot": "0", "sell_tax": "0", "cannot_sell_all": "0",
            "lp_holders": [
                {"address": "0xpositionmanager", "percent": "1.0", "is_locked": 0, "is_contract": 1}
            ],
            "holders": [
                {"address": "0xpool", "percent": "0.95", "is_contract": 1, "tag": ""},
                {"address": "0xa", "percent": "0.04", "is_contract": 0, "tag": ""}
            ]
        }"#);
        assert!(!v.excluded, "reasons: {:?}", v.reasons);
        assert!(!v.warnings.is_empty());
    }

    #[test]
    fn missing_fields_warn_not_pass_silently() {
        // 全項目欠落は不明5件で除外（参考ログ）。警告も明示される
        let v = evm(r#"{}"#);
        assert!(v.excluded, "reasons: {:?}", v.reasons);
        assert!(v.warnings.iter().any(|w| w.contains("⚠️")), "{:?}", v.warnings);
    }

    #[test]
    fn christmas_like_three_unknowns_is_excluded() {
        // 2026-12-17 base Christmas型: contract検証済・honeypotなしでも
        // 売却税・LPロック・保有分布の3つが不明なら参考ログへ
        let v = evm(r#"{"is_open_source": "1", "is_honeypot": "0", "sell_tax": ""}"#);
        assert!(v.excluded, "reasons: {:?}", v.reasons);
        let r = v.reasons.join(" ");
        assert!(r.contains("不明項目3件"), "{}", r);
        for item in ["売却税", "LPロック", "保有分布"] {
            assert!(r.contains(item), "{} missing in {}", item, r);
        }
    }

    #[test]
    fn gib_like_warning_only_stays_candidate() {
        // 2026-12-17 solana GIB型: LPバーン率不明（1件）＋上位10保有100%警告でも候補に残る
        let v: Value = serde_json::from_str(
            r#"{
                "mintable": {"status": "0"}, "freezable": {"status": "0"},
                "non_transferable": 0,
                "holders": [{"address": "pool", "percent": "1.0"}]
            }"#,
        )
        .unwrap();
        let verdict = evaluate("solana", &parse_solana_security(&v));
        assert!(!verdict.excluded, "reasons: {:?}", verdict.reasons);
        assert!(
            verdict.warnings.iter().any(|w| w.contains("上位10保有")),
            "{:?}",
            verdict.warnings
        );
    }

    #[test]
    fn percent_units_are_normalized() {
        // holders.percent が %表記（90.49）で来ても割合として誤読しない
        let v: Value = serde_json::from_str(
            r#"{"holders": [{"address": "0xa", "percent": "90.49", "is_contract": 0, "tag": ""}]}"#,
        )
        .unwrap();
        let sec = parse_evm_security(&v);
        assert!((sec.top10_eoa_pct.unwrap() - 90.49).abs() < 0.01);
    }

    #[test]
    fn solana_non_transferable_is_excluded() {
        let v: Value = serde_json::from_str(
            r#"{"mintable": {"status": "0"}, "freezable": {"status": "0"}, "non_transferable": 1}"#,
        )
        .unwrap();
        let verdict = evaluate("solana", &parse_solana_security(&v));
        assert!(verdict.excluded);
    }
}
