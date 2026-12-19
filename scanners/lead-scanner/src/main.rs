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
//
// 探索軸拡張（2026-12-19 panel: 型①だけでは候補が偏るため手動拡張）:
// 型② インセンティブ乖離: DefiLlama Yields で報酬APYの急変（開始/終了）を拾う。
// 型④ ブリッジ遅延: 新興L2監視リストのチェーンTVL急変と、Base⇔新興の
//      Relay見積もり非対称（出金側の目減り）を拾う。
// どちらも「見る価値」までで、実験化は panel 判定と素性・出口確認が前提。
// LEAD_AXES=0 で軸を止める / AXES_ONLY=1 で型①を止めて軸だけ回す（動作確認用）。
//
// lead inflow JSON（2026-12-19 panel 提案）:
// ダイジェスト生成時に型② Yields差分・型④ TVL差分・RSS見出し（検証済み12フィード）を
// returns/inbox/YYYY-MM-DD.jsonl へ1行追記する。候補0件でも missing_reason の
// 固定1行で欠損理由を残す。LEAD_INBOX_DIR で出力先変更（ai-context-pack の
// returns/inbox を直接指せる）、LEAD_INBOX=0 / LEAD_RSS=0 で各々止められる。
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

// 型②（DefiLlama Yields 報酬APY急変）の閾値（初期値、運用しながら調整する）
// apyPct1D は APY の1日変化（パーセントポイント差。2026-12-19 chart 実測で確認）
const YIELDS_URL: &str = "https://yields.llama.fi/pools";
const YIELD_MIN_TVL_USD: f64 = 100_000.0; // 触れる規模の下限
const YIELD_MIN_REWARD_APY: f64 = 5.0; // 報酬が主役のプールだけを見る
const YIELD_MAX_APY: f64 = 1_000.0; // 突出しすぎる値はデータ異常が多い（weak-evm と同じ上限）
const YIELD_MIN_ABS_PCT1D_PP: f64 = 10.0; // 1日で10pp以上の急変（2026-12-19実測で通過10件）
const YIELD_TOP_N: usize = 10;

// 型④（新興L2ブリッジ）の閾値と監視リスト
const LLAMA_HIST_TVL: &str = "https://api.llama.fi/v2/historicalChainTvl";
const RELAY_QUOTE: &str = "https://api.relay.link/quote";
const BRIDGE_TRADE_USD: f64 = 65.0; // ¥10,000 相当（exp-010/012 と同じ）
const DUMMY_USER: &str = "0x0000000000000000000000000000000000000001"; // 見積もりのみ、署名・残高不要
const BASE_CHAIN_ID: u64 = 8453;
const BASE_USDC: &str = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
const BRIDGE_TVL_1D_CANDIDATE_PCT: f64 = 10.0;
const BRIDGE_TVL_7D_CANDIDATE_PCT: f64 = 20.0;
const BRIDGE_WITHDRAW_RAW_CANDIDATE_PCT: f64 = -0.25; // exp-012 の候補帯と同じ
const BRIDGE_ASYMMETRY_CANDIDATE_PP: f64 = 0.20;

struct BridgeWatch {
    llama_name: &'static str, // DefiLlama historicalChainTvl のチェーン名
    chain_id: Option<u64>,    // None = Relay 未対応（見積もり未測定を明示する）
    usdc: Option<&'static str>,
    note: &'static str,
}

// 監視リスト（手動拡張。panel が新チェーンを挙げたらここへ足す）。
// USDC アドレスは Relay /chains featuredTokens で確認（2026-12-19、全て6桁）。
// Abstract は Relay /chains に無く見積もり不可だが、TVL急変だけでも見る価値がある。
const BRIDGE_WATCHLIST: &[BridgeWatch] = &[
    BridgeWatch {
        llama_name: "Abstract",
        chain_id: None,
        usdc: None,
        note: "Relay未対応",
    },
    BridgeWatch {
        llama_name: "Ink",
        chain_id: Some(57073),
        usdc: Some("0x2d270e6886d130d724215a266106e6832161eaed"),
        note: "",
    },
    BridgeWatch {
        llama_name: "Monad",
        chain_id: Some(143),
        usdc: Some("0x754704bc059f8c67012fed69bc8a327a5aafb603"),
        note: "",
    },
    BridgeWatch {
        llama_name: "Plasma",
        chain_id: Some(9745),
        usdc: Some("0x2d661c89d812261039af9764eceaaee884f5f67f"),
        note: "",
    },
    BridgeWatch {
        llama_name: "Soneium",
        chain_id: Some(1868),
        usdc: Some("0xba9986d2381edf1da03b0b9c1f8b00dc4aacc369"),
        note: "USDC.e（bridged）",
    },
    BridgeWatch {
        llama_name: "Katana",
        chain_id: Some(747474),
        usdc: Some("0x203a662b0bd271a6ed5a60edfbd04bfce608fd36"),
        note: "Vault Bridge USDC",
    },
    BridgeWatch {
        llama_name: "Unichain",
        chain_id: Some(130),
        usdc: Some("0x078d782b760474a361dda0af3839290b0ef57ad6"),
        note: "",
    },
];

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
    top10_eoa_pct: Option<f64>, // 上位10保有率%（EVMはコントラクト・タグ付き除外、Solanaは生値）
    mintable: Option<bool>,     // Solana
    freezable: Option<bool>,    // Solana
    non_transferable: Option<bool>, // Solana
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

async fn fetch_new_pools(client: &reqwest::Client, network: &str) -> Result<Vec<Pool>, String> {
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
        "USDC"
            | "USDT"
            | "USDC.E"
            | "DAI"
            | "WETH"
            | "ETH"
            | "SOL"
            | "WSOL"
            | "WBTC"
            | "BTC"
            | "WSTETH"
            | "RETH"
            | "CBETH"
            | "WEETH"
            | "USDE"
            | "FDUSD"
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
            .fold(None, |acc: Option<f64>, x| {
                Some(acc.map_or(x, |a| a.max(x)))
            });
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

async fn fetch_security(client: &reqwest::Client, network: &str, token: &str) -> Security {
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
        Some(t) if t > TOP10_EOA_WARN_PCT => warnings.push(format!("上位10保有{:.1}%", t)),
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

// ---- 型②: DefiLlama Yields 報酬APY急変 ----

#[derive(Deserialize, Clone)]
struct YieldPool {
    chain: String,
    project: String,
    symbol: String,
    #[serde(rename = "tvlUsd")]
    tvl_usd: Option<f64>,
    apy: Option<f64>,
    #[serde(rename = "apyBase")]
    apy_base: Option<f64>,
    #[serde(rename = "apyReward")]
    apy_reward: Option<f64>,
    #[serde(rename = "apyPct1D")]
    apy_pct_1d: Option<f64>,
    #[serde(rename = "apyPct7D")]
    apy_pct_7d: Option<f64>,
    #[serde(rename = "apyMean30d")]
    apy_mean_30d: Option<f64>,
    stablecoin: Option<bool>,
    outlier: Option<bool>,
}

// 報酬APYが主役で、1日に大きく動いたプールだけを残す。
// 急上昇 = インセンティブ開始直後（価格・TVLが追いつく前）、
// 急低下 = インセンティブ終了（退出圧力）の両方を候補にする。
fn yield_candidates(pools: &[YieldPool]) -> Vec<YieldPool> {
    let mut cands: Vec<YieldPool> = pools
        .iter()
        .filter(|p| {
            p.outlier != Some(true)
                && p.tvl_usd.map(|t| t >= YIELD_MIN_TVL_USD).unwrap_or(false)
                && p.apy_reward
                    .map(|r| r >= YIELD_MIN_REWARD_APY)
                    .unwrap_or(false)
                && p.apy.map(|a| a <= YIELD_MAX_APY).unwrap_or(false)
                && p.apy_pct_1d
                    .map(|d| d.abs() >= YIELD_MIN_ABS_PCT1D_PP)
                    .unwrap_or(false)
        })
        .cloned()
        .collect();
    cands.sort_by(|a, b| {
        b.apy_pct_1d
            .unwrap_or(0.0)
            .abs()
            .partial_cmp(&a.apy_pct_1d.unwrap_or(0.0).abs())
            .unwrap()
    });
    cands
}

fn reward_share_pct(p: &YieldPool) -> Option<f64> {
    match (p.apy_reward, p.apy) {
        (Some(r), Some(a)) if a > 0.0 => Some(r / a * 100.0),
        _ => None,
    }
}

// ---- 型④: 新興L2 TVL急変 + Relay 出金非対称 ----

// 履歴（古い→新しい）の末尾から days_back 日前との変化率%。不足・0以下は None（⚠️不明）。
fn tvl_change_pct(hist: &[f64], days_back: usize) -> Option<f64> {
    if hist.len() <= days_back {
        return None;
    }
    let last = *hist.last()?;
    let prev = hist[hist.len() - 1 - days_back];
    if prev > 0.0 {
        Some((last - prev) / prev * 100.0)
    } else {
        None
    }
}

// 直近7点が完全一致 = DefiLlama 側の更新停滞の可能性（変化0%と誤読しない）
fn tvl_stale(hist: &[f64]) -> bool {
    hist.len() >= 7
        && hist[hist.len() - 7..]
            .iter()
            .all(|v| *v == hist[hist.len() - 1])
}

// 入金raw% − 出金raw%（出金側が悪いほど大きい）
fn bridge_asymmetry_pp(in_raw_pct: f64, out_raw_pct: f64) -> f64 {
    in_raw_pct - out_raw_pct
}

fn bridge_candidate_reasons(
    tvl_1d: Option<f64>,
    tvl_7d: Option<f64>,
    withdraw_raw: Option<f64>,
    asymmetry_pp: Option<f64>,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(v) = tvl_1d {
        if v.abs() >= BRIDGE_TVL_1D_CANDIDATE_PCT {
            reasons.push(format!("TVL1日{:+.1}%", v));
        }
    }
    if let Some(v) = tvl_7d {
        if v.abs() >= BRIDGE_TVL_7D_CANDIDATE_PCT {
            reasons.push(format!("TVL7日{:+.1}%", v));
        }
    }
    if let Some(v) = withdraw_raw {
        if v <= BRIDGE_WITHDRAW_RAW_CANDIDATE_PCT {
            reasons.push(format!("出金raw{:.2}%", v));
        }
    }
    if let Some(v) = asymmetry_pp {
        if v >= BRIDGE_ASYMMETRY_CANDIDATE_PP {
            reasons.push(format!("非対称{:.2}pp", v));
        }
    }
    reasons
}

fn parse_hist_tvl(body: &Value) -> Vec<f64> {
    body.as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r.get("tvl").and_then(|t| t.as_f64()))
                .collect()
        })
        .unwrap_or_default()
}

// Relay quote から raw%（ガス控除前の着金額乖離）と fill 時間を取り出す
fn parse_relay_quote(body: &Value) -> Result<(f64, Option<f64>), String> {
    let out = body["details"]["currencyOut"]["amountFormatted"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| body["details"]["currencyOut"]["amountFormatted"].as_f64())
        .ok_or_else(|| {
            body["message"]
                .as_str()
                .unwrap_or("currencyOut missing")
                .to_string()
        })?;
    let fill = body["details"]["timeEstimate"].as_f64().or_else(|| {
        body["details"]["timeEstimate"]
            .as_str()
            .and_then(|s| s.parse().ok())
    });
    Ok(((out / BRIDGE_TRADE_USD - 1.0) * 100.0, fill))
}

fn fmt_opt(v: Option<f64>, decimals: usize) -> String {
    v.map(|x| {
        // -0.000 のような表示を避ける
        let x = if x.abs() < 0.5 * 10f64.powi(-(decimals as i32)) {
            0.0
        } else {
            x
        };
        format!("{:.*}", decimals, x)
    })
    .unwrap_or_else(|| "⚠️不明".to_string())
}

fn escape_cell(s: &str) -> String {
    s.replace('|', "/")
}

// JSON 取得（最大3回再試行。403 は再試行せず即返す）。
// 失敗は呼び出し側で ⚠️ としてダイジェストに残す（ゼロ・空欄で偽装しない）。
async fn fetch_json_retry(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let mut last_err = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(2 * attempt)).await;
        }
        match client
            .get(url)
            .header("Accept", "application/json")
            .header("User-Agent", "lead-scanner/0.1 (bot-fleet, dry-run)")
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status();
                match resp.text().await {
                    Ok(body) if status.is_success() => {
                        return serde_json::from_str(&body)
                            .map_err(|e| format!("JSONの解釈に失敗: {}", e));
                    }
                    Ok(body) => {
                        let head: String = body.chars().take(100).collect();
                        last_err = format!("HTTP {}: {}", status.as_u16(), head);
                        if status.as_u16() == 403 {
                            return Err(last_err);
                        }
                    }
                    Err(e) => last_err = format!("本文の取得に失敗: {}", e),
                }
            }
            Err(e) => last_err = format!("HTTP取得に失敗: {}", e),
        }
    }
    Err(format!("再試行3回とも失敗: {}", last_err))
}

async fn fetch_relay_quote(
    client: &reqwest::Client,
    from_chain: u64,
    from_usdc: &str,
    to_chain: u64,
    to_usdc: &str,
) -> Result<(f64, Option<f64>), String> {
    let amount = ((BRIDGE_TRADE_USD * 1_000_000.0) as u64).to_string();
    let payload = serde_json::json!({
        "user": DUMMY_USER,
        "originChainId": from_chain,
        "destinationChainId": to_chain,
        "originCurrency": from_usdc,
        "destinationCurrency": to_usdc,
        "amount": amount,
        "tradeType": "EXACT_INPUT",
    })
    .to_string();
    // 日次ダイジェストなので急がない。429 は20秒待って1回だけ再試行し、
    // それでも駄目なら ⚠️ として可視化する（403 は再試行しない）
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        }
        let resp = client
            .post(RELAY_QUOTE)
            .header("Content-Type", "application/json")
            .body(payload.clone())
            .send()
            .await
            .map_err(|e| format!("Relay HTTP取得に失敗: {}", e))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Relay 本文の取得に失敗: {}", e))?;
        if status.as_u16() == 429 && attempt == 0 {
            continue;
        }
        if !status.is_success() {
            let head: String = body.chars().take(100).collect();
            return Err(format!("Relay HTTP {}: {}", status.as_u16(), head));
        }
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("Relay JSONの解釈に失敗: {}", e))?;
        return parse_relay_quote(&parsed);
    }
    Err("Relay HTTP 429: 再試行後もレート制限".to_string())
}

// ---- lead inflow JSON（2026-12-19 panel 提案）----
// 日次ダイジェスト時に、型② Yields差分・型④ TVL差分・RSS見出しを
// returns/inbox/YYYY-MM-DD.jsonl へ1行（1実行=1 JSON）追記する。
// panel へ渡す材料を機械可読にし、候補0件の日も「なぜ0件か」を
// missing_reason の固定1行で残す（欠損を無言にしない）。
// 出力先は LEAD_INBOX_DIR で変更可（PC実行時に ai-context-pack の
// returns/inbox を直接指せる）。LEAD_INBOX=0 で止める / LEAD_RSS=0 でRSSだけ止める。

// RSS 監視フィード（2026-12-06 検証済みの12件。rss_watch.py と同じ一覧）
const RSS_FEEDS: &[(&str, &str, &str)] = &[
    ("shinshin", "note", "https://note.com/shinshin_trade/rss"),
    ("Hoheto", "note", "https://note.com/hht/rss"),
    ("Ros", "note", "https://note.com/ros_1224/rss"),
    ("richwomanbtc", "note", "https://note.com/richwomanbtc/rss"),
    ("heppokoyaro", "note", "https://note.com/crypto_hepyar/rss"),
    ("タルミケイ", "note", "https://note.com/tarumikei/rss"),
    ("Shikimi", "note", "https://note.com/shikimi_crypto/rss"),
    ("Kashihara", "note", "https://note.com/kashihara1/rss"),
    ("purin", "note", "https://note.com/purinduke/rss"),
    ("UKI", "note", "https://note.com/uki_profit/rss"),
    ("塩辛botter", "zenn", "https://zenn.dev/kobao/feed"),
    ("ちゃま", "zenn", "https://zenn.dev/chamafoobar/feed"),
];
const RSS_PER_FEED_N: usize = 3; // フィードごとの見出し上限（重複は link で除去できる形）

fn xml_unescape(s: &str) -> String {
    let mut out = s
        .replace("<![CDATA[", "")
        .replace("]]>", "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'");
    // 数値文字参照 &#123; / &#x1F600; を解く（見出しの絵文字等）
    while let Some(start) = out.find("&#") {
        let Some(end_rel) = out[start..].find(';') else {
            break;
        };
        let end = start + end_rel;
        let body = &out[start + 2..end];
        let code = if let Some(hex) = body.strip_prefix('x').or_else(|| body.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            body.parse::<u32>().ok()
        };
        match code.and_then(char::from_u32) {
            Some(c) => out.replace_range(start..=end, &c.to_string()),
            None => break,
        }
    }
    out.replace("&amp;", "&").trim().to_string()
}

// <tag ...>...</tag> の中身を全部取り出す（属性付き開始タグも可）。
// RSS 2.0 / Atom の見出し抽出専用の軽量パーサ（依存を増やさない）。
fn extract_tag_blocks(xml: &str, tag: &str) -> Vec<String> {
    let open = format!("<{}", tag);
    let close = format!("</{}>", tag);
    let mut blocks = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start..];
        // <itemfoo> のような別タグを拾わない
        let next = after[open.len()..].chars().next();
        if !matches!(
            next,
            Some('>') | Some(' ') | Some('\t') | Some('\n') | Some('/')
        ) {
            rest = &after[open.len()..];
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        if after[..gt].ends_with('/') {
            rest = &after[gt + 1..];
            continue;
        }
        let inner_start = gt + 1;
        let Some(end_rel) = after[inner_start..].find(&close) else {
            break;
        };
        blocks.push(after[inner_start..inner_start + end_rel].to_string());
        rest = &after[inner_start + end_rel + close.len()..];
    }
    blocks
}

fn extract_tag_text(block: &str, tag: &str) -> Option<String> {
    extract_tag_blocks(block, tag)
        .into_iter()
        .next()
        .map(|s| xml_unescape(&s))
        .filter(|s| !s.is_empty())
}

// Atom の <link href="..."/> から href を取る
fn extract_atom_link(block: &str) -> Option<String> {
    let mut rest = block;
    while let Some(start) = rest.find("<link") {
        let after = &rest[start..];
        let Some(gt) = after.find('>') else { break };
        let tag = &after[..gt];
        if let Some(href_start) = tag.find("href=\"") {
            let href = &tag[href_start + 6..];
            if let Some(end) = href.find('"') {
                let url = xml_unescape(&href[..end]);
                if !url.is_empty() && !tag.contains("rel=\"self\"") {
                    return Some(url);
                }
            }
        }
        rest = &after[gt + 1..];
    }
    None
}

// RSS 2.0（item）と Atom（entry）の見出しを最大 limit 件取り出す。
// link の無い項目は捨てる（panel 材料として辿れないため）。
fn parse_rss_headlines(xml: &str, limit: usize) -> Vec<(String, String, Option<String>)> {
    let mut items = Vec::new();
    let item_blocks = extract_tag_blocks(xml, "item");
    if !item_blocks.is_empty() {
        for block in item_blocks {
            let title = extract_tag_text(&block, "title").unwrap_or_default();
            let Some(link) = extract_tag_text(&block, "link") else {
                continue;
            };
            let published = extract_tag_text(&block, "pubDate");
            items.push((title, link, published));
            if items.len() >= limit {
                break;
            }
        }
        return items;
    }
    for block in extract_tag_blocks(xml, "entry") {
        let title = extract_tag_text(&block, "title").unwrap_or_default();
        let Some(link) = extract_atom_link(&block) else {
            continue;
        };
        let published =
            extract_tag_text(&block, "published").or_else(|| extract_tag_text(&block, "updated"));
        items.push((title, link, published));
        if items.len() >= limit {
            break;
        }
    }
    items
}

async fn fetch_rss_headlines(client: &reqwest::Client) -> Value {
    let mut headlines: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut ok_feeds = 0usize;
    for (author, platform, url) in RSS_FEEDS {
        let result = client
            .get(*url)
            .header("User-Agent", "lead-scanner/0.1 (bot-fleet, dry-run)")
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await;
        match result {
            Ok(resp) if resp.status().is_success() => match resp.text().await {
                Ok(body) => {
                    let items = parse_rss_headlines(&body, RSS_PER_FEED_N);
                    if items.is_empty() {
                        errors.push(serde_json::json!({
                            "author": author, "platform": platform, "url": url,
                            "error": "⚠️見出しを抽出できない（形式変更の可能性）",
                        }));
                    } else {
                        ok_feeds += 1;
                        for (title, link, published) in items {
                            headlines.push(serde_json::json!({
                                "author": author, "platform": platform,
                                "title": title, "link": link, "published": published,
                            }));
                        }
                    }
                }
                Err(e) => errors.push(serde_json::json!({
                    "author": author, "platform": platform, "url": url,
                    "error": format!("⚠️本文の取得に失敗: {}", e),
                })),
            },
            Ok(resp) => errors.push(serde_json::json!({
                "author": author, "platform": platform, "url": url,
                "error": format!("⚠️HTTP {}", resp.status().as_u16()),
            })),
            Err(e) => errors.push(serde_json::json!({
                "author": author, "platform": platform, "url": url,
                "error": format!("⚠️HTTP取得に失敗: {}", e),
            })),
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let missing_reason = if headlines.is_empty() {
        Some(format!(
            "RSS見出し0件: {}フィード中{}件が取得失敗（欠損。0件を「新着なし」と読まない）",
            RSS_FEEDS.len(),
            errors.len()
        ))
    } else {
        None
    };
    serde_json::json!({
        "status": if errors.is_empty() { "ok" } else if headlines.is_empty() { "error" } else { "partial" },
        "feed_count": RSS_FEEDS.len(),
        "ok_feed_count": ok_feeds,
        "headline_count": headlines.len(),
        "headlines": headlines,
        "errors": errors,
        "missing_reason": missing_reason,
    })
}

fn disabled_section_json(reason: &str) -> Value {
    serde_json::json!({
        "status": "disabled",
        "candidate_count": 0,
        "candidates": [],
        "missing_reason": reason,
        "error": null,
    })
}

fn section_candidate_count(section: &Value) -> usize {
    section
        .get("candidate_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize
}

// 候補0件の日の欠損理由を固定1行で作る（改行なし・⚠️で取得失敗を区別）。
fn missing_reason_line(type2: &Value, type4: &Value, rss: &Value) -> String {
    let describe = |label: &str, section: &Value| -> String {
        let status = section
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        match status {
            "ok" => format!("{}通過0件（取得成功）", label),
            // 型④は Abstract 未測定等で常時 partial になりうるため、判定不能とは言わない
            "partial" => format!("{}候補0件（一部⚠️あり）", label),
            "disabled" => format!("{}無効化中", label),
            _ => format!("⚠️{}取得失敗のため判定不能", label),
        }
    };
    let rss_count = rss
        .get("headline_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let rss_errors = rss
        .get("errors")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let rss_part = if rss_errors > 0 {
        format!(
            "RSS見出し{}件（⚠️{}フィード取得失敗）",
            rss_count, rss_errors
        )
    } else {
        format!("RSS見出し{}件", rss_count)
    };
    format!(
        "候補0件: {} / {} / {}",
        describe("型②", type2),
        describe("型④", type4),
        rss_part
    )
}

// inbox へ追記する1実行分のレコードを組み立てる。
// candidate_total は型②+型④（RSS見出しは候補でなく材料なので別数え）。
// missing_reason は候補0件のときだけ固定1行、候補ありなら null。
fn build_inbox_record(
    date: &str,
    generated_at_unix: u64,
    digest_path: &str,
    type2: Value,
    type4: Value,
    rss: Value,
) -> Value {
    let candidate_total = section_candidate_count(&type2) + section_candidate_count(&type4);
    let missing_reason = if candidate_total == 0 {
        Some(missing_reason_line(&type2, &type4, &rss))
    } else {
        None
    };
    let mut warnings: Vec<String> = Vec::new();
    for (label, section) in [("型②", &type2), ("型④", &type4), ("RSS", &rss)] {
        // 意図的な無効化は欠損ではないので⚠️にしない（missing_reason には残る）
        if section.get("status").and_then(|v| v.as_str()) == Some("disabled") {
            continue;
        }
        if let Some(err) = section.get("error").and_then(|v| v.as_str()) {
            warnings.push(format!("⚠️{}: {}", label, err));
        }
        if let Some(reason) = section.get("missing_reason").and_then(|v| v.as_str()) {
            warnings.push(format!("⚠️{}: {}", label, reason));
        }
    }
    serde_json::json!({
        "schema_version": 1,
        "date": date,
        "generated_at_unix": generated_at_unix,
        "source": "lead-scanner",
        "digest_path": digest_path,
        "candidate_total": candidate_total,
        "missing_reason": missing_reason,
        "warnings": warnings,
        "type2_yields": type2,
        "type4_bridge_tvl": type4,
        "rss": rss,
    })
}

// returns/inbox/YYYY-MM-DD.jsonl へ1行追記する（同日再実行は行が増える）。
fn append_inbox_record(dir: &str, date: &str, record: &Value) -> Result<String, String> {
    use std::io::Write;
    fs::create_dir_all(dir).map_err(|e| format!("{} を作れませんでした: {}", dir, e))?;
    let path = format!("{}/{}.jsonl", dir.trim_end_matches('/'), date);
    let line = serde_json::to_string(record)
        .map_err(|e| format!("inbox レコードのJSON化に失敗: {}", e))?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{} を開けませんでした: {}", path, e))?;
    writeln!(file, "{}", line).map_err(|e| format!("{} 追記失敗: {}", path, e))?;
    Ok(path)
}

async fn section_type2(client: &reqwest::Client) -> (String, Value) {
    let mut out = String::new();
    out.push_str("## 型② インセンティブ乖離（DefiLlama Yields 報酬APY急変）\n\n");
    out.push_str(&format!(
        "フィルター: TVL ${}以上 / 報酬APY {}%以上 / APY {}%以下 / outlier除外 / |APY変化1日| {}pp以上。|変化|順に上位{}件。急上昇=インセンティブ開始直後、急低下=終了・退出圧力の候補。\n\n",
        YIELD_MIN_TVL_USD as u64, YIELD_MIN_REWARD_APY as u64, YIELD_MAX_APY as u64,
        YIELD_MIN_ABS_PCT1D_PP as u64, YIELD_TOP_N
    ));
    let error_json = |msg: &str| {
        serde_json::json!({
            "status": "error",
            "total_pools": null,
            "candidate_count": 0,
            "candidates": [],
            "missing_reason": format!("型②候補0件: ⚠️取得失敗のため判定不能（{}）", msg),
            "error": msg,
        })
    };
    let json = match fetch_json_retry(client, YIELDS_URL).await {
        Ok(body) => {
            let pools: Vec<YieldPool> = match body.get("data") {
                Some(data) => match serde_json::from_value(data.clone()) {
                    Ok(p) => p,
                    Err(e) => {
                        let msg = format!("Yields data の解釈に失敗: {}", e);
                        out.push_str(&format!("⚠️取得失敗: {}\n\n", msg));
                        return (out, error_json(&msg));
                    }
                },
                None => {
                    let msg = "Yields レスポンスに data が無い".to_string();
                    out.push_str(&format!("⚠️取得失敗: {}\n\n", msg));
                    return (out, error_json(&msg));
                }
            };
            let cands = yield_candidates(&pools);
            out.push_str(&format!(
                "全{}プール中、フィルター通過 {}件。\n\n",
                pools.len(),
                cands.len()
            ));
            if cands.is_empty() {
                out.push_str("候補なし（取得成功で0件。取得失敗ではない）。\n\n");
            } else {
                out.push_str("| チェーン | プロジェクト | シンボル | TVL$ | APY% | 基礎% | 報酬% | 報酬比率% | APY変化1日pp | 7日pp | 30日平均% | ステーブル |\n|---|---|---|---|---|---|---|---|---|---|---|---|\n");
                for p in cands.iter().take(YIELD_TOP_N) {
                    out.push_str(&format!(
                        "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                        escape_cell(&p.chain),
                        escape_cell(&p.project),
                        escape_cell(&p.symbol),
                        fmt_opt(p.tvl_usd, 0),
                        fmt_opt(p.apy, 1),
                        fmt_opt(p.apy_base, 1),
                        fmt_opt(p.apy_reward, 1),
                        fmt_opt(reward_share_pct(p), 0),
                        fmt_opt(p.apy_pct_1d, 1),
                        fmt_opt(p.apy_pct_7d, 1),
                        fmt_opt(p.apy_mean_30d, 1),
                        match p.stablecoin {
                            Some(true) => "はい",
                            Some(false) => "—",
                            None => "⚠️不明",
                        },
                    ));
                }
                out.push('\n');
            }
            let candidates: Vec<Value> = cands
                .iter()
                .take(YIELD_TOP_N)
                .map(|p| {
                    serde_json::json!({
                        "chain": p.chain,
                        "project": p.project,
                        "symbol": p.symbol,
                        "tvl_usd": p.tvl_usd,
                        "apy_pct": p.apy,
                        "apy_base_pct": p.apy_base,
                        "apy_reward_pct": p.apy_reward,
                        "reward_share_pct": reward_share_pct(p),
                        "apy_pct_1d_pp": p.apy_pct_1d,
                        "apy_pct_7d_pp": p.apy_pct_7d,
                        "apy_mean_30d_pct": p.apy_mean_30d,
                        "stablecoin": p.stablecoin,
                    })
                })
                .collect();
            serde_json::json!({
                "status": "ok",
                "total_pools": pools.len(),
                "candidate_count": cands.len(),
                "candidates": candidates,
                "missing_reason": if cands.is_empty() {
                    Some(format!("型②候補0件: 全{}プール取得成功でフィルター通過なし", pools.len()))
                } else { None },
                "error": null,
            })
        }
        Err(e) => {
            eprintln!("型② Yields 取得失敗: {}", e);
            out.push_str(&format!("⚠️取得失敗: {}\n\n", e));
            error_json(&e)
        }
    };
    (out, json)
}

async fn section_type4(client: &reqwest::Client) -> (String, Value) {
    let mut out = String::new();
    out.push_str("## 型④ ブリッジ遅延（新興L2 TVL急変 + Relay 出金非対称）\n\n");
    out.push_str(&format!(
        "監視{}チェーン。候補判定: |TVL1日| {}%以上 / |TVL7日| {}%以上 / 出金raw（新興→Base ${}）{}%以下 / 非対称（入金raw−出金raw）{}pp以上。公式ブリッジの出金遅延そのものは未測定で、見積もり目減りとfill時間が代理指標。DefiLlama bridges API は2026-12-19実測で503のためブリッジ出来高は使っていない。\n\n",
        BRIDGE_WATCHLIST.len(), BRIDGE_TVL_1D_CANDIDATE_PCT as u64,
        BRIDGE_TVL_7D_CANDIDATE_PCT as u64, BRIDGE_TRADE_USD as u64,
        BRIDGE_WITHDRAW_RAW_CANDIDATE_PCT, BRIDGE_ASYMMETRY_CANDIDATE_PP
    ));
    out.push_str("| チェーン | TVL $M | TVL1日% | TVL7日% | 入金raw%（Base→） | 出金raw%（→Base） | 非対称pp | 出金fill秒 | 判定・⚠️ |\n|---|---|---|---|---|---|---|---|---|\n");
    let mut relay_calls = 0usize;
    let mut rows: Vec<Value> = Vec::new();
    let mut candidate_count = 0usize;
    let mut warning_rows = 0usize;
    for watch in BRIDGE_WATCHLIST {
        let mut notes: Vec<String> = Vec::new();
        if !watch.note.is_empty() {
            notes.push(watch.note.to_string());
        }
        // チェーンTVL履歴
        let hist_url = format!(
            "{}/{}",
            LLAMA_HIST_TVL,
            watch.llama_name.replace(' ', "%20")
        );
        let (tvl_m, tvl_1d, tvl_7d) = match fetch_json_retry(client, &hist_url).await {
            Ok(body) => {
                let hist = parse_hist_tvl(&body);
                if hist.is_empty() {
                    notes.push("⚠️TVL履歴が空".to_string());
                    (None, None, None)
                } else {
                    if tvl_stale(&hist) {
                        notes.push("⚠️TVL停滞（直近7点同値、更新遅れの可能性）".to_string());
                    }
                    (
                        hist.last().map(|v| v / 1_000_000.0),
                        tvl_change_pct(&hist, 1),
                        tvl_change_pct(&hist, 7),
                    )
                }
            }
            Err(e) => {
                eprintln!("型④ {} TVL取得失敗: {}", watch.llama_name, e);
                notes.push(format!("⚠️TVL取得失敗: {}", e));
                (None, None, None)
            }
        };
        // Relay 見積もり（入金・出金）。未対応チェーンは未測定と明示する
        let (in_raw, out_raw, out_fill) = match (watch.chain_id, watch.usdc) {
            (Some(chain_id), Some(usdc)) => {
                let fetch = |from: u64, from_usdc: &'static str, to: u64, to_usdc: &'static str| {
                    let client = client.clone();
                    async move { fetch_relay_quote(&client, from, from_usdc, to, to_usdc).await }
                };
                // Relay 429 対策: 日次なので呼び出し間隔は10秒と広めに取る
                // （2026-12-19 VM実測では1500ms間隔でも後半が429になった）
                if relay_calls > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(10000)).await;
                }
                relay_calls += 1;
                let in_q = fetch(BASE_CHAIN_ID, BASE_USDC, chain_id, usdc).await;
                tokio::time::sleep(std::time::Duration::from_millis(10000)).await;
                relay_calls += 1;
                let out_q = fetch(chain_id, usdc, BASE_CHAIN_ID, BASE_USDC).await;
                let in_raw = match in_q {
                    Ok((raw, _)) => Some(raw),
                    Err(e) => {
                        notes.push(format!("⚠️入金見積もり失敗: {}", e));
                        None
                    }
                };
                let (out_raw, out_fill) = match out_q {
                    Ok((raw, fill)) => (Some(raw), fill),
                    Err(e) => {
                        notes.push(format!("⚠️出金見積もり失敗: {}", e));
                        (None, None)
                    }
                };
                (in_raw, out_raw, out_fill)
            }
            _ => {
                notes.push("⚠️見積もり未測定（Relay未対応）".to_string());
                (None, None, None)
            }
        };
        let asymmetry = match (in_raw, out_raw) {
            (Some(i), Some(o)) => Some(bridge_asymmetry_pp(i, o)),
            _ => None,
        };
        let reasons = bridge_candidate_reasons(tvl_1d, tvl_7d, out_raw, asymmetry);
        if !reasons.is_empty() {
            candidate_count += 1;
        }
        if notes.iter().any(|n| n.contains('⚠')) {
            warning_rows += 1;
        }
        rows.push(serde_json::json!({
            "chain": watch.llama_name,
            "tvl_usd_m": tvl_m,
            "tvl_1d_pct": tvl_1d,
            "tvl_7d_pct": tvl_7d,
            "in_raw_pct": in_raw,
            "out_raw_pct": out_raw,
            "asymmetry_pp": asymmetry,
            "out_fill_sec": out_fill,
            "candidate_reasons": reasons.clone(),
            "notes": notes.clone(),
        }));
        let verdict = if reasons.is_empty() {
            "—".to_string()
        } else {
            format!("候補: {}", reasons.join(" / "))
        };
        let note = if notes.is_empty() {
            verdict
        } else {
            format!("{}（{}）", verdict, notes.join(" / "))
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            watch.llama_name,
            fmt_opt(tvl_m, 2),
            fmt_opt(tvl_1d, 2),
            fmt_opt(tvl_7d, 2),
            fmt_opt(in_raw, 3),
            fmt_opt(out_raw, 3),
            fmt_opt(asymmetry, 3),
            fmt_opt(out_fill, 0),
            note,
        ));
    }
    out.push('\n');
    let json = serde_json::json!({
        "status": if warning_rows == 0 { "ok" } else { "partial" },
        "watch_count": BRIDGE_WATCHLIST.len(),
        "candidate_count": candidate_count,
        "warning_row_count": warning_rows,
        "rows": rows,
        "missing_reason": if candidate_count == 0 {
            Some(format!(
                "型④候補0件: 監視{}チェーン中⚠️行{}件（閾値未達と取得失敗を混同しない）",
                BRIDGE_WATCHLIST.len(), warning_rows
            ))
        } else { None },
        "error": null,
    });
    (out, json)
}

#[tokio::main]
async fn main() {
    let now = now_unix();
    let date = std::env::var("DIGEST_DATE").unwrap_or_else(|_| date_string(now));

    // 型② Yields は全プール一括（約11MB）のため、タイムアウトは60秒に広げる
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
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
    out.push_str("注意: 新規プールは詐欺・rug の巣でもある。候補は「見る価値」までで、素性チェックなしに実験化しない。\n");
    let axes_enabled = std::env::var("LEAD_AXES").map(|v| v != "0").unwrap_or(true);
    let axes_only = std::env::var("AXES_ONLY")
        .map(|v| v == "1")
        .unwrap_or(false);
    if axes_enabled {
        out.push_str("探索軸: 型①新規プール（下記ネットワーク別）に加え、型②報酬APY急変・型④新興L2ブリッジを末尾に付ける（2026-12-19 panel 手動拡張）。\n");
    }
    out.push('\n');

    let networks: &[&str] = if axes_only { &[] } else { &NETWORKS };
    for network in networks {
        let network = *network;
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
                            fetch_error: Some("トークンアドレスを特定できない".to_string()),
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

                let candidates: Vec<_> = checked.iter().filter(|(_, _, v)| !v.excluded).collect();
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
                let excluded: Vec<_> = checked.iter().filter(|(_, _, v)| v.excluded).collect();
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

    let (type2_json, type4_json) = if axes_enabled {
        let (text2, json2) = section_type2(&client).await;
        out.push_str(&text2);
        let (text4, json4) = section_type4(&client).await;
        out.push_str(&text4);
        (json2, json4)
    } else {
        (
            disabled_section_json("型②候補0件: LEAD_AXES=0 で無効化中"),
            disabled_section_json("型④候補0件: LEAD_AXES=0 で無効化中"),
        )
    };

    if let Err(e) = fs::create_dir_all("digests") {
        eprintln!("digests/ を作れませんでした: {}", e);
        std::process::exit(1);
    }
    let path = format!("digests/{}.md", date);

    // lead inflow JSON: 型②④差分＋RSS見出しを returns/inbox/ へ1行追記。
    // 失敗してもダイジェストは出すが、⚠️として本文と標準エラーに残す。
    let inbox_enabled = std::env::var("LEAD_INBOX")
        .map(|v| v != "0")
        .unwrap_or(true);
    if inbox_enabled {
        let rss_enabled = std::env::var("LEAD_RSS").map(|v| v != "0").unwrap_or(true);
        let rss_json = if rss_enabled {
            fetch_rss_headlines(&client).await
        } else {
            serde_json::json!({
                "status": "disabled",
                "feed_count": RSS_FEEDS.len(),
                "ok_feed_count": 0,
                "headline_count": 0,
                "headlines": [],
                "errors": [],
                "missing_reason": "RSS見出し0件: LEAD_RSS=0 で無効化中",
            })
        };
        let record = build_inbox_record(&date, now, &path, type2_json, type4_json, rss_json);
        let inbox_dir =
            std::env::var("LEAD_INBOX_DIR").unwrap_or_else(|_| "returns/inbox".to_string());
        match append_inbox_record(&inbox_dir, &date, &record) {
            Ok(inbox_path) => {
                out.push_str(&format!(
                    "lead inflow JSON: `{}` へ1行追記（候補{}件{}）。\n",
                    inbox_path,
                    record["candidate_total"],
                    record["missing_reason"]
                        .as_str()
                        .map(|r| format!("。{}", r))
                        .unwrap_or_default()
                ));
            }
            Err(e) => {
                eprintln!("⚠️lead inflow JSON 追記失敗: {}", e);
                out.push_str(&format!("⚠️lead inflow JSON 追記失敗: {}\n", e));
            }
        }
    }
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
        assert!(
            v.warnings.iter().any(|w| w.contains("⚠️")),
            "{:?}",
            v.warnings
        );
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

    fn yield_pool(json: &str) -> YieldPool {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn yield_filter_keeps_reward_surge_only() {
        let pools = vec![
            // 報酬主役・1日+60pp急上昇 → 候補
            yield_pool(
                r#"{"chain":"Solana","project":"p","symbol":"A","tvlUsd":150000,"apy":73.7,"apyBase":6.0,"apyReward":67.7,"apyPct1D":61.9,"apyPct7D":41.5,"apyMean30d":32.1,"stablecoin":false,"outlier":false}"#,
            ),
            // 報酬が小さい → 除外
            yield_pool(
                r#"{"chain":"Base","project":"p","symbol":"B","tvlUsd":500000,"apy":20.0,"apyBase":18.0,"apyReward":2.0,"apyPct1D":15.0,"outlier":false}"#,
            ),
            // 変化が小さい → 除外
            yield_pool(
                r#"{"chain":"Base","project":"p","symbol":"C","tvlUsd":500000,"apy":20.0,"apyBase":0.0,"apyReward":20.0,"apyPct1D":3.0,"outlier":false}"#,
            ),
            // outlier → 除外
            yield_pool(
                r#"{"chain":"Base","project":"p","symbol":"D","tvlUsd":500000,"apy":900.0,"apyBase":0.0,"apyReward":900.0,"apyPct1D":500.0,"outlier":true}"#,
            ),
            // TVL不足 → 除外
            yield_pool(
                r#"{"chain":"Base","project":"p","symbol":"E","tvlUsd":50000,"apy":50.0,"apyBase":0.0,"apyReward":50.0,"apyPct1D":-30.0,"outlier":false}"#,
            ),
            // 報酬急低下（インセンティブ終了型）→ 候補
            yield_pool(
                r#"{"chain":"Avalanche","project":"p","symbol":"F","tvlUsd":350000,"apy":8.6,"apyBase":0.0,"apyReward":8.6,"apyPct1D":-38.2,"outlier":false}"#,
            ),
        ];
        let cands = yield_candidates(&pools);
        let symbols: Vec<&str> = cands.iter().map(|p| p.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["A", "F"]); // |変化|順
        assert!((reward_share_pct(&cands[0]).unwrap() - 91.9).abs() < 0.1);
    }

    #[test]
    fn yield_missing_fields_are_not_candidates() {
        // apyPct1D 欠落は「変化なし」ではなく不明として候補にしない
        let pools = vec![yield_pool(
            r#"{"chain":"Base","project":"p","symbol":"X","tvlUsd":500000,"apy":50.0,"apyReward":50.0}"#,
        )];
        assert!(yield_candidates(&pools).is_empty());
        assert_eq!(fmt_opt(None, 1), "⚠️不明");
    }

    #[test]
    fn tvl_change_and_stale_detection() {
        let hist: Vec<f64> = vec![100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 110.0];
        assert!((tvl_change_pct(&hist, 1).unwrap() - 10.0).abs() < 0.001);
        assert!((tvl_change_pct(&hist, 7).unwrap() - 10.0).abs() < 0.001);
        assert!(!tvl_stale(&hist));
        let stale: Vec<f64> = vec![50.0; 10];
        assert!(tvl_stale(&stale));
        assert_eq!(tvl_change_pct(&[100.0], 1), None);
        assert_eq!(tvl_change_pct(&[0.0, 100.0], 1), None);
    }

    #[test]
    fn bridge_candidate_boundaries() {
        // 出金raw -0.25%ちょうど・非対称0.20ppちょうどは候補
        let r = bridge_candidate_reasons(Some(0.0), Some(0.0), Some(-0.25), Some(0.20));
        assert_eq!(r.len(), 2, "{:?}", r);
        // 平常値（入金-0.04 / 出金-0.08）では候補にならない
        let asym = bridge_asymmetry_pp(-0.04, -0.08);
        assert!(bridge_candidate_reasons(Some(1.0), Some(2.0), Some(-0.08), Some(asym)).is_empty());
        // TVL急変だけでも候補
        assert_eq!(
            bridge_candidate_reasons(Some(-12.0), None, None, None).len(),
            1
        );
        // 全て不明なら候補理由なし（⚠️は呼び出し側で明示する）
        assert!(bridge_candidate_reasons(None, None, None, None).is_empty());
    }

    #[test]
    fn relay_quote_parse_raw_and_fill() {
        let v: Value = serde_json::from_str(
            r#"{"details":{"currencyOut":{"amountFormatted":"64.85"},"timeEstimate":12}}"#,
        )
        .unwrap();
        let (raw, fill) = parse_relay_quote(&v).unwrap();
        assert!((raw - (-0.2308)).abs() < 0.001, "{}", raw);
        assert_eq!(fill, Some(12.0));
        let bad: Value = serde_json::from_str(r#"{"message":"UNSUPPORTED_CHAIN"}"#).unwrap();
        assert!(parse_relay_quote(&bad).is_err());
    }

    #[test]
    fn bridge_watchlist_shape() {
        assert_eq!(BRIDGE_WATCHLIST.len(), 7);
        // Abstract だけ見積もり未対応（未測定を明示する設計）
        let unmeasured: Vec<&str> = BRIDGE_WATCHLIST
            .iter()
            .filter(|w| w.chain_id.is_none() || w.usdc.is_none())
            .map(|w| w.llama_name)
            .collect();
        assert_eq!(unmeasured, vec!["Abstract"]);
    }

    #[test]
    fn rss_headlines_parse_rss2_and_atom() {
        let rss = r#"<?xml version="1.0"?><rss><channel>
            <title>channel title</title>
            <item><title><![CDATA[乖離 &amp; 検証]]></title><link>https://example.com/1</link><pubDate>Sat, 19 Dec 2026 00:00:00 GMT</pubDate></item>
            <item><title>linkなし</title></item>
            <item><title>2件目 &#x1F600;</title><link>https://example.com/2</link></item>
            </channel></rss>"#;
        let items = parse_rss_headlines(rss, 3);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].0, "乖離 & 検証");
        assert_eq!(items[0].1, "https://example.com/1");
        assert!(items[0].2.is_some());
        assert_eq!(items[1].0, "2件目 😀");

        let atom = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom">
            <entry><title>Atom記事</title><link rel="self" href="https://example.com/feed"/><link rel="alternate" href="https://example.com/a"/><updated>2026-12-19T00:00:00Z</updated></entry>
            </feed>"#;
        let items = parse_rss_headlines(atom, 3);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].1, "https://example.com/a");
        assert_eq!(items[0].2.as_deref(), Some("2026-12-19T00:00:00Z"));
    }

    #[test]
    fn inbox_zero_candidates_has_fixed_missing_reason_line() {
        let type2 = serde_json::json!({
            "status": "ok", "candidate_count": 0, "candidates": [],
            "missing_reason": "型②候補0件: 全100プール取得成功でフィルター通過なし", "error": null,
        });
        let type4 = serde_json::json!({
            "status": "partial", "candidate_count": 0, "rows": [],
            "missing_reason": "型④候補0件: 監視7チェーン中⚠️行1件", "error": null,
        });
        let rss = serde_json::json!({
            "status": "partial", "headline_count": 5, "headlines": [],
            "errors": [{"author": "x", "error": "⚠️HTTP 500"}],
            "missing_reason": null,
        });
        let record =
            build_inbox_record("2026-12-19", 1, "digests/2026-12-19.md", type2, type4, rss);
        assert_eq!(record["candidate_total"], 0);
        let reason = record["missing_reason"].as_str().unwrap();
        assert!(!reason.contains('\n'), "固定1行であること: {}", reason);
        assert!(
            reason.starts_with("候補0件: 型②通過0件（取得成功）"),
            "{}",
            reason
        );
        assert!(reason.contains("型④候補0件（一部⚠️あり）"), "{}", reason);
        assert!(
            reason.contains("RSS見出し5件（⚠️1フィード取得失敗）"),
            "{}",
            reason
        );
        // セクション側の欠損理由も warnings に⚠️付きで残る
        assert_eq!(record["warnings"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn inbox_with_candidates_has_no_missing_reason() {
        let type2 = serde_json::json!({
            "status": "ok", "candidate_count": 2, "candidates": [{}, {}],
            "missing_reason": null, "error": null,
        });
        let type4 = disabled_section_json("型④候補0件: LEAD_AXES=0 で無効化中");
        let rss = serde_json::json!({
            "status": "ok", "headline_count": 0, "headlines": [], "errors": [],
            "missing_reason": null,
        });
        let record =
            build_inbox_record("2026-12-19", 1, "digests/2026-12-19.md", type2, type4, rss);
        assert_eq!(record["candidate_total"], 2);
        assert!(record["missing_reason"].is_null());
        // 無効化中セクションは⚠️警告にしない
        assert!(record["warnings"].as_array().unwrap().is_empty());
    }

    #[test]
    fn inbox_append_creates_jsonl_and_appends() {
        let dir = std::env::temp_dir().join(format!("lead-inbox-test-{}", std::process::id()));
        let dir_str = dir.to_string_lossy().to_string();
        let _ = fs::remove_dir_all(&dir);
        let record = serde_json::json!({"date": "2026-12-19", "candidate_total": 0});
        let path = append_inbox_record(&dir_str, "2026-12-19", &record).unwrap();
        append_inbox_record(&dir_str, "2026-12-19", &record).unwrap();
        let body = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in lines {
            let parsed: Value = serde_json::from_str(line).unwrap();
            assert_eq!(parsed["candidate_total"], 0);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
