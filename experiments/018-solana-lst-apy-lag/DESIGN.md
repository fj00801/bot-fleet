# 018 Solana LST/DeFi報酬APY急変後の価格追随遅れ監視（型② インセンティブ/ポイント乖離・専用）

## 背景・仮説

- Solana LST（jitoSOL / mSOL / bSOL / INF / JupSOL / dSOL）のステーキング APY や
  DeFi 報酬 APY が急変すると、APY 上昇時は買い需要、低下時は売り圧が
  先に一部の DEX プールへ入り、追随の遅いプールとの間に venue 間価格差が
  一時的に開く、という型②の仮説。誰が損をするか: 遅いプールに指値・流動性を
  置いたまま APY 変化に気づいていない LP。なぜ差が残るか: APY 情報の伝播と
  LP の価格更新がプールごとにずれるため。
- 教訓の反映: 合格の形は quote 差でなく**出口込み往復 net**で書く
  （2026-12-16 判定、exp-009 出口検証）。推計値を含むため `raw_spread_pct`
  を全行併記し、`source_type` 列を持つ（2026-12-19 panel 改善）。
  本実験は買い・売りとも venue 指定の直接プール quote なので
  `source_type=pool_quote`（aggregator_best / market_ref ではない）。
- exp-011（EVM LRT/LST ディスカウント）との違い: あちらは参照レート比の
  割安度が主で、こちらは **APY 急変イベント窓の中だけ**を合格に数える
  イベント駆動型。イベント外の venue 差は記録するが合格に数えない。

## 何を測るか

対象6 LST（1.1 SOL ≒ $65、300秒間隔、1ラウンド = 6行）:

| target | mint | yields ステーキングプール | venue（直接ルート実測済み） |
|---|---|---|---|
| jitoSOL | `J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn` | jito-liquid-staking / JITOSOL | Raydium CLMM, Meteora DLMM, Meteora, Sanctum |
| mSOL | `mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So` | marinade-liquid-staking / MSOL | Orca V2, Raydium CLMM, Meteora, Sanctum |
| bSOL | `bSo13r4TkiE4KumL71LsHTPpL2euBYLFx6h9HP3piy1` | blazestake / BSOL | Meteora, Sanctum |
| INF | `5oVNBeEEQvYi1cX3ir8Dx5n1P7pdxydbGF2X4TxVusJm` | sanctum-infinity / INF | Meteora DLMM, Meteora, Sanctum Infinity |
| JupSOL | `jupSoLaHXQiZZTSfEWMTRRgpnyFm8f6sZdosWBjx93v` | jupiter-staked-sol / JUPSOL | Whirlpool, Meteora DLMM, Sanctum, Sanctum Infinity |
| dSOL | `Dso1bDeDjCQxTrWHqUUi63oBvV7Mdm6WaobLbQ7gnPQ` | drift-staked-sol / DSOL | Sanctum, Sanctum Infinity |

- mint は DefiLlama yields の underlyingTokens / kamino-lend 行で確認
  （2026-12-20）。venue は同日 Jupiter quote 実測で直接ルート
  （`onlyDirectRoutes=true`）が取れたものだけ。取れなかった venue は
  入れていない（推測で入れない）。

### APY イベント（型②の入口条件）

- DefiLlama yields `GET https://yields.llama.fi/pools`（無料・鍵なし）を
  既定30分ごとに取得し、各 LST のステーキング APY・`apyPct1D`
  （24h変化、pp）・`apyPct7D`・TVL を記録する。あわせて同 mint 単独預入で
  TVL $500k 以上の DeFi プールの最大 `apyReward` と project 名も記録する
  （`defi_reward_apy_pct`。報酬 APY 急変の観測材料。v1 ではイベント判定には
  使わず、ステーキング APY の急変だけで判定する）。
- **急変イベント**: `|apyPct1D| >= 0.10pp` または前回 yields 更新からの
  APY 変化 `|Δrefresh| >= 0.05pp`。検出後6時間は `event_active=1`
  （方向 `event_direction` = up/down も記録）。閾値は env
  （`EVENT_APY_1D_PP` / `EVENT_DELTA_PP` / `EVENT_WINDOW_SEC`）で上書き可
  だが、判定前に固定し事後に緩めない。
- yields 取得失敗時は直近 APY で継続し、`apy_age_min` と error 列の
  `⚠️` で可視化する。APY が2時間以上古い場合は `event_active=0` に落とす
  （古い情報でイベントを名乗らない）。対象プールが yields から消えた場合も
  `⚠️yields pool missing` を error 列に残す。

### 価格差と出口込み net（判定値）

1ラウンド・1 LST あたり2段で測る:

- **raw_spread_pct**（併記義務）: 全 venue の買い quote（SOL→LST、
  venue 指定）の最良/最悪 outAmount 比 − 1。venue 間分散そのもの。
- **roundtrip_net_pct**（判定用・出口込み）: 最良買いの受取量をそのまま
  全 venue で売り戻し（LST→SOL、venue 指定）、最良の出口で
  `(売り戻しSOL / 開始SOL − 1) × 100 − ガス前提%`。
  プール手数料・価格影響は quote に内包。**合格判定はこれだけ**で行う。
- `candidate` = event_active かつ net >= +0.10%。`qualified` =
  event_active かつ net >= **+0.25%**。イベント外で net >= +0.25% の行は
  `net_ge_threshold=1` として残し、イベント定義を巡る再集計を可能にする
  （ただし合格には数えない）。
- venue 個別の quote 失敗（直接ルート無し `no_route` を含む）は
  `quote_errors` 列に残し、error 列（測定不能・APY 陳腐化）とは分けて数える。
  買い venue が2つ未満、または売り戻しが全滅して net が出ない行は
  error 列に `⚠️net missing` を残す（欠測を「候補なし」と読ませない）。
- 429 を受けたら次の quote 前に15秒バックオフする（exp-011 の教訓）。
  quote 間隔は既定1200ms（`QUOTE_INTERVAL_MS` で上書き可）。

## 合格の形

- **event_active かつ出口込み roundtrip_net_pct >= +0.25% のエピソードが、
  14日間で3件以上**（`source_type=pool_quote`）。
- 集計は行数でなくエピソード数: 同一 LST で qualified が1時間超途切れて
  再発した場合に別エピソードとして数える（CSV の `is_episode` 列）。
  連続行・1時間以内の再発は二重に数えない。
- 観測期間: 14日間（既定 4032回 × 300秒 = 14日分。quote 取得時間の分だけ
  実間隔は伸びる。timestamp が正）。

## 終了条件（Fail Fast）

- **開始7日時点で qualified エピソード0件なら終了**。
  あわせて集計時に「イベント自体が何回起きたか」（event_active 行数・
  方向別）と「イベント外 net_ge_threshold 行数」を併記し、
  「APY急変が起きなかった」のか「起きたが価格差が取れなかった」のかを
  区別する。
- 403/429 等で quote が安定取得できず測定不能なら終了
  （error 列・quote_errors 列に残し、「0件」と「取得失敗」を区別する）。

## 2026-12-20 実測（設計の根拠、VM から curl）

| 対象 | 結果 |
|---|---|
| yields `/pools` | HTTP 200、約10.7MB・約11秒、全15,553プール中 Solana 3,731件。30分ごとの取得なら負荷は許容範囲 |
| ステーキング APY | jitoSOL 5.21%（apyPct1D +0.12pp）/ JupSOL 5.28%（−0.008pp）/ mSOL 4.66%（−0.124pp）/ INF 5.46%（−0.035pp）/ dSOL 5.24%（−0.021pp）/ bSOL 4.79%（−0.002pp）。**平常でも \|apyPct1D\| 0.10pp 超が6件中2件**あり、閾値0.10pp は「たまに発火する」水準 |
| DeFi報酬 APY | 同 mint 単独預入・TVL $500k 以上では bSOL の kamino-lend apyReward 0.398% 等、疎ら。報酬 APY の日次変動はステーブル系で最大0.6pp程度（kamino-lend USDC −0.63pp） |
| yields `/chart/{pool}` | HTTP 200 だが履歴は日次級に疎（jitoSOL 635点）。急変検出には `/pools` の apyPct1D が適する |
| SOL 価格 | DefiLlama coins で $59.36。1.1 SOL ≒ $65（資金ルール内） |
| 平常時の venue 間 raw_spread | jitoSOL 0.060% / mSOL 0.135% / bSOL 0.067% / INF 0.342% / JupSOL 0.196% / dSOL 0.125% |
| 平常時の出口込み net（ガス控除前） | 最良クロスで jitoSOL −0.016% / mSOL −0.020% / bSOL −0.020% / INF −0.062% / JupSOL −0.020% / dSOL −0.160%。**全て負**が「普通の日」の基準。合格ライン +0.25% は平常時から約0.27pp 以上の乖離拡大が必要 |
| venue ルート | Orca V2 は mSOL のみ、Raydium CLMM は jitoSOL/mSOL のみ等、LST ごとに取れる venue が限られる。Sanctum は mSOL/dSOL の売り戻しで NO_ROUTES_FOUND（買い専用に近い） |

## 正直な留保

- **APY 急変の経済価値そのものは小さい。** APY +0.10pp は年率換算で、
  30日保有でも約0.008% の価値差しかない。本実験が狙うのは APY 差の
  裁定ではなく、急変に伴う需給フローが作る venue 間価格差（追随遅れ）。
  フローが無ければ合格ラインには届かない可能性が高い。
- `apyPct1D` は DefiLlama の集計値で、更新タイミング・算出方法は
  プロジェクト側依存。イベント検出は最大で yields 更新間隔（30分）＋
  DefiLlama 側の遅延だけ遅れる。「急変直後」の数分は測れない。
  また 2026-12-20 の動作確認では、数分差の取得で mSOL の APY が
  4.66%（apyPct1D −0.124pp）と 5.50%（+0.716pp）の両スナップショットが
  返った（CDN ノード間の差異または集計の改定）。`Δrefresh` はこの種の
  データ改定でも発火しうるため、イベント発火時は apy / apyPct1D の
  推移を CSV で確認してから判定材料にすること。
- quote は約定ではない。買い quote と売り quote の間には実取引では
  時間差があり、その間に差が閉じる可能性がある。ガス前提 0.02% は
  前提値（優先手数料次第で変動。`GAS_PCT` で上書き可）。
- 開始量は 1.1 SOL 固定で、SOL 価格が動くとドル建てサイズも動く
  （SOL 建て往復なので net% の比較可能性は保たれる）。
- APY 低下イベント（down）では「遅いプールで買い、速いプールで売る」
  同じクロス往復で測る。方向による非対称性は event_direction 別に
  集計して判定材料にする。
- 合格しても即実弾ではなく、checklist v2 と出口検証（実約定・
  スリッページ・優先手数料込み）に進むだけ。

## コスト前提

- サイズ 1.1 SOL（≒$65、約¥10,000、資金ルール内）。
- プール手数料・価格影響は quote 内包。ガスは往復2tx分として
  前提 0.02% を控除（実測ではない）。

## 実行

- `cargo run --release`（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象6行）
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `GAS_PCT` /
  `START_SOL_LAMPORTS` / `EVENT_APY_1D_PP` / `EVENT_DELTA_PP` /
  `EVENT_WINDOW_SEC` / `YIELDS_EVERY_ROUNDS` / `QUOTE_INTERVAL_MS` を
  環境変数で上書き可。テスト用に `YIELDS_URL` / `JUP_QUOTE_URL` で
  API base を差し替え可（既定は本番）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

（未開始。判定後にここへ数字と判定を書く）
