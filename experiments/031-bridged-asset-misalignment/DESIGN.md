# 031 ブリッジ資産ずれ拡張（型④、exp-009 / exp-022 のターゲット拡張）

## 背景・位置づけ

- 同一チェーン内に native USDC と bridged 版（USDC.e / USDbC）が並ぶ
  チェーンでは、ブリッジ入出金の停止・大口リバランス・出口摩擦の変化で
  ペッグがずれることがある。exp-009（同チェーン内ラップド資産ペッグ乖離）は
  Arbitrum / Base / Sonic / Unichain の8ペアを測り、Unichain bridged USDT の
  入口 +0.664% が出口込み最大 −0.064% で「取れない乖離」と判定して終了した。
- 本機はその拡張として、対象を **出口込み定義のまま** Optimism / Polygon を
  含む5対象に広げ直し、出口に「同チェーンで戻す」だけでなく
  「Relay でハブチェーンの native へ出す」経路を最初から組み込む。
  exp-022（Soneium USDC.e の canon gap）はチェーン跨ぎの出口プレミアム側で、
  同チェーン内の native/bridged ずれとは測る対象が違う。
- 既存機への直接追加でなく新規番号（031）にした理由: exp-009 は判定済みで
  終了しており、対象追加は終了判定の記録を汚す。exp-022 は測定中で
  CSV スキーマ・合格条件が固定済み。拡張の意図は対象範囲に明記する。
- 教訓の反映: 合格の形は入口 quote の片道乖離でなく**出口込み・ガス後
  往復 net**（exp-009 出口検証）。`raw_spread_pct`（入口の額面比乖離）を
  全行併記し `source_type` 列を持つ（panel 改善）。行数でなく
  エピソード数で数える。

## 何を測るか

60秒間隔・7日（既定 10080回）。$65（約¥10,000）相当、全対象6桁。
対象5件（判定前に固定）:

| target | chain | native | bridged | Relay 出口ハブ |
|---|---|---|---|---|
| arb-usdc-usdce | Arbitrum 42161 | USDC | USDC.e | Base USDC |
| op-usdc-usdce | Optimism 10 | USDC | USDC.e | Base USDC |
| polygon-usdc-usdce | Polygon 137 | USDC | USDC.e | Base USDC |
| base-usdc-usdbc | Base 8453 | USDC | USDbC | Arbitrum USDC |
| unichain-usdt0-usdt-control | Unichain 130 | USDT0 | bridged USDT | Base USDC |

最後の1件は**対照対象**: exp-009 で入口 +0.664% / 出口込み最大 −0.064% と
確定済みのペア。同じ出口込み定義で再測し、定義が「取れない乖離」を
正しく弾くことの検算に使う。対照対象だけで合格エピソードが立つ場合は
定義か市場構造が変わった合図として、昇格前に精査する。

方向ごとに1行（1ラウンド = 10行）:

- **`buy_bridged`**: native $65 → bridged（Paraswap 入口 quote）。
  出口は (a) 同チェーンで native へ戻す Paraswap quote（受け取った
  bridged 数量そのまま投入）と、(b) Relay でハブチェーンの native へ
  出す quote の**良い方**。`exit_via` に採用経路を記録する。
- **`buy_native`**: bridged $65 → native（Paraswap 入口 quote）。
  出口は同チェーンで bridged へ戻す Paraswap quote。
  （native 側にはブリッジ出口の概念が無いため (b) は空欄）

### 指標（全行記録、21列）

| 列 | 定義 |
|---|---|
| `entry_out_usd` | 入口 quote の受取額（USD換算） |
| `raw_spread_pct` | 入口の額面比乖離 (entry_out/65 − 1)×100。ガス控除前、併記義務 |
| `exit_same_out_usd` / `net_same_pct` | 同チェーン出口の受取額と出口込み net（ガス2tx控除後） |
| `exit_bridge_out_usd` / `net_bridge_pct` | Relay ハブ出口の受取額と出口込み net（buy_bridged のみ） |
| `exit_via` | 採用した出口（`same_chain` / `bridge`） |
| `roundtrip_net_pct` | **判定値**。採用出口の net |
| `gas_usd` | 入口＋採用出口のガス合計（Paraswap / Relay 表示値） |
| `candidate` / `qualified` | net ≥ +0.10% / net ≥ +0.20%（sanity 通過時のみ） |
| `is_episode` / `episode_id` | qualified エピソードの初回行。件数はこの合計 |
| `source_type` | 全行 `exec_quote`（入口・出口とも実行 quote） |
| `error` / `warn` | 入口・出口の取得失敗は error、片出口だけの失敗・sanity NG・Relay 冷却は warn に分離記録 |

sanity: 入口受取が額面の0.5〜2.0倍を外れたら異常値（桁数違い・別トークン・
stale）として candidate / qualified に数えず warn に残す。

エピソードの数え方（判定前に固定）: 同一対象・同一方向で qualified が
連続する区間を1エピソードとする。非 qualified 行が来るか、qualified の
空白が60分を超えたら区間は切れる。プロセス再起動で履歴はリセットされる。

### 2026-12-20 実測（設計の根拠、VM から python）

$65 相当、鍵なし quote。

| 対象 | 入口 native→bridged | 入口 bridged→native | Relay 出口 bridged→ハブ native |
|---|---:|---:|---:|
| Arbitrum | 65.000296 | 64.997398 | 64.966560（Base） |
| Optimism | 65.000099 | 64.998547 | 64.964371（Base） |
| Polygon | 64.999955 | 64.997963 | 64.951494（Base） |
| Base | 64.999715 | 64.999535 | 64.871550（Arbitrum） |
| Unichain（対照） | — | — | 64.452099（Base、bridged USDT） |

- 平常時の水準: 入口乖離は ±0.005% 以内でほぼ par。Relay 出口は
  −0.05〜−0.20% の目減り（対照対象は −0.84%）。出口込み net は
  平常時マイナスが基準で、合格水準 +0.20% には平常時から
  約0.25pp 以上の振れが要る（ブリッジ停止・在庫偏り・障害局面が候補）。
- Avalanche USDC/USDC.e は Paraswap が HTTP 400（対応チェーン一覧に
  43114 はあるが quote が返らない）ため対象外。Linea / Mantle / Scroll 等は
  bridged 版の公式アドレスを実測で裏取れなかったため v1 対象外
  （アドレスを推測で入れない。裏取りできたら拡張候補）。
- 全対象トークンの decimals=6 を DefiLlama coins で確認
  （Unichain の native 側は USDT0、bridged 側は USDT と表示される）。
- Relay 429 対策は exp-010 と同じ（呼び出し間隔1500ms＋対象別
  サーキットブレーカー: 連続429×3で30ラウンド Relay 出口を止め、
  停止中は warn に `skipped:` と記録して同チェーン出口だけで判定する。
  実APIエラー率の分母から skipped を除いて集計すること）。

## 合格の形

- **出口込み往復 net（`roundtrip_net_pct`）≥ +0.20% の qualified
  エピソード（`is_episode` 合計）が7日で5件以上**。
- 対照対象（unichain-usdt0-usdt-control）のエピソードだけで合格形に
  届いた場合は、昇格前に定義・市場構造の変化を精査する（上記）。
- 観測期間: 7日間（既定 10080回 × 60秒）。

## 終了条件（Fail Fast）

- **7日で qualified エピソード5件未満なら終了**。最大 net・最大
  raw_spread・方向別内訳を数字で残し、「ずれ自体が無かった」のか
  「入口はずれたが出口で消えた」のかを分けて読む。
- **72時間時点で候補（net ≥ +0.10%）0件、かつ最大 net < 0% なら
  早期終了寄り**の判定材料にする（集計表を見て FJ / panel が判定）。
- エラー率20%超（error 行 / 全行、skipped 除く）で測定不能なら終了寄り。
  403/429 は再試行せず即記録する。
- 入口 raw_spread だけ大きく出口込み net が伴わない状態が続く場合は
  「取れない乖離」として終了寄りに読む（exp-009 と同じ構造）。

## コスト前提

- サイズ $65（約¥10,000、資金ルール内）。
- プール手数料・価格影響は Paraswap quote に内包。ブリッジ手数料は
  Relay 着金額に内包。ガスは両 quote の表示値を控除（推計値であり
  実測ではない。`raw_spread_pct` 併記で再集計可能）。
- `maxImpact=100` を付ける: 乖離そのものが測定対象のため、既定では
  大きい乖離の quote が返らない（exp-021 実測）。

## 正直な留保

- quote は約定ではない。実際に取るには対象チェーンに native / bridged
  両方の原資とガス用ネイティブトークンが要り、2レグはアトミックでない。
  Relay 出口は着金時間中に復路条件が変わりうる。合格しても
  実行可能性の精査に進むだけ。
- bridged 版の割安は「公式ブリッジ償還が止まっている/遅い」ことの
  価格付けである可能性がある。その場合 Relay 出口も同時に細るため、
  出口込み net が立つ局面自体が稀で、立っても実行時に出口が消える
  リスクを精査すること（exp-009 の構造）。
- ガス表示値は推計。Polygon / Arbitrum のガス急騰時は net が上振れ側に
  ずれる。判定時は `gas_usd` 列の分布も併せて見ること。
- 対象は5件固定。Linea / Mantle / Scroll / zkSync 等の bridged 資産は
  アドレス裏取りが済むまで対象外であり、「ずれが無かった」は
  「この5対象で無かった」と読むこと。

## 実行

- `cargo run --release`（既定 10080回 × 60秒 = 7日分。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 10行、21列）
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `PARASWAP_INTERVAL_MS` /
  `RELAY_INTERVAL_MS` / `RELAY_COOLDOWN_ROUNDS` を環境変数で上書き可。
  閾値系の変更は判定を無効にする
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

（未開始。2026-12-20 実装、push 承認待ち。判定後にここへ数字と判定を書く）
