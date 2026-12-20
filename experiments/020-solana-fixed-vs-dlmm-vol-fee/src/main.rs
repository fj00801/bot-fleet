// 実験020: Solana DEX 固定手数料 vs Meteora DLMM 変動手数料のボラ時差モニター（型⑤）
// 仮説: SOL 急変時、DLMM の変動手数料（volatility 連動で上がり、遅れて減衰する）と
// 固定手数料プール（Raydium CLMM の fee tier 固定）の間で quote の歪みが一時的に
// 生じ、安い venue で買って高い venue で売る往復が手数料後でもプラスになる窓が出る。
// 平常時は exp-001/005 で往復マイナス確定済みのため、合格は「急変窓の中」だけ数える。
//
// 測り方（exp-005 の連鎖往復を流用）: 毎ラウンド $65 で両方向を連鎖 quote する。
//   A: USDC -> SOL（固定） -> USDC（DLMM）   B: USDC -> SOL（DLMM） -> USDC（固定）
// 買い quote の outAmount をそのまま売り quote の入力にするので、往復損益は
// 手数料・価格影響込みの実効値。ここからガス前提だけ引いて roundtrip_net_pct とする。
// 順序バイアス（先に測った方向が有利/不利）を消すため A/B の実行順をラウンドごとに
// 入れ替える。あわせて DLMM プールの dynamic_fee_pct を Meteora datapi で記録し、
// 「変動手数料が実際に上がっていたか」を機構の裏取りに使う。
//
//   mid_gap_pct       = (dlmm_mid / fixed_mid - 1) * 100（符号付き。手数料がほぼ
//                       相殺される mid 同士の価格乖離）
//   raw_spread_pct    = |mid_gap_pct|（コスト控除前の乖離。併記義務）
//   a/b_gross_pct     = 連鎖往復の損益%（プール手数料・影響込み、ガス前）
//   roundtrip_net_pct = max(a,b)_gross - gas_pct（判定値）
//   fixed/dlmm_spread_pct = 各 venue の (buy_eff - sell_eff)/mid*100
//                       （実効スプレッド。DLMM 側が急変で広がるかを見る）
//
// 急変の定義（事前固定）: 参照価格（両 venue mid の平均）の 60秒リターン絶対値
// >= 0.25% または 300秒リターン絶対値 >= 0.40%。トリガーが続く間は同じ急変
// エピソードとして数え、最後のトリガーから 600秒後までを「急変窓」とする。
// 合格（qualified）= 急変窓内 かつ roundtrip_net_pct >= +0.15。
// 合格の形: qualified が異なる急変エピソードで 5件（is_episode 合計 >= 5、14日）。
// 終了条件: 14日で急変エピソード 10回未満なら判定不能として終了（合格扱いしない）。
// 候補（candidate: net >= +0.05、窓内外問わず）が出たら 5秒後に同方向を再 quote し
// persist_5s_net_pct に記録する（持続の記録用。合格ゲートにはしない）。
//
// source_type は全行 pool_quote（Jupiter dexes 指定 + onlyDirectRoutes の
// venue 限定 quote。ただし venue 内のどのプールかは Jupiter が最良を選ぶため
// amm_key を全レグ記録する。プール切替自体が変動手数料効果を隠しうる点は留保）。
// 読み取り専用・dry-run。鍵・wallet・発注コードなし。
// 使い方: cargo run --release（既定 80640回 x 15秒 = 14日。動作確認は
//         ROUNDS=2 INTERVAL_SEC=2 cargo run --release）
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const QUOTE_URL: &str = "https://lite-api.jup.ag/swap/v1/quote";
const METEORA_POOL_URL: &str = "https://dlmm.datapi.meteora.ag/pools/";
const SOL_MINT: &str = "So11111111111111111111111111111111111111112";
const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const DEX_DLMM: &str = "Meteora DLMM";
const DEFAULT_FIXED_DEX: &str = "Raydium CLMM"; // 固定 fee tier。Orca V2 は env で切替可
const SOURCE_TYPE: &str = "pool_quote";

// ---- 前提値（env で上書き可。判定前に固定し、事後に動かさない）----
const DEFAULT_START_USDC: f64 = 65.0; // 約1万円。exp-005/007 系と同水準
const DEFAULT_GAS_PCT: f64 = 0.02; // 往復2 swap のガス+priority 前提（$65 に対する%）
const DEFAULT_THRESHOLD_PCT: f64 = 0.15; // 合格の形: 往復net +0.15%以上
const DEFAULT_CANDIDATE_PCT: f64 = 0.05; // 候補（persist 再測の発火線）
const DEFAULT_SUDDEN_60S_PCT: f64 = 0.25; // 急変: 60秒リターン絶対値
const DEFAULT_SUDDEN_300S_PCT: f64 = 0.40; // 急変: 300秒リターン絶対値
const DEFAULT_SUDDEN_WINDOW_SEC: u64 = 600; // 最後のトリガーから急変窓が続く秒数

const CSV_HEADER: &str = "timestamp,round,order,start_usdc,ref_price_usd,ret_60s_pct,\
ret_300s_pct,is_sudden_start,sudden_episode_id,in_sudden_window,fixed_buy_eff,\
fixed_sell_eff,fixed_mid,fixed_spread_pct,dlmm_buy_eff,dlmm_sell_eff,dlmm_mid,\
dlmm_spread_pct,mid_gap_pct,raw_spread_pct,a_gross_pct,b_gross_pct,best_direction,\
roundtrip_gross_pct,gas_pct,roundtrip_net_pct,candidate,qualified,is_episode,\
persist_5s_net_pct,dlmm_dynamic_fee_pct,dlmm_base_fee_pct,dlmm_bin_step,dlmm_tvl_usd,\
fixed_buy_amm,fixed_sell_amm,dlmm_buy_amm,dlmm_sell_amm,source_type,error,warn";

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}
fn env_f64(key: &str, default: f64) -> f64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}
fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
fn head(body: &str) -> String {
    body.chars()
        .take(100)
        .collect::<String>()
        .replace('\n', " ")
}
/// CSV を壊さないようカンマ・改行を潰す（error/warn 列用）。
fn sanitize(msg: &str) -> String {
    msg.replace(',', ";").replace('\n', " ")
}
fn cell(v: Option<f64>, decimals: usize) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.*}", decimals, x),
        _ => String::new(),
    }
}

// ================= 計算層（純関数。テスト対象） =================

/// venue の実効価格から (mid, spread%)。buy_eff > sell_eff が通常（手数料分）。
fn mid_spread(buy_eff: f64, sell_eff: f64) -> (f64, f64) {
    let mid = (buy_eff + sell_eff) / 2.0;
    (mid, (buy_eff - sell_eff) / mid * 100.0)
}

/// 往復 gross% と方向。A=固定買い->DLMM売り、B=DLMM買い->固定売り。
fn best_roundtrip(a_gross_pct: f64, b_gross_pct: f64, gas_pct: f64) -> (&'static str, f64, f64) {
    if a_gross_pct >= b_gross_pct {
        ("buy_fixed_sell_dlmm", a_gross_pct, a_gross_pct - gas_pct)
    } else {
        ("buy_dlmm_sell_fixed", b_gross_pct, b_gross_pct - gas_pct)
    }
}

fn is_qualified(in_sudden_window: bool, roundtrip_net_pct: f64, threshold_pct: f64) -> bool {
    in_sudden_window && roundtrip_net_pct >= threshold_pct
}

/// 参照価格の履歴から急変を判定する追跡器。
/// トリガー（60秒/300秒リターン閾値超え）が続く間は同一エピソード。
/// 最後のトリガーから window_sec 経過で窓が閉じ、次のトリガーが新エピソードになる。
/// プロセス再起動で履歴は消える（再起動直後の約5分は急変判定不能。CSV の
/// ret 列が空欄になるので集計側で判別できる）。
struct SuddenTracker {
    history: VecDeque<(u64, f64)>, // (timestamp, ref_price)
    episode_id: u64,               // 0 = まだ急変なし
    last_trigger_ts: Option<u64>,
    qualified_counted_for: u64, // is_episode を数えた episode_id
    total_sudden: u64,
    total_qualified_episodes: u64,
}

struct SuddenState {
    ret_60s_pct: Option<f64>,
    ret_300s_pct: Option<f64>,
    is_sudden_start: bool,
    episode_id: u64,
    in_window: bool,
}

impl SuddenTracker {
    fn new() -> Self {
        SuddenTracker {
            history: VecDeque::new(),
            episode_id: 0,
            last_trigger_ts: None,
            qualified_counted_for: 0,
            total_sudden: 0,
            total_qualified_episodes: 0,
        }
    }

    /// ts から lookback 秒前（許容誤差 tol 秒以内で最も近い）価格へのリターン%。
    fn ret_pct(&self, ts: u64, price: f64, lookback: u64, tol: u64) -> Option<f64> {
        let target = ts.checked_sub(lookback)?;
        let (_, past) = self
            .history
            .iter()
            .filter(|(t, _)| t.abs_diff(target) <= tol)
            .min_by_key(|(t, _)| t.abs_diff(target))?;
        if *past <= 0.0 {
            return None;
        }
        Some((price / past - 1.0) * 100.0)
    }

    fn update(
        &mut self,
        ts: u64,
        price: f64,
        thr_60s: f64,
        thr_300s: f64,
        window_sec: u64,
    ) -> SuddenState {
        let ret_60s = self.ret_pct(ts, price, 60, 20);
        let ret_300s = self.ret_pct(ts, price, 300, 45);
        let triggered = ret_60s.map_or(false, |r| r.abs() >= thr_60s)
            || ret_300s.map_or(false, |r| r.abs() >= thr_300s);
        let mut is_start = false;
        if triggered {
            let window_open = self
                .last_trigger_ts
                .map_or(false, |t| ts.saturating_sub(t) <= window_sec);
            if !window_open {
                self.episode_id += 1;
                self.total_sudden += 1;
                is_start = true;
            }
            self.last_trigger_ts = Some(ts);
        }
        let in_window = self
            .last_trigger_ts
            .map_or(false, |t| ts.saturating_sub(t) <= window_sec);
        // 履歴は 300秒リターン + 許容誤差分だけ保持
        self.history.push_back((ts, price));
        while let Some((t, _)) = self.history.front() {
            if ts.saturating_sub(*t) > 360 {
                self.history.pop_front();
            } else {
                break;
            }
        }
        SuddenState {
            ret_60s_pct: ret_60s,
            ret_300s_pct: ret_300s,
            is_sudden_start: is_start,
            episode_id: self.episode_id,
            in_window,
        }
    }

    /// qualified 行が来たら、その急変エピソードで初回か（= 合格1件として数えるか）。
    fn mark_qualified(&mut self, episode_id: u64) -> bool {
        if episode_id > 0 && self.qualified_counted_for != episode_id {
            self.qualified_counted_for = episode_id;
            self.total_qualified_episodes += 1;
            true
        } else {
            false
        }
    }
}

fn error_row(ts: u64, round: u64, order: &str, start_usdc: f64, gas_pct: f64, msg: &str) -> String {
    // ヘッダーと同じ列数にする（列ずれ防止）。取得失敗をゼロや候補なしに偽装しない。
    let cols: Vec<&str> = CSV_HEADER.split(',').collect();
    let mut fields = vec![String::new(); cols.len()];
    let set = |fields: &mut Vec<String>, name: &str, val: String| {
        if let Some(i) = cols.iter().position(|c| *c == name) {
            fields[i] = val;
        }
    };
    set(&mut fields, "timestamp", ts.to_string());
    set(&mut fields, "round", round.to_string());
    set(&mut fields, "order", order.to_string());
    set(&mut fields, "start_usdc", format!("{:.6}", start_usdc));
    set(&mut fields, "gas_pct", format!("{:.4}", gas_pct));
    set(&mut fields, "candidate", "0".to_string());
    set(&mut fields, "qualified", "0".to_string());
    set(&mut fields, "is_episode", "0".to_string());
    set(&mut fields, "is_sudden_start", "0".to_string());
    set(&mut fields, "in_sudden_window", "0".to_string());
    set(&mut fields, "source_type", SOURCE_TYPE.to_string());
    set(&mut fields, "error", sanitize(msg));
    fields.join(",")
}

// ================= 取得層 =================

struct LegQuote {
    out_raw: u64,
    amm_key: String,
}

/// venue を1つ指定して quote を取る（発注はしない）。onlyDirectRoutes=true。
async fn fetch_quote(
    client: &reqwest::Client,
    input_mint: &str,
    output_mint: &str,
    amount: u64,
    dex: &str,
) -> Result<LegQuote, String> {
    let amount_s = amount.to_string();
    let resp = client
        .get(QUOTE_URL)
        .query(&[
            ("inputMint", input_mint),
            ("outputMint", output_mint),
            ("amount", amount_s.as_str()),
            ("slippageBps", "50"),
            ("onlyDirectRoutes", "true"),
            ("dexes", dex),
        ])
        .send()
        .await
        .map_err(|e| format!("quote[{dex}] HTTP取得に失敗: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("quote[{dex}] 本文の取得に失敗: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "quote[{dex}] HTTP {}: {}",
            status.as_u16(),
            head(&body)
        ));
    }
    let json: Value =
        serde_json::from_str(&body).map_err(|e| format!("quote[{dex}] JSON解釈に失敗: {e}"))?;
    let out_raw: u64 = json["outAmount"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("quote[{dex}] outAmount が取れません: {}", head(&body)))?;
    // routePlan は direct なので1件のはず。複数なら想定外として記録に残すためエラー扱い
    let plan = json["routePlan"].as_array();
    let amm_key = plan
        .and_then(|p| p.first())
        .and_then(|r| r["swapInfo"]["ammKey"].as_str())
        .unwrap_or("")
        .to_string();
    if plan.map_or(0, |p| p.len()) != 1 {
        return Err(format!(
            "quote[{dex}] routePlan が1件でない（direct想定崩れ）: {}",
            head(&body)
        ));
    }
    Ok(LegQuote { out_raw, amm_key })
}

struct Roundtrip {
    buy_eff: f64,  // USD/SOL（買い実効価格）
    sell_eff: f64, // USD/SOL（売り実効価格）
    gross_pct: f64,
    buy_amm: String,
    sell_amm: String,
}

/// USDC -> SOL（buy_dex）-> USDC（sell_dex）の連鎖往復。
async fn roundtrip(
    client: &reqwest::Client,
    buy_dex: &str,
    sell_dex: &str,
    start_raw: u64,
) -> Result<Roundtrip, String> {
    let buy = fetch_quote(client, USDC_MINT, SOL_MINT, start_raw, buy_dex)
        .await
        .map_err(|e| format!("買い: {e}"))?;
    let sell = fetch_quote(client, SOL_MINT, USDC_MINT, buy.out_raw, sell_dex)
        .await
        .map_err(|e| format!("売り: {e}"))?;
    let start_usdc = start_raw as f64 / 1_000_000.0;
    let sol = buy.out_raw as f64 / 1_000_000_000.0;
    let end_usdc = sell.out_raw as f64 / 1_000_000.0;
    Ok(Roundtrip {
        buy_eff: start_usdc / sol,
        sell_eff: end_usdc / sol,
        gross_pct: (end_usdc / start_usdc - 1.0) * 100.0,
        buy_amm: buy.amm_key,
        sell_amm: sell.amm_key,
    })
}

struct DlmmFee {
    dynamic_fee_pct: Option<f64>,
    base_fee_pct: Option<f64>,
    bin_step: Option<f64>,
    tvl_usd: Option<f64>,
}

/// DLMM プールの変動手数料を Meteora datapi（鍵なし）で取る。補助情報なので
/// 失敗しても往復測定は無効にせず、warn 列に残す。
async fn fetch_dlmm_fee(client: &reqwest::Client, amm_key: &str) -> Result<DlmmFee, String> {
    let resp = client
        .get(format!("{METEORA_POOL_URL}{amm_key}"))
        .send()
        .await
        .map_err(|e| format!("meteora datapi HTTP取得に失敗: {e}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("meteora datapi 本文の取得に失敗: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "meteora datapi HTTP {}: {}",
            status.as_u16(),
            head(&body)
        ));
    }
    let json: Value =
        serde_json::from_str(&body).map_err(|e| format!("meteora datapi JSON解釈に失敗: {e}"))?;
    Ok(DlmmFee {
        dynamic_fee_pct: json["dynamic_fee_pct"].as_f64(),
        base_fee_pct: json["pool_config"]["base_fee_pct"].as_f64(),
        bin_step: json["pool_config"]["bin_step"].as_f64(),
        tvl_usd: json["tvl"].as_f64(),
    })
}

// ================= main =================

#[tokio::main]
async fn main() {
    let rounds = env_u64("ROUNDS", 80_640); // 15秒 x 80640 = 14日
    let interval_sec = env_u64("INTERVAL_SEC", 15);
    let start_usdc = env_f64("START_USDC", DEFAULT_START_USDC);
    let gas_pct = env_f64("GAS_PCT", DEFAULT_GAS_PCT);
    let threshold_pct = env_f64("THRESHOLD_PCT", DEFAULT_THRESHOLD_PCT);
    let candidate_pct = env_f64("CANDIDATE_PCT", DEFAULT_CANDIDATE_PCT);
    let sudden_60s_pct = env_f64("SUDDEN_60S_PCT", DEFAULT_SUDDEN_60S_PCT);
    let sudden_300s_pct = env_f64("SUDDEN_300S_PCT", DEFAULT_SUDDEN_300S_PCT);
    let sudden_window_sec = env_u64("SUDDEN_WINDOW_SEC", DEFAULT_SUDDEN_WINDOW_SEC);
    let persist_delay_sec = env_u64("PERSIST_DELAY_SEC", 5);
    let fixed_dex = std::env::var("FIXED_DEX").unwrap_or_else(|_| DEFAULT_FIXED_DEX.to_string());
    let start_raw = (start_usdc * 1_000_000.0) as u64;

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("⚠️ HTTP クライアントを作れませんでした: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = fs::create_dir_all("data") {
        eprintln!("⚠️ data/ を作れませんでした: {e}");
        std::process::exit(1);
    }
    let csv_path = format!("data/run-{}.csv", now_unix());
    let mut file = match OpenOptions::new().create(true).append(true).open(&csv_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("⚠️ {csv_path} を開けませんでした: {e}");
            std::process::exit(1);
        }
    };
    if file.metadata().map(|m| m.len() == 0).unwrap_or(false) {
        let _ = writeln!(file, "{CSV_HEADER}");
    }

    println!(
        "開始 exp-020: {rounds}回 x {interval_sec}秒 / ${start_usdc} / 固定[{fixed_dex}] vs [{DEX_DLMM}] / 合格 net>={threshold_pct}%（急変窓内・5エピソード）"
    );
    println!("出力: {csv_path}（Ctrl+C で止めても CSV は残る。再起動すると急変履歴はリセット）");

    let mut tracker = SuddenTracker::new();
    let mut consecutive_errors: u64 = 0;

    for round in 1..=rounds {
        let round_start = Instant::now();
        let ts = now_unix();
        // 順序バイアス対策: 奇数ラウンドは A 先行、偶数は B 先行
        let a_first = round % 2 == 1;
        let order = if a_first { "A_first" } else { "B_first" };

        let (a_res, b_res) = if a_first {
            let a = roundtrip(&client, &fixed_dex, DEX_DLMM, start_raw).await;
            let b = roundtrip(&client, DEX_DLMM, &fixed_dex, start_raw).await;
            (a, b)
        } else {
            let b = roundtrip(&client, DEX_DLMM, &fixed_dex, start_raw).await;
            let a = roundtrip(&client, &fixed_dex, DEX_DLMM, start_raw).await;
            (a, b)
        };

        match (a_res, b_res) {
            (Ok(a), Ok(b)) => {
                consecutive_errors = 0;
                // A の買い = 固定の買い実効、A の売り = DLMM の売り実効（逆が B）
                let (fixed_mid, fixed_spread) = mid_spread(a.buy_eff, b.sell_eff);
                let (dlmm_mid, dlmm_spread) = mid_spread(b.buy_eff, a.sell_eff);
                let ref_price = (fixed_mid + dlmm_mid) / 2.0;
                let mid_gap_pct = (dlmm_mid / fixed_mid - 1.0) * 100.0;
                let raw_spread_pct = mid_gap_pct.abs();
                let (best_direction, gross_pct, net_pct) =
                    best_roundtrip(a.gross_pct, b.gross_pct, gas_pct);

                let st = tracker.update(
                    ts,
                    ref_price,
                    sudden_60s_pct,
                    sudden_300s_pct,
                    sudden_window_sec,
                );
                let candidate = net_pct >= candidate_pct;
                let qualified = is_qualified(st.in_window, net_pct, threshold_pct);
                let is_episode = qualified && tracker.mark_qualified(st.episode_id);

                // DLMM 変動手数料（補助。失敗は warn に残し、行は捨てない）
                let mut warn = String::new();
                if a.sell_amm != b.buy_amm {
                    warn.push_str("dlmm_amm_differs_buy_sell; ");
                }
                if a.buy_amm != b.sell_amm {
                    warn.push_str("fixed_amm_differs_buy_sell; ");
                }
                let fee = match fetch_dlmm_fee(&client, &b.buy_amm).await {
                    Ok(f) => Some(f),
                    Err(e) => {
                        warn.push_str(&e);
                        None
                    }
                };

                // 候補が出たら 5秒後に同方向を再測（持続の記録。合格ゲートではない）
                let mut persist_net: Option<f64> = None;
                if candidate && persist_delay_sec > 0 {
                    tokio::time::sleep(Duration::from_secs(persist_delay_sec)).await;
                    let again = if best_direction == "buy_fixed_sell_dlmm" {
                        roundtrip(&client, &fixed_dex, DEX_DLMM, start_raw).await
                    } else {
                        roundtrip(&client, DEX_DLMM, &fixed_dex, start_raw).await
                    };
                    match again {
                        Ok(r) => persist_net = Some(r.gross_pct - gas_pct),
                        Err(e) => warn.push_str(&format!("persist再測失敗: {e}")),
                    }
                }

                if st.is_sudden_start {
                    println!(
                        "⚡ [{round}] 急変エピソード #{} 開始 ret60={} ret300={} ref=${:.4}",
                        st.episode_id,
                        cell(st.ret_60s_pct, 3),
                        cell(st.ret_300s_pct, 3),
                        ref_price
                    );
                }
                if candidate || st.in_window || round % 240 == 0 {
                    println!(
                        "[{round}] ref=${:.4} net={:+.4}% ({}) raw={:.4}% fixed_spread={:.4}% dlmm_spread={:.4}% dyn_fee={} 急変窓={} qualified={}（合格エピソード {}/5、急変 {}/10）",
                        ref_price,
                        net_pct,
                        best_direction,
                        raw_spread_pct,
                        fixed_spread,
                        dlmm_spread,
                        cell(fee.as_ref().and_then(|f| f.dynamic_fee_pct), 6),
                        st.in_window as u8,
                        qualified as u8,
                        tracker.total_qualified_episodes,
                        tracker.total_sudden
                    );
                }

                let row = [
                    ts.to_string(),
                    round.to_string(),
                    order.to_string(),
                    format!("{start_usdc:.6}"),
                    format!("{ref_price:.6}"),
                    cell(st.ret_60s_pct, 4),
                    cell(st.ret_300s_pct, 4),
                    (st.is_sudden_start as u8).to_string(),
                    st.episode_id.to_string(),
                    (st.in_window as u8).to_string(),
                    format!("{:.6}", a.buy_eff),
                    format!("{:.6}", b.sell_eff),
                    format!("{fixed_mid:.6}"),
                    format!("{fixed_spread:.4}"),
                    format!("{:.6}", b.buy_eff),
                    format!("{:.6}", a.sell_eff),
                    format!("{dlmm_mid:.6}"),
                    format!("{dlmm_spread:.4}"),
                    format!("{mid_gap_pct:.4}"),
                    format!("{raw_spread_pct:.4}"),
                    format!("{:.4}", a.gross_pct),
                    format!("{:.4}", b.gross_pct),
                    best_direction.to_string(),
                    format!("{gross_pct:.4}"),
                    format!("{gas_pct:.4}"),
                    format!("{net_pct:.4}"),
                    (candidate as u8).to_string(),
                    (qualified as u8).to_string(),
                    (is_episode as u8).to_string(),
                    cell(persist_net, 4),
                    cell(fee.as_ref().and_then(|f| f.dynamic_fee_pct), 6),
                    cell(fee.as_ref().and_then(|f| f.base_fee_pct), 6),
                    cell(fee.as_ref().and_then(|f| f.bin_step), 0),
                    cell(fee.as_ref().and_then(|f| f.tvl_usd), 2),
                    a.buy_amm.clone(),
                    b.sell_amm.clone(),
                    b.buy_amm.clone(),
                    a.sell_amm.clone(),
                    SOURCE_TYPE.to_string(),
                    String::new(),
                    sanitize(&warn),
                ]
                .join(",");
                debug_assert_eq!(row.split(',').count(), CSV_HEADER.split(',').count());
                let _ = writeln!(file, "{row}");
                let _ = file.flush();
            }
            (a_res, b_res) => {
                // どちらか失敗したら行ごと error として残す（片方向だけの net を
                // 合格判定に混ぜない。急変履歴も更新しない＝持続を水増ししない）
                consecutive_errors += 1;
                let mut msgs = Vec::new();
                if let Err(e) = &a_res {
                    msgs.push(format!("A: {e}"));
                }
                if let Err(e) = &b_res {
                    msgs.push(format!("B: {e}"));
                }
                let msg = msgs.join(" / ");
                eprintln!("⚠️ [{round}] quote 失敗（連続{consecutive_errors}回）: {msg}");
                let _ = writeln!(
                    file,
                    "{}",
                    error_row(ts, round, order, start_usdc, gas_pct, &msg)
                );
                let _ = file.flush();
                if msg.contains("429") {
                    eprintln!("⚠️ 429 のため60秒追加で待機します（レート制限を悪化させない）");
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
            }
        }

        if round < rounds {
            let elapsed = round_start.elapsed();
            let interval = Duration::from_secs(interval_sec);
            if elapsed < interval {
                tokio::time::sleep(interval - elapsed).await;
            }
        }
    }

    println!(
        "完了。急変エピソード {}回 / 合格エピソード {}件。cat {csv_path} で記録を見てみよう。",
        tracker.total_sudden, tracker.total_qualified_episodes
    );
    if tracker.total_sudden < 10 {
        println!("⚠️ 急変が10回未満のため、この観測では判定不能（DESIGN.md 終了条件）。");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mid_spread_basic() {
        let (mid, spread) = mid_spread(59.39, 59.35);
        assert!((mid - 59.37).abs() < 1e-9);
        assert!((spread - 0.04 / 59.37 * 100.0).abs() < 1e-9);
    }

    #[test]
    fn best_roundtrip_picks_higher_and_subtracts_gas() {
        let (dir, gross, net) = best_roundtrip(-0.10, 0.20, 0.02);
        assert_eq!(dir, "buy_dlmm_sell_fixed");
        assert!((gross - 0.20).abs() < 1e-9);
        assert!((net - 0.18).abs() < 1e-9);
        let (dir, _, net) = best_roundtrip(0.17, 0.17, 0.02);
        assert_eq!(dir, "buy_fixed_sell_dlmm"); // 同値は A（決定的に）
        assert!((net - 0.15).abs() < 1e-9);
    }

    #[test]
    fn qualified_needs_window_and_threshold() {
        assert!(is_qualified(true, 0.15, 0.15));
        assert!(!is_qualified(true, 0.149, 0.15));
        assert!(!is_qualified(false, 0.50, 0.15)); // 平常時のプラスは合格に数えない
    }

    #[test]
    fn sudden_episode_counted_once_until_window_closes() {
        let mut t = SuddenTracker::new();
        // 平常: 15秒おきに同価格（履歴を貯める）
        for i in 0..25u64 {
            let st = t.update(i * 15, 100.0, 0.25, 0.40, 600);
            assert!(!st.is_sudden_start);
        }
        // 急変: 60秒で +0.3%（100 -> 100.3）
        let st = t.update(375, 100.3, 0.25, 0.40, 600);
        assert!(st.is_sudden_start);
        assert_eq!(st.episode_id, 1);
        assert!(st.in_window);
        // 窓の中で再トリガーしても新エピソードにしない
        let st = t.update(390, 100.6, 0.25, 0.40, 600);
        assert!(!st.is_sudden_start);
        assert_eq!(t.total_sudden, 1);
        // 合格はエピソード内で1件だけ
        assert!(t.mark_qualified(1));
        assert!(!t.mark_qualified(1));
        assert_eq!(t.total_qualified_episodes, 1);
        // 価格が止まっても 300秒リターンはしばらく閾値を超え続けるため、
        // 最後のトリガーは 660（300秒前=急変前の100.0）で、窓は 1260 まで。
        // 窓が閉じた後の急変は新エピソード
        let mut ts = 405;
        while ts <= 1260 {
            t.update(ts, 100.6, 0.25, 0.40, 600);
            ts += 15;
        }
        let st = t.update(1275, 100.2, 0.25, 0.40, 600); // 60秒で約 -0.4%
        assert!(st.is_sudden_start);
        assert_eq!(st.episode_id, 2);
        assert!(t.mark_qualified(2));
        assert_eq!(t.total_qualified_episodes, 2);
    }

    #[test]
    fn ret_none_without_history() {
        let mut t = SuddenTracker::new();
        let st = t.update(1000, 100.0, 0.25, 0.40, 600);
        assert!(st.ret_60s_pct.is_none());
        assert!(st.ret_300s_pct.is_none());
        assert!(!st.in_window);
    }

    #[test]
    fn error_row_matches_header_columns() {
        let row = error_row(123, 1, "A_first", 65.0, 0.02, "HTTP 429: too,many");
        assert_eq!(row.split(',').count(), CSV_HEADER.split(',').count());
        assert!(row.contains("pool_quote"));
        assert!(row.contains("too;many")); // カンマは潰れる
    }
}
