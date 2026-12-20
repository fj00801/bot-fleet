# 021 ポイント/報酬終了直後の LP 離脱ラグ観測（型② インセンティブ/ポイント乖離・専用）

## 背景・仮説

- LP 報酬（ポイント/エミッション、Aerodrome の gauge 報酬が典型）が終了・
  大幅カットされると、報酬目当ての LP が一斉に抜けてプールが薄くなる。
  薄くなったプールは通常の売買フローでも価格が市場からずれやすく、
  裁定資本が新しい流動性水準に適応するまでの間、venue 価格と市場価格の
  乖離が残る可能性がある。これが「報酬終了直後の LP 離脱ラグ」。
  誰が損をするか: 薄いプールに流動性を残したままの LP と、そこで不利な
  価格で約定する側。なぜ差が残るか: LP の撤退・再配置の遅れ、薄いプールへの
  裁定資本投入の遅れ（ガス・監視コストに見合わないと判断される）。
- exp-011（LRT/LST ディスカウント）・exp-018（LST APY 急変）との違い:
  あちらはトークン価格そのものの割安/追随遅れ、こちらは**報酬イベントを
  トリガーにプール単位で動的に対象を拾い**、そのプール（venue 限定 quote）と
  アグリゲーター最良出口の往復で測る。イベント窓の外は合格に数えない。
- 教訓の反映: 合格の形は quote 差でなく**出口込み往復 net**で書く
  （2026-12-16 判定、exp-009 出口検証）。推計値を含むため `raw_spread_pct`
  を全行併記し、`source_type` 列を持つ（2026-12-19 panel 改善）。
  出口がアグリゲーター最良のため `source_type=aggregator_best` で、
  **合格しても仮昇格（要再測）**。行数でなくエピソード数で数え、
  persist 再測で stale quote を排除する（exp-007 の同値問題）。

## 何を測るか

既定180秒間隔・72時間（1440ラウンド）。$65（約¥10,000）相当。

### イベント検出（型②の入口条件）

- DefiLlama yields `GET https://yields.llama.fi/pools`（無料・鍵なし）を
  既定15分ごとに取得し、測定可能プール（下記）の前回スナップショットと比較する。
  **初回スナップショットは基準のみでイベントにしない**（開始時点で既に
  終わっていた報酬を「直後」と偽装しない）。
- 測定可能プール: TVL $50k〜$5M、underlying 2トークン（EVM アドレス検証済み）、
  かつ venue 限定 quote が実測で返る project/chain の組合せだけ:
  Base `aero-slipstream`→`aerodromeslipstream|aerocl`（下記実測） / `uniswap-v3`→`uniswapv3` /
  `sushiswap-v3`→`sushiswapv3` / `pancakeswap-amm-v3`→`pancakeswapv3` /
  `camelot-v3`→`camelotv3`（Paraswap `includeDEXS`、2026-12-20 curl 実測）。
- イベント（前提: 直前 `apyReward >= 5pp`。閾値は判定前に固定）:
  | event_type | 条件 |
  |---|---|
  | `reward_end` | `apyReward` が 1pp 以下に下落 |
  | `reward_cut_lp_exit` | `apyReward` 下落 5pp 以上かつ50%以上、**かつ** TVL -10%以上 |
  | `lp_exit` | TVL -25%以上（報酬維持でも LP 離脱として窓を開く） |
  | `pool_disappeared` | プールが yields から消失（総プール数1万未満の部分データ時は検出しない） |
- `apyReward` が null は「不明」であって 0 ではない。終了扱いしない
  （ゼロ偽装禁止）。報酬カット単独（TVL 不変）は APY の分母（TVL/価格）変動で
  誤発火するためイベントにしない。
- イベント窓は検出後6時間。同一プールの再イベントは24時間空ける。
  同時測定は最大6イベント（報酬下落幅の大きい順）。上限超過はログに
  ⚠️ 件数として残し、未測定を「候補なし」と読ませない。
- yields 取得失敗時は基準スナップショットを更新せず、error 列に ⚠️ を残す。
  イベントが無いラウンドは `event_type=none` の heartbeat 行を書く
  （「候補0件」と「データなし」の区別）。

### 価格差と出口込み net（判定値）

イベント窓内のプールごとに両方向を測る（1イベント = 1行/ラウンド）:

- 入口: 対象 venue 限定 quote（Paraswap `includeDEXS`、`maxImpact=100`）。
  **単一 swap・対象 DEX の経路だけ有効**。多段経路は
  `venue_route_not_single` として quote_errors に残し、その方向は無効
  （多段価格をプール価格と偽らない）。同一 venue 内の複数プール分割は
  ありうるため、これは venue 水準の価格であり単一プール固定ではない
  （`venue_route` 列に poolAddresses を残す）。
- 出口: 受け取った数量をそのままアグリゲーター最良 quote（制限なし）で
  売り戻す。`roundtrip_net_pct = (売り戻し / 開始 - 1) × 100 - ガス2tx%`。
  ガスは Paraswap `gasCostUSD` 両レグ合計。プール手数料・価格影響は
  quote に内包。両方向の良い方を判定値とし、`net_a_pct` / `net_b_pct` も残す。
- `raw_spread_pct`（併記義務）: 採用方向のガス控除前 gross
  （`net = raw_spread - gas_pct` が成り立つ形）。
- サイズ決め: DefiLlama coins の価格・decimals で $65 相当を計算。
  価格欠落・confidence 0.5 未満は測定せず error 列に ⚠️ を残す。
- `candidate` = 窓内 net >= +0.10%。`qualified` = 窓内 net >= **+0.40%**。
- **persist**: qualified 時は60秒後に同方向を再 quote し
  `persist_60s_net_pct` を記録。persist でも +0.40% 以上**かつ**初回と
  同値でない場合だけエピソード候補とし、同一ペア（チェーン＋トークンペア）で
  1時間超途切れて再発した場合に別エピソードとして数える（`is_episode`）。
  `persist_same_value` は persist が初回 net と完全一致した行に1。
- 429 を受けたら15秒バックオフし再試行しない（exp-010/011 の教訓）。
  quote 間隔は既定3000ms。venue/出口の個別失敗は `quote_errors` 列、
  測定不能は error 列に分けて残す。

## 合格の形

- **出口込み往復 net >= +0.40% のエピソード（persist 通過・同値でない）が
  3件/日、すなわち72時間で9件以上**（`is_episode` 合計 >= 9）。
- **persist 同値率 < 15%**（qualified の persist チェックを母数とする。
  同値が多い場合は stale quote 疑いで合格にしない）。
- 集計は行数でなくエピソード数。`source_type=aggregator_best` のため
  合格しても**仮昇格**であり、venue 固定の再測と checklist v2 が要る。
- 観測期間: 72時間（既定 1440回 × 180秒。quote・persist 待機の分だけ
  実間隔は伸びる。timestamp が正）。

## 終了条件（Fail Fast）

- **開始24時間時点で候補（窓内 net >= +0.10%）0件、または最大 net
  < +0.10% なら終了**。集計時に「イベント自体が何件起きたか」
  （event_type 別件数・上限超過件数）と「イベント窓内の最大 net」を併記し、
  「報酬終了が来なかった」のか「来たが乖離が取れなかった」のかを区別する。
- 72時間でエピソード9件未満、または persist 同値率15%以上なら不合格として終了。
- 403/429 等で quote が安定取得できず測定不能なら終了寄りの判定材料にする
  （error 列・quote_errors 列に残し、「0件」と「取得失敗」を区別する）。

## 2026-12-20 実測（設計の根拠、VM から curl）

| 対象 | 結果 |
|---|---|
| yields `/pools` | HTTP 200、約10.7MB・約9秒、全15,535プール。`apyReward > 0.5pp` かつ TVL $50k 以上の2トークンプールは Base `aero-slipstream` が115件で最多（Ethereum curve 系は下記の理由で対象外） |
| Paraswap venue 限定 quote | Base USDC→WETH $65: aggregator 最良 0.042121 WETH / `aerodromeslipstream` 0.042116 / `aerodrome` 0.041901。`includeDEXS` が機能し、経路の exchange・poolAddresses が返る |
| Slipstream の2名義 | 同じ aero-slipstream でもプールにより `aerodromeslipstream` / `aerocl` のどちらかでしか返らない（USDC-METAC は aerocl のみで前者は no_route、WETH-VVV は両方可）。両名義を指定しないと測定可能プールを取りこぼす |
| maxImpact ガード | 既定では乖離の大きい venue quote が `ESTIMATED_LOSS_GREATER_THAN_MAX_IMPACT` で返らない（SOL-WETH 等）。乖離そのものが測定対象のため `maxImpact=100` を付ける（実測で quote が返ることを確認） |
| OP/Arbitrum aero-slipstream | `solidlyv3` 経路が多段で大幅に不利（OP USDC.e→WETH 0.036389 対 aggregator 0.042094）。単一プール価格として信用できないため対象外 |
| Curve 系 | Ethereum USDC→USDT で `curve` / `curvev2` とも「No routes found」。convex/stake-dao は vault であり venue ではないため対象外 |
| Sonic (146) | Paraswap が "Invalid network"（対応チェーン一覧に146を含むのに拒否）。対象外 |
| 平常時の往復 net | Base WETH-VVV（TVL $2.72M、apyReward 197.8pp）: 開始0.0421 WETH → venue で2.177865 VVV → aggregator 出口0.041688 WETH、ガス$0.0075込み net **約-0.99%**。合格ライン +0.40% には平常時から約1.39pp の乖離拡大が必要 |
| coins 価格 | `coins.llama.fi/prices/current/base:0x...` で価格・decimals・confidence が返る（WETH $1543.77 / VVV $29.56、confidence 0.99） |
| 強制イベント・スモーク | 閾値を緩めて6プールを強制発火させた動作確認（本観測ではない）では全6件 quote 取得成功、往復 net は -0.032〜-0.544%（平常時の分布）。測定可能プールは全15,535件中996件 |
| apyReward の変動 | Base aero-slipstream 上位プールでも `apyPct1D` が数十pp単位で日常的に動く（分母の TVL/価格変動）。だから報酬カット単独では発火させず TVL 下落を併記条件にした |

## 正直な留保

- **検出は「報酬終了の瞬間」ではなく yields 更新で観測できた時点。**
  DefiLlama の集計遅延＋15分スキャン間隔だけ遅れる。「直後」の数分は測れず、
  測れるのは検出後6時間窓の残存乖離。epoch 切替（Aerodrome は週次）のように
  時刻が読める報酬終了は、裁定参加者も待ち構えるため乖離が残りにくい。
- TVL 下落は USD 建てであり、トークン価格下落でも起きる（LP 離脱の証明ではない）。
  event_type 別に集計し、`lp_exit` 単独の合格は特に精査すること。
- `pool_disappeared` は adapter 変更・データ不整合でも起きうる。合格が
  この型に集中したら、まずプールの実在と出口を確認すること。
- 出口は aggregator_best であり、実執行では出口レグのルート・スリッページが
  quote と変わりうる。入口 venue quote も約定ではない。2レグはアトミックでなく、
  レグ間で価格が動く。persist は持続の目安であって約定保証ではない。
- 対象トークンは動的スキャンのため、素性の薄いトークン（トークン化株式・
  ミーム等）が混ざりうる。合格候補が出たら checklist v2 の前にトークンの
  素性・出口（売れるか）を確認すること（lead-scanner の素性フィルター教訓）。
- 同時6イベント上限により、epoch 切替で大量に同時発生した場合は
  報酬下落幅の大きい順に切り捨てる。切り捨て件数はログの ⚠️ で数える。
- 72時間で報酬終了イベントが9件分のエピソードを生む保証はない。
  来なければ Fail Fast 条件どおり終わり、それ自体が「頻度が足りない」
  という判定材料になる。
- 合格しても即実弾ではなく、venue 固定再測（仮昇格の解消）と
  checklist v2・出口検証に進むだけ。

## コスト前提

- サイズ $65（約¥10,000、資金ルール内）。
- プール手数料・価格影響は quote 内包。ガスは Paraswap `gasCostUSD`
  往復2tx分をそのまま控除（推計値であり実測ではない）。

## 実行

- `cargo run --release`（既定 1440回 × 180秒 = 72時間。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（イベント無しラウンドは heartbeat 1行、
  イベント有りは1イベント1行）
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `TRADE_USD` / `EVENT_WINDOW_SEC` /
  `MAX_ACTIVE_EVENTS` / `YIELDS_EVERY_ROUNDS` / `QUOTE_INTERVAL_MS` /
  `PERSIST_SEC` / `MIN_TVL_USD` / `MAX_TVL_USD` / `MIN_PREV_REWARD_PP` /
  `REWARD_END_PP` を環境変数で上書き可。テスト用に `YIELDS_URL` /
  `PARASWAP_BASE_URL` / `COINS_BASE_URL` で API base を差し替え可（既定は本番）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

（未開始。2026-12-20 実装、push 承認待ち。判定後にここへ数字と判定を書く）
