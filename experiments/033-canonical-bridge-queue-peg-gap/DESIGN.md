# 033 Canonicalブリッジ出金キュー混雑時のラップド資産ペグ乖離（型④）

## 背景・位置づけ

- Arbitrum / Optimism / Base の公式（canonical）ブリッジ出金には約7日の
  チャレンジ期間がある。出金需要が集中し公式キューが混雑・遅延する局面では、
  bridged 資産（USDC.e / USDbC）の償還出口が細り、同チェーン内で native
  USDC 比に割安のペグ乖離が残るのではないか、という仮説。
  誰が損をするか: 今すぐ native / L1 側の資金が欲しくて出金待ちできない
  bridged 保有者。なぜ割引が残るか: 償還までの拘束と出口の細り。
- **差別化（本機の核）**: exp-026（Solana LST 償還キュー割引）は償還想定
  コスト控除で常時判定し、exp-031（ブリッジ資産ずれ拡張）は native/bridged
  ずれを常時測定する。本機は**公式出金キューの混雑トリガーを合格条件に
  必須化**し、混雑でない通常時の乖離は合格集計（candidate / qualified /
  エピソード）に入れない。通常時の値は列に残し再集計可能にするが、
  「混雑時にだけ立つ乖離か」を判定対象にする。
- 教訓の反映: 合格の形は入口 quote の片道乖離でなく**出口込み・両方向
  スワップ＋ガス控除後の往復 net**（exp-009 出口検証）。`raw_spread_pct`
  を全行併記し `source_type` 列を持つ。行数でなくエピソード数で数える。
  `|raw_spread_pct| > 5%` は `EXIT_CHECK_REQUIRED`（出口確認必須）として
  qualified に数えない。

## 何を測るか

300秒間隔・14日（既定 4032回）。$65（約¥10,000）相当、全対象6桁。
対象3件（判定前に固定。exp-031 で quote 取得確認済みのうち、公式出金に
約7日チャレンジ期間がある Optimistic rollup のみ。Polygon は PoS
ブリッジで出金構造が違うため対象外）:

| target | chain | native | bridged |
|---|---|---|---|
| arb-usdc-usdce | Arbitrum 42161 | USDC | USDC.e |
| op-usdc-usdce | Optimism 10 | USDC | USDC.e |
| base-usdc-usdbc | Base 8453 | USDC | USDbC |

1ラウンド = 6行（3対象 × 2方向）。キュー代理指標は対象ごとに1回測り
両方向の行で共有する。

- **`buy_bridged`（仮説方向）**: native $65 → bridged（Paraswap 入口
  quote）。出口は同チェーンで native へ戻す Paraswap quote
  （受け取った bridged 数量そのまま投入）。
- **`buy_native`（対照方向）**: bridged $65 → native、出口は同チェーンで
  bridged へ戻す。混雑時でも合格集計には入れない（割引仮説の反対側を
  対照として記録する）。

### キュー混雑トリガー（必須条件）

公式ブリッジのキュー長・出金待ち時間そのものは、無料・鍵なし API で
直接取れる経路を**確認できていない（未確認）**。公式ブリッジの出金待ち
表示やキュー長を返す公開 API は本実装時点で未確認であり、数値を捏造
しない。そのため以下の**代理指標**を事前に固定し、いずれか1つが閾値を
超えた行だけを `queue_congested=1`（混雑）とする:

| 代理指標 | 取得 | 混雑閾値（事前固定） |
|---|---|---|
| `queue_proxy_relay_discount_pct` | Relay quote: bridged $65 → Ethereum L1 USDC の割引率 (1−着金/65)×100 | ≥ +0.35% |
| `queue_proxy_relay_fill_sec` | 同 Relay quote の `timeEstimate` | ≥ 300秒 |
| `queue_proxy_across_discount_pct` | Across suggested-fees: native USDC $65 L2→L1 の割引率 | ≥ +0.20% |
| `queue_proxy_across_fill_sec` | 同 Across の `estimatedFillTimeSec` | ≥ 300秒 |

- 閾値の根拠は既存実測の平常水準との対比のみ: Relay bridged 出口の平常
  割引は exp-031 で約0.05〜0.20%、Across L2→L1 の平常割引は exp-014 で
  約0.027%、fill は1〜7秒。**代理指標と公式キュー長の対応関係は未確認**
  であり、閾値は検証済みの混雑定義ではない。合格しても「代理指標が
  閾値を超えた局面で乖離が立った」と読むこと。
- Relay の bridged → L1 経路対応自体も未確認（exp-031 はハブ L2 宛てで
  確認済み）。Across native L2→L1 は exp-014 で取得確認済み。取得失敗は
  `warn` に ⚠️ で可視化し、ゼロで偽装しない。
- `queue_status`: `congested`（いずれか閾値超え）/ `normal`（両代理とも
  取得でき閾値以下）/ `partial_unknown`（片方だけ取得でき閾値以下）/
  `unknown`（両方失敗）。`queue_congested` 列は 1 / 0 / 0 / 空欄。
  空欄（判定不能）を 0（通常）と読んではいけない。
- Relay 429 対策は exp-031 と同じ（間隔1500ms＋対象別サーキット
  ブレーカー: 連続429×3で30ラウンド停止し `skipped:` と記録）。

### 指標（全行記録、26列）

| 列 | 定義 |
|---|---|
| `entry_out_usd` | 入口 quote の受取額（USD換算） |
| `raw_spread_pct` | 入口の額面比乖離 (entry_out/65 − 1)×100。ガス控除前、併記義務 |
| `exit_out_usd` | 出口（同チェーンで戻す）quote の受取額 |
| `roundtrip_net_pct` | **判定値**。出口込み往復 net（両スワップのガス控除後）。ガス表示が欠けたら空欄（0で偽装しない） |
| `gas_usd` | 入口＋出口のガス合計（Paraswap 表示値、推計） |
| `queue_proxy_*` | 上表の代理指標4列。取得失敗時は空欄 |
| `queue_congested` / `queue_status` | 混雑トリガー判定（上記） |
| `candidate` / `qualified` | **混雑時かつ buy_bridged のみ** net ≥ +0.10% / net ≥ +0.25%（sanity 通過・EXIT_CHECK 非該当時） |
| `net_above_threshold` | ゲート前の事実: 混雑・方向を問わず net ≥ +0.25% か。通常時乖離の再集計用で、合格集計には使わない |
| `is_episode` / `episode_id` | qualified エピソードの初回行。件数はこの合計 |
| `exit_check_required` | `|raw_spread_pct| > 5%` の行（出口確認必須、qualified 除外） |
| `source_type` | 全行 `pool_quote`（想定。下記留保） |
| `error` / `warn` | 入口・出口の取得失敗は error（⚠️ 付き）、代理指標の失敗・sanity NG・EXIT_CHECK・Relay 冷却は warn に分離記録 |

sanity: 入口受取が額面の0.5〜2.0倍を外れたら異常値として candidate /
qualified に数えず warn に残す。

エピソードの数え方（判定前に固定）: 同一対象・同一方向で qualified が
連続する区間を1エピソードとする。非 qualified 行が来るか、qualified の
空白が60分を超えたら区間は切れる。プロセス再起動で履歴はリセットされる。

## 合格の形

- **`queue_congested=1` かつ `buy_bridged` 方向で、出口込み往復 net
  （`roundtrip_net_pct`）≥ +0.25% の qualified エピソード
  （`is_episode` 合計）が14日で5件以上**。
- 通常時（`queue_congested=0`）・判定不能（空欄）・対照方向
  （`buy_native`）の乖離は、net が閾値を超えても合格集計に入れない。
- 観測期間: 14日間（既定 4032回 × 300秒）。

## 終了条件（Fail Fast）

- **`window_coverage < 50%`** で終了判定。`window_coverage` は観測窓の
  想定行数に対する有効行（error なし、かつ `queue_status` が
  `unknown` でない行）の割合。日次集計で判定する（コード内の
  `window_coverage_pct` / `should_terminate` が定義の正）。
- **往復 net 中央値 ≤ 0 が7日継続**で終了判定。中央値は日ごとに
  混雑行（`queue_congested=1` かつ `buy_bridged`）の
  `roundtrip_net_pct` で取る。混雑行がゼロで中央値が未定義の日は
  継続日数に数える（混雑が来ないこと自体が仮説の不成立材料。
  中央値を0と偽装するのではなく「未定義」として扱う）。
- 上記に当たらなくても14日で合格の形（5エピソード）に届かなければ終了。
  最大 net・混雑行数・通常時との差を数字で残し、「混雑自体が来なかった」
  のか「混雑時に乖離が立たなかった」のか「入口はずれたが出口で消えた」
  のかを分けて読む。
- エラーは ⚠️ で可視化する。403/429 は再試行せず即記録する。

## コスト前提

- サイズ $65（約¥10,000、資金ルール内）。dry-run のみ、秘密鍵なし、
  無料 API・鍵なし（Paraswap / Relay / Across）。
- プール手数料・価格影響は Paraswap quote に内包。ガスは両 quote の
  表示値を控除（推計値であり実測ではない。`raw_spread_pct` 併記で
  再集計可能）。ガス表示が欠けた行は net を空欄にする。
- `maxImpact=100` を付ける: 乖離そのものが測定対象のため（exp-021 実測）。

## 正直な留保・未確認事項

- **公式キュー長は直接測っていない（未確認）**。代理指標（Relay/Across の
  L2→L1 割引率・fill 時間見込み）が公式ブリッジ出金キューの混雑を
  反映するかは未検証であり、LP 在庫・手数料改定など別の要因でも動く。
  公式ブリッジの出金待ち表示・キュー長 API の有無は未確認。裏取りできたら
  代理指標の妥当性を別途検証すること。
- Relay の bridged → L1 経路対応は未確認。対応が無ければ Relay 代理指標は
  常時 ⚠️ 失敗となり、判定は Across 代理指標のみ（`partial_unknown` /
  Across 閾値超えで `congested`）で回る。その場合は閾値の非対称を
  判定時に明記すること。
- `source_type=pool_quote` は想定値。実際の取得は Paraswap（アグリゲーター）
  経由 quote であり、単一プールの直接 quote ではない。合格しても昇格前に
  プール直接 quote での再測と checklist v2 が要る。
- quote は約定ではない。実際に取るには対象チェーンに native / bridged
  両方の原資とガス用ネイティブトークンが要り、2レグはアトミックでない。
  混雑局面では出口 quote 自体が急変・消失しうる（exp-009 の構造）。
  合格しても実行可能性の精査に進むだけ。
- 対象は3件固定。「乖離が無かった」は「この3対象・この代理指標定義で
  無かった」と読むこと。混雑トリガーが14日で一度も立たなければ、
  仮説は未検証のまま終了条件（中央値未定義7日継続）で閉じる。

## 実行

- `cargo run --release`（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても
  CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 6行、26列）
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `QUEUE_RELAY_DISCOUNT_PCT` /
  `QUEUE_ACROSS_DISCOUNT_PCT` / `QUEUE_FILL_SEC` /
  `PARASWAP_INTERVAL_MS` / `RELAY_INTERVAL_MS` /
  `RELAY_COOLDOWN_ROUNDS` を環境変数で上書き可。閾値系の変更は判定を
  無効にする
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

（未開始。2026-12-20 実装、push 承認待ち。判定後にここへ数字と判定を書く）
