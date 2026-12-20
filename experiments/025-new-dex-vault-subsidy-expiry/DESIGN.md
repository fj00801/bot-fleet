# 025 新規DEX/Vault初週のガス・手数料補助切れ乖離（型①②）

## 背景・仮説

- 新規 DEX / Vault のプールは初週、ガス補助・手数料リベート・LP インセンティブ
  （型②）で裁定と流動性が人為的に厚くなり、価格が同一ペアの深い参照プールに
  張り付く。補助が切れる初週後半〜7日目に LP・裁定が細ると、プール価格が
  参照プールから乖離したまま残る窓が出るのではないか（型①新規ローンチ初期歪み
  との複合）。誰が損をするか: 補助前提で張り付いた価格のまま取引する後続の
  ユーザーと、補助切れに気づかず流動性を置き続ける LP。
- $65（約¥10,000）規模では補助なしガスが net を支配しうるため、判定は
  **補助切れ後の実コスト（補助なしガス前提）** で行う。補助が効いている間の
  見かけの安さは合格に数えない。
- 教訓の反映: 合格の形は quote 差でなく手数料後往復 net で書く（2026-12-16
  判定）。出口込みでないと数えない（exp-009）。行数でなくエピソード数で数える。
  推計を含むため `raw_spread_pct` を全行併記し、`source_type` 列を持つ
  （2026-12-19 panel 改善）。

## 何を測るか

300秒間隔で、age≤7日（初週）のプールを自動発見し、同一ペアの深い参照プール
への出口込み往復 net を測る。既定 864回 × 300秒 = 72時間。$65 相当（`TRADE_USD`）。

### 対象の発見（無料API・鍵なし、2026-12-20 実測で取得可を確認）

| ソース | 用途 | 実測 |
|---|---|---|
| GeckoTerminal `networks/{net}/new_pools` | 新規プール発見 | base/arbitrum/solana/unichain とも HTTP 200。`pool_created_at`・`reserve_in_usd`・価格・dex_id が取れる |
| GeckoTerminal `trending_pools` / `pools` | 初週後半（age 3〜7日）のプール補完 | new_pools は最新20件だけのため、補助切れが近い後半プールはこの2つから拾う |
| GeckoTerminal `networks/{net}/tokens/{addr}/pools` | 出口（参照）プール候補 | 同一トークンのプール一覧。同一ペア・最深を選ぶ |
| DefiLlama `api.llama.fi/protocols` | 新規 venue 照合 | `listedAt`≤7日かつ category が Dexs/Yield/Liquidity Manager 系を抽出（2026-12-20 実測で直近14日116件）。6時間ごとに更新 |

対象フィルター（判定前に固定、env 上書きは判定を無効にする）:

| 条件 | 既定 |
|---|---|
| pool age | 0〜7日（初週のみ） |
| reserve | $10k〜$2M |
| 出来高 h24 / txns h24 | $5k 以上 / 50件以上 |
| ペア構成 | 片側がメジャー（USDC/USDT/WETH/ETH/SOL/WBTC 等）。両側非メジャーは参照価格の信頼性が無く対象外 |
| 1ラウンド上限 | 10プール（age が大きい＝補助切れが近い順、同順位は reserve 深い順） |

出口（参照）プール: 同一トークンペア・別アドレスで reserve が $50k 以上かつ
対象プール以上、最も深いもの。無ければ net は空欄＋`warn=no_reference_pool...`
（出口未測定を候補なしと混ぜない）。

### 指標（全行記録）

| 列 | 定義 |
|---|---|
| `pool_age_days` / `subsidy_phase` | 初週内の位置。`d0_1` / `d1_3` / `d3_7`（補助切れ本命区間） |
| `venue_match` / `venue_listed_age_days` / `venue_kind` | DefiLlama listedAt≤7日プロトコルとの保守的完全一致（1/0、リスト取得失敗時は空欄＝不明）。`WATCH_DEX_IDS` 指定 dex は 1。kind は dex/vault（カテゴリ優先、無ければ dex_id ヒューリスティック） |
| `minutes_since_subsidy_end` / `in_subsidy_expiry_window` | `SUBSIDY_DEX_ID`+`SUBSIDY_END_TS` で補助終了時刻が判明した venue のみ記録（終了後24h窓）。未設定は空欄 |
| `target_price_usd` / `reference_price_usd` | 対象資産のプール価格（向き合わせ済み） |
| `raw_gap_pct` / `raw_spread_pct` | (参照/対象−1)×100 とその絶対値。コスト控除前、`net = raw_spread − cost` |
| `fee_cost_pct` | 両プール手数料合計。プール名の % から取得、不明時は前提0.30%（`fee_known=0` で区別） |
| `impact_cost_pct` | 価格影響近似 (trade/reserve) 両レグ合計%（exp-007 と同じ近似） |
| `gas_usd_2tx` / `gas_pct` | 補助なしガス前提（往復2tx）。solana $0.02、base/arbitrum/unichain $0.10、その他 $0.20 |
| `direction` | `buy_target_sell_reference` / `buy_reference_sell_target` |
| `roundtrip_net_pct` | **判定値**。出口込み往復 net |
| `candidate` / `qualified` | net ≥ +0.10% / +0.45%（sanity 通過時のみ） |
| `is_episode` / `episode_id` | 合格エピソードの初回行。件数はこの合計（行数ではない） |
| `sanity_ok` | \|raw_gap\| ≤ 10%。超えたら stale/詐欺/別トークン疑いで候補・合格にしない |
| `source_type` | 全行 `pool_quote`（GeckoTerminal プール価格＋手数料） |
| `error` / `warn` | 取得失敗は error（429 は再試行せず残り対象を `skipped:` で明記）。出口なし・sanity NG・venue 不明は warn。失敗を「乖離なし」と誤読しない |

### エピソードの数え方（判定前に固定）

同一プール・同一方向で qualified が連続する区間を1エピソードとする。
非 qualified 行が同じプールに来るか、qualified の空白が60分を超えたら区間は
切れる。プロセス再起動で履歴はリセットされる（再起動直後の qualified は
新エピソードとして数えるため、判定時は再起動時刻を CSV の timestamp の
空白で確認すること）。

## 合格の形

- **出口込み往復 net ≥ +0.45%（`pool_quote`）の qualified エピソードが、
  開始から24時間区切りで各区間2件以上（72時間で計6件以上）**。
- 観測期間: 72時間（既定 864回 × 300秒）。
- 合格しても即昇格ではない: ①補助の実在・終了時刻の裏取り（venue 公式発表等。
  `venue_match=0` のプールだけで合格した場合は「新規プール乖離」であって
  補助切れ仮説の証明ではない）②実行 quote での再測（pool spot は約定ではない）
  ③素性確認（honeypot・売却税・LP ロック。lead-scanner 第0関門の観点）と
  checklist v2 が要る。

## 終了条件（Fail Fast）

- **48時間時点で候補（net ≥ +0.10%）が0件、または最大 net < +0.10% なら終了**
  （判定は CSV 集計表を見て FJ / panel が行う。最大 net・raw_spread 最大・
  subsidy_phase 別内訳を数字で残す）。
- 72時間で合格の形（各24h区間2エピソード以上）に届かなければ原則終了。
  エピソードが特定1日に偏る場合は「補助切れイベント単発」として記録し、
  継続は panel 判定。
- エラー率が20%超（error 行 / 全行、skipped 除く）で測定不能なら終了寄りの
  判定材料にする。403/429 は再試行せず error 列に即記録する。
- 対象プール0件のラウンドが続く場合も「候補なし」ではなく
  `warn=no_target_pools...` 行として残る。発見自体が枯れたらそれも判定材料。

## コスト前提

- サイズ $65（約¥10,000、資金ルール内）。
- プール手数料: 名前から取得できた実値、不明時は前提0.30%（`fee_known` で区別し
  raw_spread から再集計可能）。
- 価格影響: trade/reserve 近似。集中流動性プールでは過大評価側（保守的）。
- ガス: 補助なし前提（上表）。チェーン混雑時は実ガスが上振れしうる。
- 両側に原資を置く前提の片道裁定。リバランス費用・ブリッジ費用は含めない
  （同一チェーン内プール間のみ測るため）。

## 正直な留保

- **補助の有無・終了時刻は公開APIで直接取れない。** 本実験が測るのは
  「初週プールの参照プール比乖離」であり、補助切れは age（subsidy_phase）と
  DefiLlama listedAt 照合（venue_match）による代理指標。補助が実在しない
  プールも混ざるため、合格＝仮説証明ではない（昇格前に裏取り必須）。
- DefiLlama `listedAt` は掲載時刻でありローンチ時刻ではない。venue 照合は
  保守的完全一致のみで、表記ゆれは取りこぼす（venue_match=0 は「新規でない」
  ではなく「照合できなかった」を含む）。
- GeckoTerminal プール価格は spot であり約定 quote ではない。更新遅延
  （stale）で見かけの乖離が出うる。sanity 上限10%とエピソード数え方は
  その緩和だが、合格候補は実行 quote 再測が前提。
- 新規プールは詐欺・rug・honeypot の巣でもある。本実験は素性確認をしない
  （測定のみ）。qualified が出ても素性確認なしに実弾に進まない。
- 参照プールも同じく若い場合がある（新規トークンでは全プールが初週）。
  「深い側」を出口とする相対測定であり、成熟市場価格との乖離ではない。
- 手数料不明プールは前提0.30%で計算する。実手数料が大きく違うプールでは
  net が歪む（fee_known=0 行は判定時に分けて見る）。

## 実行

- `cargo run --release`（既定 864回 × 300秒 = 72時間。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象プール行＋取得失敗行）
- 調整: `NETWORKS` / `MAX_TARGETS` / `CALL_INTERVAL_MS` / `GAS_USD_2TX` /
  `WATCH_DEX_IDS` / `SUBSIDY_DEX_ID` / `SUBSIDY_END_TS` を環境変数で上書き可。
  閾値・フィルター系（`THRESHOLD_PCT` 等）の変更は判定を無効にする
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

（未実施。2026-12-20 実装、push 承認待ち）
