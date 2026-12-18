# 009 同チェーン内ラップド資産ペッグ乖離（型④の正攻法）

## 背景（2026-12-16 panel 新ネタB、次候補・判定キュー空き待ち）

- exp-006 の教訓: ブリッジを自分で跨ぐと時間と手数料で負ける。代わりに
  「1つのチェーン内に複数存在するラップド資産」（USDC vs USDC.e、USDbC vs USDC、
  axlUSDC vs USDC 等）のペッグ乖離を同チェーン内で拾う。atomic に完結しガスも安い。
- 狙い目: ブリッジ入出金停止や大口リバランスでペッグが 0.3〜1.5% 崩れ、
  数分〜数時間で 1:1 に戻る局面（panel）。平常時はほぼ 1:1 のはずで、
  それ自体が「普通の日」の基準になる。
- 教訓（2026-12-16 判定）: 合格の形は quote 差ではなく手数料後往復 net で書く。
- 状態: 判定キューは exp-007 / 008 で埋まっているため、これは次候補の準備。
  測定開始は判定キューが空いてから（2026-12-16 時点では未開始）。

## 何を測るか

対象8ペア（公正比 1.0 のステーブル同士。2026-12-16 curl 実測で選定）:

| 対象 | プール | 流動性 / 24h出来高（12-16実測） | プール比 | 実行quote |
|---|---|---|---:|---|
| arb-usdc-usdce | Camelot v3 USDC/USDC.e `0xc86eb7…bfcd` | $64k / $336k | 1.00064 | Paraswap 可 |
| arb-usdc-usdt | Uniswap v3 0.01% `0xbe3ad6…eef6` | $670k / $2,231k | 1.00002 | Paraswap 可 |
| base-usdbc-usdc | Uniswap v4 USDbC/USDC `0x867dbb…832c4` | $21k / $151k | **1.00463** | Paraswap 可 |
| base-axlusdc-usdc | Curve axlUSDC/USDC/USDbC/crvUSD `0xf6c5f0…390d1f` | $122k / $4.5k | 0.99995 | Paraswap 試行 |
| sonic-usdce-usdt | Shadow 0.01% `0x9053fe…ee8e7` | $534k / $1.5k | 1.00068 | 不可（下記） |
| sonic-usdce-scusd | Shadow 0.01% `0x2c1338…0f12ac` | $31k / $1.4k | 1.00000 | 不可 |
| unichain-usdc-usd0 | Uniswap v4 0.01% `0x77ea9d…9c9` | $148k / $19.6k | 1.00111 | Paraswap 可 |
| unichain-usdc-usdt | Uniswap v4 0.05% `0x3d4d39…a7` | $10k / $46 | **1.00777** | Paraswap 可 |

2段構えで測る（1ラウンド = 8行、5分間隔）:

- **signal_dev_pct**: GeckoTerminal 無料API（鍵なし）のプール価格比 − 1。
  「どこで何が起きたか」のシグナル。panel の検知帯 0.995 / 1.005 に対応。
- **net_exec_pct**: Paraswap 実行 quote（$65 ≒ ¥10,000、両方向）の良い方の
  片道乖離 − ガス%。ペッグへ戻す出口が別途ある前提の「取れる分」の上限。
  あわせて roundtrip_net_pct（A→B→A の往復コスト）も記録する。

### 2026-12-16 実測で分かったこと（設計の根拠）

- Base USDbC/USDC はプール比 **1.00463**（+0.46%）と検知帯に近いが、
  Paraswap quote は USDC→USDbC $65→65.001、逆方向 $65→64.998 とほぼ 1:1。
  **薄いプール（$21k）の spot 乖離は実行では取れない**（exp-001/005 と同じ構造）。
  だから判定は signal でなく net_exec で行う。
- Unichain USDC→USD0 quote は $65→65.062（+0.095%）。USD0 の小さい割引が
  実行 quote にも残っていた。閾値 +0.30% には届かないが、分布の裾として記録価値あり。
- Paraswap は Base (8453) / Arbitrum (42161) / Unichain (130) で quote 可、
  Sonic (146) は対応リスト掲載なのに `Invalid network`（exp-007 と同じ）。
  Sonic 2ペアは signal のみ記録し、net_exec は空欄（空欄の理由はこの行）。
- DefiLlama coins でも USDC.e / USDbC の参照価格は取れる（confidence 0.99）が、
  ネイティブ USDC とほぼ同値で乖離検知には鈍いため v1 では使わない。

### 正直な留保

- net_exec は片道 quote 乖離の上限値。実際に取るには「割安側を買って
  ペッグで売る/戻す」出口（別プール・ブリッジ償還・保有継続）が要り、
  その出口コストは未測。合格しても即実弾ではなく、出口検証に進むだけ。
- プール比は spot で約定ではない。出来高の薄いプール（unichain-usdc-usdt
  vol24 $46 等）の比は陳腐化しうる。判定時は vol24_usd を併せて見る。
- 全対象トークンを 6 桁前提で quote している（USD0 / Unichain USDT の桁数は
  quote 結果の妥当性からの推定で未確認。桁数が違えば quote が異常値/エラーに
  なり error 列か乖離の跳ねとして見える）。
- LST 同士（wstETH/weETH 等）は交換レート自体が時間で動くため公正比 1.0 で
  測れず、v1 対象外。入れるなら基準レート（DefiLlama 価格比）との差で測る別設計。

## 合格の形

- **net_exec +0.30% 以上が10分以上持続するエピソードが、14日間で3回以上**
  （同一ペアの連続は1エピソードと数える）。
- 観測期間: 14日間（判定キューが空いた日から。既定実行は7日分なので
  2週目は再起動する）。

## 終了条件（Fail Fast）

- 開始7日時点で net_exec 最大 < +0.10% かつ signal_dev 最大 < 0.30%
  （vol24 $1k 未満の陳腐化プールを除く）なら即終了。
- signal だけ大きく net_exec が伴わない状態が続く場合は「取れない乖離」と
  して終了寄りの判定材料にする（Base USDbC の実測がその典型）。
- 取得失敗は error 列に残し、「0件」と「取得失敗」を区別する。

## 実行

- `cargo run --release`（既定 2016回 × 300秒 = 7日分。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象8行）
- 調整: `THRESHOLD_PCT` を環境変数で上書き可
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果・判定（2026-12-18 終了）

測定フリー・判定ゲート制（2026-12-17改定）で判定キュー空きを待たず測定開始。
夜間測定（2026-12-17 23:43〜12-18 07:52、77ラウンド）で Unichain USDC/USDT が
全ラウンド net_exec +0.65%前後を持続。他7ペアは net_exec 最大 +0.12% で閾値未達。

出口検証（2026-12-18、panel条件: 出口込み net < +0.30% なら「取れない乖離」で終了）:

| 項目 | 値 |
|---|---:|
| 入口 USDC→USDT（Paraswap、$65） | 65.431 USDT（+0.664%） |
| 割安の正体 | 非正規 bridged USDT（総供給51,852枚、価格$0.994）。正規は USD0/USDT0 |
| 最良出口（USDT→USD0＋Across→Optimism） | 着金64.959、出口込み net **−0.064%** |
| 他出口 | Across Base −0.067%、Arbitrum −0.071%、同チェーン往復 −0.139%、Relay −0.146〜−0.221% |
| Across直接 | bridged USDT は Unsupported token |

出口側の割引（額面比 −0.71〜−0.88%）が入口の +0.664% を全て食い、全ルート net マイナス。
乖離が持続していたのは出口摩擦が価格に織り込まれていたため。

**判定: 「取れない乖離」で終了**（panel条件該当、FJ承認 2026-12-18）。
留保: 公式ブリッジ7日出口のみ理論上 +0.39〜+0.50% だが、canonical mapping 未確認・
7日拘束・利益約¥40/週で、続けるなら別実験として起案すべき水準。
