// 実験024: 祝日/メンテ前後の LST ペッグ乖離監視（型③ 時間帯・休場乖離）
// wstETH / weETH（Ethereum / Arbitrum / Base、計6ペア）について、$65（約¥10,000）
// 相当の WETH で Paraswap quote により買い、出口込み往復 net を測る。
// 型③の仮説: 祝日・年末年始・取引所/プロトコルのメンテ前後は裁定資本・
// マーケットメイカー・償還オペレーションが薄くなり、LST の DEX 価格が
// 参照レートから乖離しやすい。窓の前（pre）・最中（during）・後（post）を
// 区別して記録し、合格判定は窓内の行だけに限定する（窓外は比較用の基準分布）。
//   raw_spread_pct     = (参照レート - 買いquote の実効レート) / 参照レート * 100
//                        参照レート = DefiLlama coins の LST価格 / ETH価格（市場参照）
//   roundtrip_net_pct  = (売り戻しWETH / 開始WETH - 1) * 100 - ガス2tx%（pool_quote 出口）
//   redemption_net_pct = 参照レート評価 - 償還手数料前提 - 拘束コスト前提 - 買いガス%
//                        （償還見積出口。手数料/拘束は前提値、DESIGN の留保参照）
//   net_pct            = 上記2出口のうち大きい方。合格判定はこれ（出口込み）。
//                        exit_type 列にどちらの出口で成立したかを必ず記録する
// 教訓（exp-001/005/009/011）: 入口の割安は出口で消える。quote 差では判定しない。
// 推計を含むため raw_spread_pct と source_type を全行併記（2026-12-19 panel 改善）。
// 429対策は exp-011 と同形式: quote 間隔4000ms＋ペア別サーキットブレーカー
// （連続429で一時停止→定期プローブ）＋429直後バックオフ15秒。停止中の行は
// error 列に skipped と明記し、実APIエラー率とは分けて数える。
// 祝日/メンテ窓の定義は DESIGN.md「窓の定義」が正本。祝日は内蔵カレンダー
// （2027-02-23 まで。以降は calendar_stale=1 を立てて祝日判定を止める）、
// メンテ窓は MAINTENANCE_WINDOWS 環境変数で公式告知から事前宣言する。
// 読み取り専用・dry-run。鍵・発注コードなし。
// 使い方: cargo run --release（既定 4032回 × 300秒 = 14日分。
//         動作確認は ROUNDS=2 INTERVAL_SEC=5）
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PARASWAP_BASE: &str = "https://api.paraswap.io/prices/";
const LLAMA_COINS: &str = "https://coins.llama.fi/prices/current";
const TRADE_USD: f64 = 65.0; // ¥10,000 相当
const DEFAULT_THRESHOLD_PCT: f64 = 0.35; // 合格の形: 窓内で出口込み net +0.35%以上
const EPISODE_GAP_SEC: u64 = 3600; // 同一ペアの qualified 間隔がこれ超で別エピソード
const DEFAULT_PRE_HOURS: u64 = 24; // 窓の前フェーズ（env PRE_HOURS）
const DEFAULT_POST_HOURS: u64 = 24; // 窓の後フェーズ（env POST_HOURS）
                                    // 償還見積の前提値（実測ではない。env で上書き可。DESIGN の留保参照）
const DEFAULT_REDEMPTION_FEE_PCT: f64 = 0.10; // 償還手数料前提 %
const DEFAULT_LOCK_DAYS: f64 = 7.0; // 償還キュー拘束日数前提
const DEFAULT_OPPORTUNITY_APY_PCT: f64 = 4.0; // 拘束中の機会コスト年率前提 %

// Paraswap 429 対策（env で上書き可）: QUOTE_INTERVAL_MS /
// PARASWAP_429_TRIP / PARASWAP_COOLDOWN_ROUNDS / PARASWAP_429_BACKOFF_MS
const DEFAULT_QUOTE_INTERVAL_MS: u64 = 4000; // 旧1500ms。初夜429率13.6%を受け延長
const DEFAULT_429_TRIP: u64 = 3; // 連続429この回数でペアを一時停止
const DEFAULT_COOLDOWN_ROUNDS: u64 = 6; // 停止ラウンド数（300秒間隔で約30分）後に1回プローブ
const DEFAULT_429_BACKOFF_MS: u64 = 15000; // 429直後、次の quote 前に追加で待つ

const CSV_HEADER: &str = "timestamp,pair,chain,network,window_type,window_phase,\
window_label,hrs_to_start,hrs_since_end,calendar_stale,ref_eth_usd,ref_lst_usd,\
ref_rate_eth,start_weth,lst_amount,implied_rate_eth,raw_spread_pct,entry_net_pct,\
back_weth,gas_buy_usd,gas_sell_usd,gas_usd,roundtrip_net_pct,redemption_net_pct,\
net_pct,exit_type,source_type,above_threshold,qualified,episode_first,error";
const SOURCE_TYPE: &str = "pool_quote+redemption_est+market_ref";

struct Pair {
    id: &'static str,
    chain: &'static str,
    network: u64,            // Paraswap network id
    weth: &'static str,      // 18桁
    lst: &'static str,       // 18桁（全対象 DefiLlama coins で確認、DESIGN 参照）
    llama_key: &'static str, // DefiLlama coins の参照価格キー（mainnet アドレス）
}

// 対象6ペア（wstETH / weETH × Ethereum / Arbitrum / Base）。アドレス・桁数は
// exp-011 で 2026-12-19 に検証済みのものをそのまま使う。ezETH / rsETH は
// 流動性が薄く往復の滑りが支配的だったため本実験では対象外（DESIGN 参照）
const PAIRS: &[Pair] = &[
    Pair {
        id: "eth-weeth",
        chain: "ethereum",
        network: 1,
        weth: "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        lst: "0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
        llama_key: "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
    },
    Pair {
        id: "arb-weeth",
        chain: "arbitrum",
        network: 42161,
        weth: "0x82af49447d8a07e3bd95bd0d56f35241523fbab1",
        lst: "0x35751007a407ca6feffe80b3cb397736d2cf4dbe",
        llama_key: "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
    },
    Pair {
        id: "base-weeth",
        chain: "base",
        network: 8453,
        weth: "0x4200000000000000000000000000000000000006",
        lst: "0x04c0599ae5a44757c0af6f9ec3b93da8976c150a",
        llama_key: "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee",
    },
    Pair {
        id: "eth-wsteth",
        chain: "ethereum",
        network: 1,
        weth: "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2",
        lst: "0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0",
        llama_key: "ethereum:0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0",
    },
    Pair {
        id: "arb-wsteth",
        chain: "arbitrum",
        network: 42161,
        weth: "0x82af49447d8a07e3bd95bd0d56f35241523fbab1",
        lst: "0x5979d7b546e38e414f7e9822514be443a4800529",
        llama_key: "ethereum:0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0",
    },
    Pair {
        id: "base-wsteth",
        chain: "base",
        network: 8453,
        weth: "0x4200000000000000000000000000000000000006",
        lst: "0xc1cba3fcea344f92d9239c08c0568f6f2f0ee452",
        llama_key: "ethereum:0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0",
    },
];

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
fn env_str(key: &str, default: &str) -> String {
    // テスト用に API base を差し替え可能にする（既定は本番 URL）
    std::env::var(key).unwrap_or_else(|_| default.to_string())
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

// ---- 純粋計算（テスト対象） ----

/// 買い quote の実効レート（LST 1枚あたり何 ETH か）
fn implied_rate_eth(start_weth: f64, lst_amount: f64) -> f64 {
    start_weth / lst_amount
}

/// raw_spread: 参照レート比で買いが何%割安か（正 = ディスカウント）
fn raw_spread_pct(ref_rate_eth: f64, implied_rate_eth: f64) -> f64 {
    (ref_rate_eth - implied_rate_eth) / ref_rate_eth * 100.0
}

/// entry_net: 参照レートで評価した入口の得（買いガス控除後）
fn entry_net_pct(start_weth: f64, lst_amount: f64, ref_rate_eth: f64, gas_buy_usd: f64) -> f64 {
    (lst_amount * ref_rate_eth / start_weth - 1.0) * 100.0 - gas_buy_usd / TRADE_USD * 100.0
}

/// roundtrip_net: pool_quote 出口（買って即売り戻し、ガス2tx控除後）。
fn roundtrip_net_pct(start_weth: f64, back_weth: f64, gas_buy_usd: f64, gas_sell_usd: f64) -> f64 {
    (back_weth / start_weth - 1.0) * 100.0 - (gas_buy_usd + gas_sell_usd) / TRADE_USD * 100.0
}

/// redemption_net: 償還見積出口。参照レートで償還できると仮定し、償還手数料・
/// 拘束コスト（前提値）と買いガスを引く。参照は市場価格であり償還レート
/// そのものではない（DESIGN の留保）。exit_type で必ず区別して記録する。
fn redemption_net_pct(
    start_weth: f64,
    lst_amount: f64,
    ref_rate_eth: f64,
    gas_buy_usd: f64,
    fee_pct: f64,
    lock_cost_pct: f64,
) -> f64 {
    (lst_amount * ref_rate_eth / start_weth - 1.0) * 100.0
        - fee_pct
        - lock_cost_pct
        - gas_buy_usd / TRADE_USD * 100.0
}

/// net_pct（判定値）: 取れる出口のうち大きい方と、その出口種別。
/// どちらも取れなければ (None, "none")。0 で埋めない。
fn best_exit_net(roundtrip: Option<f64>, redemption: Option<f64>) -> (Option<f64>, &'static str) {
    match (roundtrip, redemption) {
        (Some(r), Some(d)) if d > r => (Some(d), "redemption_est"),
        (Some(r), _) => (Some(r), "pool_quote"),
        (None, Some(d)) => (Some(d), "redemption_est"),
        (None, None) => (None, "none"),
    }
}

/// エピソード判定: 同一ペアで前回 qualified から EPISODE_GAP_SEC 超空いた
/// qualified 行が新しいエピソードの先頭。集計は行数でなくエピソード数
/// （合格の形: 週2エピソード）。DESIGN.md 参照。
fn is_episode_first(last_qualified_ts: Option<u64>, ts: u64) -> bool {
    last_qualified_ts
        .map(|last| ts.saturating_sub(last) > EPISODE_GAP_SEC)
        .unwrap_or(true)
}

// ---- 祝日/メンテ窓（定義の正本は DESIGN.md「窓の定義」） ----

/// 西暦日付 -> Unix epoch からの日数（Howard Hinnant の days_from_civil）。
fn days_from_civil(y: i64, m: u64, d: u64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// 内蔵祝日カレンダー: (年, 月, 日, ラベル, UTCオフセット時間)。
/// JP は JST (+9)、US は EST (-5。対象期間 12〜2月は冬時間で固定)。
/// 2026-12-25〜2027-02-23 のみ収録。これより先は calendar_stale として
/// 祝日判定を止める（古いカレンダーで「窓なし」と誤読させない）。
const HOLIDAYS: &[(i64, u64, u64, &str, i64)] = &[
    (2026, 12, 25, "us_christmas", -5),
    (2026, 12, 31, "jp_bank_year_end", 9),
    (2027, 1, 1, "jp_new_year", 9),
    (2027, 1, 1, "us_new_year", -5),
    (2027, 1, 2, "jp_bank_new_year", 9),
    (2027, 1, 3, "jp_bank_new_year", 9),
    (2027, 1, 11, "jp_coming_of_age", 9),
    (2027, 1, 18, "us_mlk_day", -5),
    (2027, 2, 11, "jp_foundation_day", 9),
    (2027, 2, 15, "us_presidents_day", -5),
    (2027, 2, 23, "jp_emperor_birthday", 9),
];

/// カレンダー有効期限（2027-02-24 00:00 JST）。以降は stale。
fn calendar_valid_until_unix() -> u64 {
    (days_from_civil(2027, 2, 24) * 86400 - 9 * 3600) as u64
}

struct MaintWindow {
    label: String,
    start: u64,
    end: u64,
}

/// MAINTENANCE_WINDOWS="label:start_unix:end_unix;label2:..." を解釈する。
/// 公式告知から事前宣言する運用（DESIGN 参照）。壊れた要素は数えて返す
/// （黙って落とさず、起動時に警告表示する）。
fn parse_maintenance_windows(spec: &str) -> (Vec<MaintWindow>, usize) {
    let mut out = Vec::new();
    let mut invalid = 0usize;
    for part in spec.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let fields: Vec<&str> = part.split(':').collect();
        let parsed = if fields.len() == 3 && !fields[0].is_empty() && !fields[0].contains(',') {
            match (fields[1].parse::<u64>(), fields[2].parse::<u64>()) {
                (Ok(start), Ok(end)) if end > start => Some(MaintWindow {
                    label: fields[0].to_string(),
                    start,
                    end,
                }),
                _ => None,
            }
        } else {
            None
        };
        match parsed {
            Some(w) => out.push(w),
            None => invalid += 1,
        }
    }
    (out, invalid)
}

struct WindowInfo {
    kind: &'static str,  // holiday / maintenance / weekend / none
    phase: &'static str, // pre / during / post / none
    label: String,
    hrs_to_start: Option<f64>,  // pre のとき開始までの時間
    hrs_since_end: Option<f64>, // post のとき終了からの時間
    calendar_stale: bool,
}

impl WindowInfo {
    /// 合格判定の対象になる窓か（祝日/メンテの pre/during/post のみ。
    /// 週末は比較用の基準タグであり対象外。DESIGN 参照）。
    fn eligible(&self) -> bool {
        self.kind == "holiday" || self.kind == "maintenance"
    }
}

/// 時刻 ts がどの窓のどのフェーズか判定する。
/// 優先順位: during > pre/post、同フェーズ内では maintenance > holiday、
/// 次に窓までの距離が近い方。どの窓にも入らなければ JST 週末タグ、
/// それも無ければ none。pre/post の幅は引数で渡す（env PRE_HOURS/POST_HOURS）。
fn classify_window(
    ts: u64,
    maintenance: &[MaintWindow],
    pre_sec: u64,
    post_sec: u64,
) -> WindowInfo {
    let stale = ts >= calendar_valid_until_unix();
    // 候補: (フェーズ順位, 種別順位, 距離秒, kind, phase, label, start, end)
    let mut candidates: Vec<(u8, u8, u64, &'static str, &'static str, String, u64, u64)> =
        Vec::new();
    let mut consider = |kind: &'static str, label: String, start: u64, end: u64| {
        let kind_rank = if kind == "maintenance" { 0 } else { 1 };
        if ts >= start && ts < end {
            candidates.push((0, kind_rank, 0, kind, "during", label, start, end));
        } else if ts < start && start - ts <= pre_sec {
            candidates.push((1, kind_rank, start - ts, kind, "pre", label, start, end));
        } else if ts >= end && ts - end <= post_sec {
            candidates.push((1, kind_rank, ts - end, kind, "post", label, start, end));
        }
    };
    for w in maintenance {
        consider("maintenance", w.label.clone(), w.start, w.end);
    }
    if !stale {
        for &(y, m, d, label, offset_h) in HOLIDAYS {
            let start = (days_from_civil(y, m, d) * 86400 - offset_h * 3600) as u64;
            consider("holiday", label.to_string(), start, start + 86400);
        }
    }
    candidates.sort_by_key(|c| (c.0, c.1, c.2));
    if let Some((_, _, _, kind, phase, label, start, end)) = candidates.into_iter().next() {
        return WindowInfo {
            kind,
            phase,
            label,
            hrs_to_start: if phase == "pre" {
                Some((start - ts) as f64 / 3600.0)
            } else {
                None
            },
            hrs_since_end: if phase == "post" {
                Some((ts - end) as f64 / 3600.0)
            } else {
                None
            },
            calendar_stale: stale,
        };
    }
    // JST 週末（比較用タグ。合格判定の対象ではない）
    let jst_days = (ts as i64 + 9 * 3600).div_euclid(86400);
    let weekday = (jst_days + 4).rem_euclid(7); // 0=日 .. 6=土（epoch 木曜起点）
    if weekday == 0 || weekday == 6 {
        return WindowInfo {
            kind: "weekend",
            phase: "during",
            label: "weekend_jst".to_string(),
            hrs_to_start: None,
            hrs_since_end: None,
            calendar_stale: stale,
        };
    }
    WindowInfo {
        kind: "none",
        phase: "none",
        label: String::new(),
        hrs_to_start: None,
        hrs_since_end: None,
        calendar_stale: stale,
    }
}

/// ペア別サーキットブレーカー（Paraswap 429 対策、exp-010/012 と同形式）。
/// 連続429が trip 回に達したペアは cooldown ラウンド停止し、その後
/// 1回だけプローブする。プローブ成功で通常復帰、再び429なら再停止。
/// 429 を出し続けるペアを叩き続けず、他ペアの測定と API 枠を守るための仕組み。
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

/// DefiLlama coins 参照価格（ETH + LST 4種）を1回で取る。キー -> USD価格
fn parse_llama_prices(body: &Value) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    if let Some(coins) = body["coins"].as_object() {
        for (key, v) in coins {
            if let Some(price) = parse_f64(&v["price"]) {
                out.insert(key.clone(), price);
            }
        }
    }
    out
}

async fn fetch_ref_prices(client: &reqwest::Client) -> Result<HashMap<String, f64>, String> {
    let mut keys: Vec<&str> = vec!["coingecko:ethereum"];
    for p in PAIRS {
        if !keys.contains(&p.llama_key) {
            keys.push(p.llama_key);
        }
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

struct Quote {
    dest_amount: f64, // 18桁トークンの枚数（人間単位）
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
        dest_amount: dest_raw / 1e18,
        gas_usd: parse_f64(&route["gasCostUSD"]).unwrap_or(0.0),
    })
}

/// Paraswap 実行 quote（18桁 -> 18桁）。amount は人間単位。
async fn fetch_quote(
    client: &reqwest::Client,
    network: u64,
    src: &str,
    dest: &str,
    amount: f64,
) -> Result<Quote, String> {
    let amount_raw = (amount * 1e18) as u128;
    let base = env_str("PARASWAP_BASE_URL", PARASWAP_BASE);
    let url = format!(
        "{base}?srcToken={src}&destToken={dest}&amount={amount_raw}\
         &srcDecimals=18&destDecimals=18&side=SELL&network={network}"
    );
    let body = get_json(client, &url).await?;
    parse_paraswap(&body)
}

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 4032); // 14日 × 288回/日
    let interval_sec = env_u64("INTERVAL_SEC", 300);
    let threshold = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let quote_interval_ms = env_u64("QUOTE_INTERVAL_MS", DEFAULT_QUOTE_INTERVAL_MS);
    let trip_429 = env_u64("PARASWAP_429_TRIP", DEFAULT_429_TRIP).max(1);
    let cooldown_rounds = env_u64("PARASWAP_COOLDOWN_ROUNDS", DEFAULT_COOLDOWN_ROUNDS);
    let backoff_429_ms = env_u64("PARASWAP_429_BACKOFF_MS", DEFAULT_429_BACKOFF_MS);
    let pre_sec = env_u64("PRE_HOURS", DEFAULT_PRE_HOURS) * 3600;
    let post_sec = env_u64("POST_HOURS", DEFAULT_POST_HOURS) * 3600;
    let redemption_fee_pct = env_f64("REDEMPTION_FEE_PCT", DEFAULT_REDEMPTION_FEE_PCT);
    let lock_days = env_f64("LOCK_DAYS", DEFAULT_LOCK_DAYS);
    let opportunity_apy_pct = env_f64("OPPORTUNITY_APY_PCT", DEFAULT_OPPORTUNITY_APY_PCT);
    let lock_cost_pct = lock_days * opportunity_apy_pct / 365.0;
    // メンテ窓は公式告知から事前宣言する（未宣言ならメンテ脚は不活性。
    // その旨を起動時に表示し、CSV の window_type にも出ないことで分かる）
    let (maintenance, maint_invalid) =
        parse_maintenance_windows(&env_str("MAINTENANCE_WINDOWS", ""));
    if maint_invalid > 0 {
        eprintln!(
            "警告: MAINTENANCE_WINDOWS の壊れた要素 {maint_invalid} 件を無視しました \
             (形式 label:start_unix:end_unix;...)"
        );
    }

    let _ = fs::create_dir_all("data");
    let path = format!("data/run-{}.csv", now_unix());
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("csv open");
    let _ = writeln!(file, "{CSV_HEADER}");
    println!(
        "exp-024 holiday-maintenance-lst-peg: rounds={rounds} interval={interval_sec}s \
         threshold={threshold}% trade=${TRADE_USD} quote_interval={quote_interval_ms}ms \
         paraswap_429_trip={trip_429} paraswap_cooldown={cooldown_rounds}rounds \
         paraswap_429_backoff={backoff_429_ms}ms pre={}h post={}h \
         redemption_fee={redemption_fee_pct}% lock_cost={lock_cost_pct:.4}% \
         maintenance_windows={} -> {path}",
        pre_sec / 3600,
        post_sec / 3600,
        maintenance.len()
    );
    if maintenance.is_empty() {
        println!("注意: メンテ窓未宣言（MAINTENANCE_WINDOWS 空）。祝日窓のみで判定します");
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("holiday-maintenance-lst-peg/0.1")
        .build()
        .expect("client");

    // エピソード追跡: pair id -> 前回 qualified 時刻。EPISODE_GAP_SEC 超
    // 空いた qualified が新しいエピソードの先頭（episode_first=1）
    let mut last_qualified: HashMap<&'static str, u64> = HashMap::new();
    let mut episodes_total: u64 = 0;
    // ペア別サーキットブレーカー（Paraswap 429 対策）
    let mut circuits: HashMap<&'static str, RouteCircuit> = HashMap::new();
    // 429 直後に次の quote 前へ追加する待ち時間（1回だけ適用して消す）
    let mut pending_backoff_ms: u64 = 0;
    // サイズ決め用 ETH 価格。参照取得失敗時は直近値を流用し error 列に明記する
    let mut last_eth_usd: Option<f64> = None;

    for round in 1..=rounds {
        let ts = now_unix();
        let window = classify_window(ts, &maintenance, pre_sec, post_sec);
        let (ref_prices, ref_err) = match fetch_ref_prices(&client).await {
            Ok(p) => (p, String::new()),
            Err(e) => (HashMap::new(), format!("ref: {e}")),
        };
        let eth_usd = ref_prices
            .get("coingecko:ethereum")
            .copied()
            .or(last_eth_usd);
        if let Some(p) = ref_prices.get("coingecko:ethereum") {
            last_eth_usd = Some(*p);
        }

        let mut qualified_now: Vec<&'static str> = Vec::new();
        let mut errors = 0usize;
        let mut skipped = 0usize;
        let mut best_line = String::new();
        let mut best_net = f64::MIN;

        for pair in PAIRS {
            let fmt = |v: Option<f64>, prec: usize| match v {
                Some(x) => format!("{x:.prec$}"),
                None => String::new(),
            };
            let ref_lst_usd = ref_prices.get(pair.llama_key).copied();
            let ref_eth_usd = ref_prices.get("coingecko:ethereum").copied();
            let ref_rate = match (ref_lst_usd, ref_eth_usd) {
                (Some(l), Some(e)) if e > 0.0 => Some(l / e),
                _ => None,
            };

            // ETH 価格が一度も取れていないと $65 サイズが決められない。
            // 0 で埋めず error 行として残す
            let Some(eth_price) = eth_usd else {
                errors += 1;
                let err = format!("no eth price yet; {ref_err}").replace(',', ";");
                let mut cols: Vec<String> = vec![
                    ts.to_string(),
                    pair.id.to_string(),
                    pair.chain.to_string(),
                    pair.network.to_string(),
                    window.kind.to_string(),
                    window.phase.to_string(),
                    window.label.clone(),
                    fmt(window.hrs_to_start, 2),
                    fmt(window.hrs_since_end, 2),
                    if window.calendar_stale {
                        "1".into()
                    } else {
                        "0".into()
                    },
                ];
                cols.resize(26, String::new()); // 価格〜exit_type は空欄（0で偽装しない）
                cols.push(SOURCE_TYPE.to_string());
                cols.push("0".into()); // above_threshold
                cols.push("0".into()); // qualified
                cols.push("0".into()); // episode_first
                cols.push(err);
                let _ = writeln!(file, "{}", cols.join(","));
                continue;
            };
            let start_weth = TRADE_USD / eth_price;

            // 買い quote -> 売り戻し quote（出口込み）。429 対策:
            // 間隔延長＋429直後バックオフ＋ペア別サーキットブレーカー
            let (mut lst_amount, mut gas_buy, mut back_weth, mut gas_sell) =
                (None, None, None, None);
            let mut quote_err = String::new();
            let circuit = circuits.entry(pair.id).or_default();
            if circuit.should_skip(round) {
                // 意図的停止。APIエラーと区別できるよう skipped と明記する
                // （summary.py は error 列が skipped: で始まる行を別計数する）
                quote_err = format!(
                    "skipped: paraswap circuit open (429 x{trip_429}; probe at round {})",
                    circuit.skip_until_round
                );
            } else {
                tokio::time::sleep(Duration::from_millis(
                    quote_interval_ms + pending_backoff_ms,
                ))
                .await;
                pending_backoff_ms = 0;
                let buy = fetch_quote(&client, pair.network, pair.weth, pair.lst, start_weth).await;
                match buy {
                    Ok(b) => {
                        lst_amount = Some(b.dest_amount);
                        gas_buy = Some(b.gas_usd);
                        tokio::time::sleep(Duration::from_millis(quote_interval_ms)).await;
                        match fetch_quote(&client, pair.network, pair.lst, pair.weth, b.dest_amount)
                            .await
                        {
                            Ok(s) => {
                                back_weth = Some(s.dest_amount);
                                gas_sell = Some(s.gas_usd);
                            }
                            Err(e) => quote_err = format!("sell quote: {e}"),
                        }
                    }
                    Err(e) => quote_err = format!("buy quote: {e}"),
                }
                // 買い・売りどちらで出てもペア単位で429を数える
                let hit_429 = is_http_429(&quote_err);
                circuit.record(round, hit_429, trip_429, cooldown_rounds);
                if hit_429 {
                    pending_backoff_ms = backoff_429_ms;
                }
            }

            let implied = lst_amount.map(|l| implied_rate_eth(start_weth, l));
            let raw_spread = match (ref_rate, implied) {
                (Some(r), Some(i)) => Some(raw_spread_pct(r, i)),
                _ => None,
            };
            let entry_net = match (lst_amount, ref_rate, gas_buy) {
                (Some(l), Some(r), Some(g)) => Some(entry_net_pct(start_weth, l, r, g)),
                _ => None,
            };
            let roundtrip_net = match (back_weth, gas_buy, gas_sell) {
                (Some(back), Some(gb), Some(gs)) => {
                    Some(roundtrip_net_pct(start_weth, back, gb, gs))
                }
                _ => None,
            };
            let redemption_net = match (lst_amount, ref_rate, gas_buy) {
                (Some(l), Some(r), Some(g)) => Some(redemption_net_pct(
                    start_weth,
                    l,
                    r,
                    g,
                    redemption_fee_pct,
                    lock_cost_pct,
                )),
                _ => None,
            };
            let (net_pct, exit_type) = best_exit_net(roundtrip_net, redemption_net);
            let gas_total = match (gas_buy, gas_sell) {
                (Some(a), Some(b)) => Some(a + b),
                _ => gas_buy,
            };

            // 閾値超えと合格は分ける: 窓外の閾値超えは above_threshold に
            // 記録するが qualified にはしない（型③の仮説は窓内だけが対象）
            let above_threshold = net_pct.map(|n| n >= threshold).unwrap_or(false);
            let qualified = above_threshold && window.eligible();
            let episode_first = if qualified {
                let first = is_episode_first(last_qualified.get(pair.id).copied(), ts);
                last_qualified.insert(pair.id, ts);
                if first {
                    episodes_total += 1;
                }
                first
            } else {
                false
            };
            if qualified {
                qualified_now.push(pair.id);
            }
            if let Some(n) = net_pct {
                if n > best_net {
                    best_net = n;
                    best_line = format!(
                        "top {} net {:+.3}% ({}) raw {}",
                        pair.id,
                        n,
                        exit_type,
                        fmt(raw_spread, 3)
                    );
                }
            }
            // skipped 行は error 列の先頭に skipped: を置く（summary.py の
            // 別計数条件）。参照取得失敗が重なっても先頭は変えない
            let err = if quote_err.starts_with("skipped:") {
                [quote_err.as_str(), ref_err.as_str()]
            } else {
                [ref_err.as_str(), quote_err.as_str()]
            }
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
            .replace(',', ";");
            if err.starts_with("skipped:") {
                skipped += 1;
            } else if !err.is_empty() {
                errors += 1;
            }
            let cols: Vec<String> = vec![
                ts.to_string(),
                pair.id.to_string(),
                pair.chain.to_string(),
                pair.network.to_string(),
                window.kind.to_string(),
                window.phase.to_string(),
                window.label.clone(),
                fmt(window.hrs_to_start, 2),
                fmt(window.hrs_since_end, 2),
                if window.calendar_stale {
                    "1".into()
                } else {
                    "0".into()
                },
                fmt(ref_eth_usd, 2),
                fmt(ref_lst_usd, 2),
                fmt(ref_rate, 6),
                format!("{start_weth:.8}"),
                fmt(lst_amount, 8),
                fmt(implied, 6),
                fmt(raw_spread, 4),
                fmt(entry_net, 4),
                fmt(back_weth, 8),
                fmt(gas_buy, 4),
                fmt(gas_sell, 4),
                fmt(gas_total, 4),
                fmt(roundtrip_net, 4),
                fmt(redemption_net, 4),
                fmt(net_pct, 4),
                exit_type.to_string(),
                SOURCE_TYPE.to_string(),
                if above_threshold {
                    "1".into()
                } else {
                    "0".into()
                },
                if qualified { "1".into() } else { "0".into() },
                if episode_first {
                    "1".into()
                } else {
                    "0".into()
                },
                err,
            ];
            let _ = writeln!(file, "{}", cols.join(","));
        }

        println!(
            "[{round}/{rounds}] ts={ts} 窓={}/{}/{} qualified{}件 エピソード累計{episodes_total} errors={errors} skipped={skipped} | {}",
            window.kind,
            window.phase,
            if window.label.is_empty() { "-" } else { &window.label },
            qualified_now.len(),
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
    fn raw_spread_and_entry_net() {
        // 参照レート 1.10 ETH、買い実効 1.089 ETH（1%割安）-> raw +1.0%
        assert!((raw_spread_pct(1.10, 1.089) - 1.0).abs() < 1e-9);
        // 割高なら負
        assert!(raw_spread_pct(1.10, 1.111) < 0.0);
        // 開始 0.041542 WETH で 0.038149 LST、参照 1.10、ガス $0.02
        // 参照評価 0.041964 ETH -> +1.016% - ガス0.031% = 約 +0.985%
        let e = entry_net_pct(0.041542, 0.038149, 1.10, 0.02);
        assert!((e - 0.985).abs() < 0.01, "entry={e}");
    }

    #[test]
    fn roundtrip_net_is_exit_included() {
        // 2026-12-19 VM 実測 eth-weeth: 開始0.041542 -> 戻り0.041539、ガス計$0.0402
        let n = roundtrip_net_pct(0.041542, 0.041539, 0.0201, 0.0201);
        assert!((n - (-0.0691)).abs() < 0.001, "net={n}");
        // 入口が割安でも売り戻しで消えれば net は負（exp-009 の構造）
        assert!(roundtrip_net_pct(0.041542, 0.041400, 0.01, 0.01) < 0.0);
        // 戻りが開始を上回りガスを引いても +0.35% 超なら合格帯
        assert!(roundtrip_net_pct(0.041542, 0.041750, 0.01, 0.01) >= DEFAULT_THRESHOLD_PCT);
    }

    #[test]
    fn redemption_net_and_best_exit() {
        // 参照1.10で1%割安に買えた場合: 入口+1.016% - 手数料0.10% - 拘束0.077%
        // - 買いガス0.031% = 約+0.81%
        let d = redemption_net_pct(0.041542, 0.038149, 1.10, 0.02, 0.10, 7.0 * 4.0 / 365.0);
        assert!((d - 0.808).abs() < 0.01, "redemption={d}");
        // 大きい方の出口を採用し、種別を返す
        assert_eq!(
            best_exit_net(Some(-0.07), Some(0.81)),
            (Some(0.81), "redemption_est")
        );
        assert_eq!(
            best_exit_net(Some(0.40), Some(0.10)),
            (Some(0.40), "pool_quote")
        );
        assert_eq!(
            best_exit_net(Some(-0.07), None),
            (Some(-0.07), "pool_quote")
        );
        assert_eq!(
            best_exit_net(None, Some(0.10)),
            (Some(0.10), "redemption_est")
        );
        assert_eq!(best_exit_net(None, None), (None, "none"));
    }

    #[test]
    fn episode_first_after_gap() {
        // 初回 qualified はエピソード先頭
        assert!(is_episode_first(None, 10_000));
        // 60分以内の再 qualified は同一エピソード
        assert!(!is_episode_first(Some(10_000), 10_000 + 3600));
        // 60分超空けば別エピソード（合格の形: 週2エピソード）
        assert!(is_episode_first(Some(10_000), 10_000 + 3601));
    }

    #[test]
    fn days_from_civil_known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        // 2027-01-01 00:00 UTC = 1798761600 = 20819日
        assert_eq!(days_from_civil(2027, 1, 1), 20819);
        assert_eq!(days_from_civil(2026, 12, 25), 20812);
    }

    // 祝日開始時刻（unix）を作る補助: JST 日付の 00:00
    fn jst_midnight(y: i64, m: u64, d: u64) -> u64 {
        (days_from_civil(y, m, d) * 86400 - 9 * 3600) as u64
    }

    #[test]
    fn holiday_window_pre_during_post() {
        let pre = 24 * 3600;
        let post = 24 * 3600;
        // 2027-01-01 12:00 JST: jp_new_year の during（合格対象）
        let w = classify_window(jst_midnight(2027, 1, 1) + 12 * 3600, &[], pre, post);
        assert_eq!(
            (w.kind, w.phase, w.label.as_str()),
            ("holiday", "during", "jp_new_year")
        );
        assert!(w.eligible());
        assert!(!w.calendar_stale);
        // 2026-12-31 は jp_bank_year_end の during が、翌日 jp_new_year の pre より優先
        let w = classify_window(jst_midnight(2026, 12, 31) + 12 * 3600, &[], pre, post);
        assert_eq!((w.phase, w.label.as_str()), ("during", "jp_bank_year_end"));
        // 2026-12-30 12:00 JST: jp_bank_year_end 開始の12時間前 = pre
        let w = classify_window(jst_midnight(2026, 12, 30) + 12 * 3600, &[], pre, post);
        assert_eq!((w.kind, w.phase), ("holiday", "pre"));
        assert!((w.hrs_to_start.unwrap() - 12.0).abs() < 1e-9);
        assert!(w.eligible());
        // 2027-01-04 12:00 JST: jp_bank_new_year(1/3) 終了の12時間後 = post
        // （1/4 は月曜で週末タグにもならない）
        let w = classify_window(jst_midnight(2027, 1, 4) + 12 * 3600, &[], pre, post);
        assert_eq!(
            (w.kind, w.phase, w.label.as_str()),
            ("holiday", "post", "jp_bank_new_year")
        );
        assert!((w.hrs_since_end.unwrap() - 12.0).abs() < 1e-9);
        // US クリスマスは EST 基準: 2026-12-25 12:00 EST = 17:00 UTC
        let ts = (days_from_civil(2026, 12, 25) * 86400 + 17 * 3600) as u64;
        let w = classify_window(ts, &[], pre, post);
        assert_eq!(
            (w.kind, w.phase, w.label.as_str()),
            ("holiday", "during", "us_christmas")
        );
    }

    #[test]
    fn weekend_is_baseline_not_eligible() {
        // 2026-12-20（日）12:00 JST。クリスマス pre（24h）にも入らない
        let w = classify_window(
            jst_midnight(2026, 12, 20) + 12 * 3600,
            &[],
            24 * 3600,
            24 * 3600,
        );
        assert_eq!((w.kind, w.phase), ("weekend", "during"));
        assert!(!w.eligible());
        // 2026-12-22（火）12:00 JST は窓なし
        let w = classify_window(
            jst_midnight(2026, 12, 22) + 12 * 3600,
            &[],
            24 * 3600,
            24 * 3600,
        );
        assert_eq!((w.kind, w.phase), ("none", "none"));
        assert!(!w.eligible());
    }

    #[test]
    fn maintenance_window_parse_and_classify() {
        let (wins, invalid) = parse_maintenance_windows(
            "coinbase_eth:1000000:1007200;壊れた要素;lido:2000000:1999999;",
        );
        assert_eq!(wins.len(), 1);
        assert_eq!(invalid, 2); // 形式不正と end<=start
                                // メンテ最中（開始1時間後）
        let w = classify_window(1_000_000 + 3600, &wins, 24 * 3600, 24 * 3600);
        assert_eq!(
            (w.kind, w.phase, w.label.as_str()),
            ("maintenance", "during", "coinbase_eth")
        );
        assert!(w.eligible());
        // メンテ開始の2時間前 = pre、終了の2時間後 = post
        let w = classify_window(1_000_000 - 7200, &wins, 24 * 3600, 24 * 3600);
        assert_eq!((w.kind, w.phase), ("maintenance", "pre"));
        let w = classify_window(1_007_200 + 7200, &wins, 24 * 3600, 24 * 3600);
        assert_eq!((w.kind, w.phase), ("maintenance", "post"));
        // 未宣言ならメンテ窓は出ない
        let (empty, invalid) = parse_maintenance_windows("");
        assert!(empty.is_empty() && invalid == 0);
    }

    #[test]
    fn stale_calendar_stops_holiday_tagging() {
        // 2027-03-01（月）12:00 JST: カレンダー期限切れ。祝日判定は止まり
        // calendar_stale=1 で可視化される（「窓なし」と誤読させない）
        let w = classify_window(
            jst_midnight(2027, 3, 1) + 12 * 3600,
            &[],
            24 * 3600,
            24 * 3600,
        );
        assert!(w.calendar_stale);
        assert_eq!(w.kind, "none");
    }

    #[test]
    fn parse_paraswap_sample() {
        // 2026-12-19 VM 実測 arb-rseth 買い quote の抜粋
        let body: Value = serde_json::json!({
            "priceRoute": {
                "destAmount": "38901755751637107",
                "gasCostUSD": "0.0068"
            }
        });
        let q = parse_paraswap(&body).unwrap();
        assert!((q.dest_amount - 0.038901755751637107).abs() < 1e-15);
        assert!((q.gas_usd - 0.0068).abs() < 1e-12);
        // エラー応答は error 文字列を返す（429 等は get_json 側で即記録）
        let err: Value = serde_json::json!({"error": "Rate limit reached"});
        assert_eq!(parse_paraswap(&err).err().unwrap(), "Rate limit reached");
    }

    #[test]
    fn parse_llama_sample() {
        // 2026-12-19 VM 実測 DefiLlama coins の抜粋
        let body: Value = serde_json::json!({
            "coins": {
                "coingecko:ethereum": {"price": 1564.7, "symbol": "ETH"},
                "ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee":
                    {"price": 1735.4082892124557, "symbol": "weETH", "decimals": 18}
            }
        });
        let prices = parse_llama_prices(&body);
        assert_eq!(prices["coingecko:ethereum"], 1564.7);
        let rate = prices["ethereum:0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee"] / 1564.7;
        assert!((rate - 1.1091).abs() < 0.001, "rate={rate}");
    }

    #[test]
    fn paraswap_circuit_trips_and_probes() {
        let mut c = RouteCircuit::default();
        // 連続2回までは停止しない
        c.record(1, true, 3, 6);
        c.record(2, true, 3, 6);
        assert!(!c.should_skip(3));
        // 3回目で停止し、round 9 未満はスキップ、9 でプローブ
        c.record(3, true, 3, 6);
        assert!(c.should_skip(4));
        assert!(c.should_skip(8));
        assert!(!c.should_skip(9));
        // プローブで再び429なら即再停止
        c.record(9, true, 3, 6);
        assert!(c.should_skip(10));
        assert!(!c.should_skip(15));
        // プローブ成功で通常復帰し、連続カウントもリセット
        c.record(15, false, 3, 6);
        assert!(!c.should_skip(16));
        c.record(16, true, 3, 6);
        assert!(!c.should_skip(17));
    }

    #[test]
    fn paraswap_circuit_ignores_non_429() {
        let mut c = RouteCircuit::default();
        c.record(1, true, 3, 6);
        c.record(2, true, 3, 6);
        // 429 以外（成功・他エラー）で連続カウントが切れる
        c.record(3, false, 3, 6);
        c.record(4, true, 3, 6);
        c.record(5, true, 3, 6);
        assert!(!c.should_skip(6));
        assert!(is_http_429("buy quote: http 429 Too Many Requests"));
        assert!(is_http_429("sell quote: http 429 Too Many Requests"));
        assert!(!is_http_429("http 403 Forbidden"));
        // skipped 行は summary.py が別計数できる形（先頭が skipped:）
        let skipped_err = "skipped: paraswap circuit open (429 x3; probe at round 9)";
        assert!(skipped_err.starts_with("skipped:"));
    }

    #[test]
    fn csv_header_has_mandatory_columns() {
        // panel 改善（2026-12-19）: raw_spread 併記義務。error 列で失敗を可視化
        assert_eq!(CSV_HEADER.split(',').count(), 31);
        for col in [
            "window_type",
            "window_phase",
            "window_label",
            "calendar_stale",
            "raw_spread_pct",
            "roundtrip_net_pct",
            "redemption_net_pct",
            "net_pct",
            "exit_type",
            "source_type",
            "gas_usd",
            "above_threshold",
            "qualified",
            "episode_first",
            "error",
        ] {
            assert!(CSV_HEADER.contains(col), "missing {col}");
        }
    }
}
