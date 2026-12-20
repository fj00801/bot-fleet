# 022 非対称L2（Soneium/Abstract系）Canon/サードパーティ見積もり乖離（型④）

## 背景

- 入金は速い/安いのに、公式（canonical）出金が遅い非対称L2では、
  即時出口を担うサードパーティ（Relay / LI.FI 等のリレイヤー）の
  見積もりに出口プレミアム（着金額の目減り）が織り込まれる。
  在庫が偏る局面では逆に入口が甘くなり、出口込み往復で取れる
  乖離が生じうる、というのが仮説。
- 公式ブリッジは原則 1:1（par）だが時間がかかる:
  Soneium（OP Stack系）は出金約7日、Abstract（ZK Stack）は
  最大約24時間（資料により約3時間〜24時間）。この par 参照値と
  サードパーティ即時見積もりの差が「今すぐ出る」値段そのもの。
- exp-012（新興L2⇔Base、Soneium 出口 raw 約 −0.23% を実測）と
  exp-014（L2→L1 LP乖離）との違いは、公式 par を明示的な参照列
  （`canon_gap_pct`）として持ち、対応が消えた Abstract も
  プローブで記録し続ける点。exp-010（成熟L2間、往復 net 最大
  −0.052%・候補0件）の対照として、非対称側に乖離が残るかを見る。
- 教訓（2026-12-16 判定 / exp-009）: 合格の形は quote 差や片道の
  甘さではなく、出口込み・手数料後往復 net で書く。

## 何を測るか

Soneium ⇔ Ethereum / Base の USDC（Soneium 側は USDC.e、全て6桁）
両方向 × Relay = 4行/ラウンド、60秒間隔、$65 相当が本線。
LI.FI は鍵なし quote のレート制限が厳しいため（下記実測）、
360ラウンドに1回（約6時間に1回）同じ4経路をクロスチェック用に
プローブする。Abstract は Ethereum 両方向 × Relay を60ラウンドに
1回だけプローブする（LI.FI 未対応で枠を浪費しない）。

- **raw_spread_pct**: (着金額/65 − 1)×100。ガス控除前の純粋な乖離
  （panel 改善: 推計値を含む実験は raw_spread 併記）
- **oneway_net_pct**: raw_spread − 起点ガス%
- **canon_par_usd / canon_gap_pct**: 公式 par（$65）と
  (65 − 着金額)/65×100。正に大きいほど即時見積もりが par より
  悪い。出口行では出口プレミアム、入口行では入口コスト
- **canon_direct / canon_delay_h**: 公式ブリッジが直接つなぐのは
  Ethereum ⇔ 非対称L2 のみ（=1）。Base 経由は par と直接
  比べられないため参照扱い（=0）。遅延は出口方向のみ
  （Soneium 168h / Abstract 24h、入口・Base 経由は 0）
- **canon_exit_net_pct**: Ethereum→非対称L2 入口行のみ。
  入口 quote × 公式 par 出口 − 入口ガス% − claimガス%
  （`CANON_CLAIM_GAS_USD` 既定 $0.05）。出金ロック期間の
  時間コストは未価格付けのため判定には使わない
- **roundtrip_best_net_pct**: 往路 quote × 復路 quote（最良
  プロバイダ）− ガス2tx%。**判定はこれで行う**
- **above_candidate / above_threshold / episode_first**:
  往復 net ≥ +0.20%（候補帯）/ ≥ +0.35%（合格水準）/
  閾値超えエピソードの開始行。合格は行数ではなく
  エピソード数で数える
- **source_type**: 全行 `market_ref`（公式 par は市場価格では
  なく参照値）。panel 改善ルールにより合格しても仮昇格で、
  実行 quote / pool_quote での再測を通過するまで昇格キューに
  入れない
- **tool**: LI.FI の実経路（実測では `relaydepository`）。
  Relay と独立した見積もりではない点の明示用

### 対象の選定（2026-12-20 curl 実測が根拠）

$65 USDC、全て鍵なし quote。Across は available-routes に
Soneium / Abstract 経路が無いため叩かない。

| 経路 | Relay 着金 | LI.FI 着金 | 備考 |
|---|---:|---:|---|
| Base→Soneium | 64.971843 | 64.809360 | LI.FI は固定手数料0.25%込みで割高 |
| Soneium→Base | 64.849376 | 64.591997 | 出口 canon_gap: Relay +0.232% |
| Ethereum→Soneium | 64.971844 | 64.809361 | Relay 起点ガス $0.012 |
| Soneium→Ethereum | 64.840195 | 64.676293 | 出口 canon_gap: Relay +0.246% |
| Ethereum⇔Abstract | UNSUPPORTED_CHAIN | 未対応（400） | プローブのみ |

- 平常時の水準: 入口 canon_gap 約 +0.04%（Relay）に対し出口は
  +0.23〜0.25%。この非対称が「普通の日」の水準で、出口込み
  往復 net は約 −0.28% が基準。合格水準 +0.35% には平常時から
  約0.63pp の振れが要る（混雑・在庫偏り・障害局面が候補）。
- Abstract は exp-012 時点（2026-12-19）でも両社未対応だった。
  毎ラウンド叩くと skipped が量産されるため、60ラウンドに1回
  （約1時間に1回）のプローブに絞る。プローブで quote が
  取れ始めたら、その行は通常どおり記録されるが、本測定への
  格上げは測定条件を途中で変えないため次実験/再判定で行う。
- LI.FI はトークンアドレスが小文字でないと解決に失敗する
  （Ethereum USDC で実測）。全アドレス小文字で保持する。
- LI.FI 鍵なし quote はレート制限が厳しい: 2026-12-20 の実測では
  数回の取得後に 429 `Rate limit exceeded, retry in 1 hour` となり、
  スモーク実行（1ラウンド）でも LI.FI 4経路が全て取得失敗した
  （Relay 4経路は正常、往復 net 最良 −0.279%）。毎分4回の
  本線にはできないため、LI.FI は6時間に1回のプローブに絞る。
  プローブ行の error/skipped は分母が小さいため欠測率を
  押し上げない（通常ラウンドは Relay 4行のみ）。

### 正直な留保

- Soneium の対象は USDC.e（bridged）で正規 USDC ではない。
  exp-009 の教訓どおり、割安の正体が「非正規トークンの
  出口摩擦」の可能性がある。合格しても出口（償還・正規化）の
  精査なしに実弾判断には進まない。
- 公式 par は「7日待てば1:1」という参照値で、即時売却価格
  ではない。`canon_gap_pct` が大きくても、それ自体は取れる
  乖離ではない（取れるかどうかは往復 net が判定する）。
  `canon_exit_net_pct` もロック期間の時間コスト・価格変動
  リスク未価格付けの参考値。
- LI.FI の実経路は実測で Relay 系（`relaydepository`）であり、
  Relay と独立ではない。2社の一致を「裏取り」と読まないこと。
  LI.FI 固定手数料0.25%のため平常時は往復最良にほぼならない。
- 見積もりは約定ではない。実際に送るには各チェーンに USDC と
  ガス用 ETH が要り、着金時間中に復路見積もりが変わりうる。
  合格しても実行可能性の精査に進むだけ。
- claim ガス仮定（既定 $0.05）は L1 ガス次第で大きく振れる。
  raw_spread / canon_gap 併記により後から再集計できる形。

## 合格の形

- **出口込み往復 net（`roundtrip_best_net_pct`）≥ +0.35% の
  エピソード（`episode_first` の開始）が2回/日以上**、かつ
  **skipped 率 < 20%**（全行分母。error 率とは分けて集計）。
- `source_type=market_ref` のため、合格しても**仮昇格**
  （実行 quote での再測が必要）。
- 観測期間: 7日間（既定実行 10080回 × 60秒 = 7日分）。

## 終了条件（Fail Fast）

- **72時間時点で欠測率（error + skipped）> 40%** なら終了
  （測定不能）。error と skipped は分離記録し、内訳で読む。
- **72時間時点で往復 net の最大値が < 0%**（一度もプラスに
  ならない）なら終了。候補帯（≥ +0.20%）の有無も併せて記録。
- 403/429 は再試行せず error 列に即記録する。未対応応答
  （Abstract プローブ等）とサーキット停止行は error ではなく
  `skipped:` として分離記録する。
- 出口プレミアムだけが大きく往復が伴わない状態が続く場合は
  「取れない乖離」として終了寄りの判定材料にする
  （exp-009 と同じ構造）。

## 実行

- `cargo run --release`（既定 10080回 × 60秒 = 7日分。
  Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（通常4行/ラウンド、
  LI.FI プローブ時 +4行、Abstract プローブ時 +2行、23列、
  `source_type` 列付き）
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` /
  `CANON_CLAIM_GAS_USD` / `RELAY_INTERVAL_MS` /
  `LIFI_INTERVAL_MS` / `CIRCUIT_429_TRIP` /
  `CIRCUIT_COOLDOWN_ROUNDS` / `ABSTRACT_PROBE_EVERY_ROUNDS` /
  `LIFI_PROBE_EVERY_ROUNDS`
  を環境変数で上書き可
- 429 対策は exp-010/012/014 と同じ（Relay 間隔1500ms・
  LI.FI 間隔1000ms＋経路別サーキットブレーカー:
  連続429×3で30ラウンド停止→プローブ）。停止行は error 列に
  `skipped:` と明記し、実APIエラー率の分母から除いて集計する
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
