# 034 CEX上場のメンテ告知前後の先物-現物ベーシス乖離（型外）

## 背景・仮説

- CEX が入出金停止／メンテを告知すると、裁定参加者は「現物を運ぶ」脚
  （入金して売る／出金して他所で売る）が使えなくなるため、片側ヘッジを
  外す・新規のベーシス裁定を止める、といった動きが出うる。その結果、
  同一取引所内の Perp-現物ベーシス（価格差）が平常時より一時的に
  広がる、という仮説を測る。型①〜④のどれにも当てはまらない型外。
- exp-019（Solana系メンテ解除直後ラグ）との違い: あちらは CEX vs DEX の
  乖離を「再開直後60分」だけ数える。本実験は同一 CEX 内の Perp vs 現物
  ベーシスを「停止検出〜復旧+60分」の窓全体で数える。exp-008/015
  （Perp vs 現物ベーシス）との違い: 対象が Hyperliquid の mark/oracle
  ではなく CEX の現物板 vs Perp板の最良気配で、合格判定は入出金停止
  イベント窓内に限定する（平常時のベーシスは合格に数えない）。
- 教訓の反映: 合格の形は quote 差でなく手数料後・出口込み往復 net で
  書く（2026-12-16 判定、exp-009）。funding で膨らんだ候補を合格に
  しない（exp-008 funding 分離）。行数でなくイベント数で数える。
  推計を含むため `raw_spread_pct` を全行併記し、`source_type` 列を持つ。

## 何を測るか

60秒間隔で、Bitget / Gate / KuCoin × 12銘柄の入出金ステータス・現物板・
Perp板（いずれも公開API・鍵なし）を取得し、停止イベント窓内の
ベーシス往復 net を測る。既定 43200回 × 60秒 = 30日分。$65 想定
（`TRADE_USD`、板の厚みは未測のため想定金額は判定式に入らない）。

### 対象リスト（2026-12-20 VM から curl/python 実測で鍵なし取得可を確認）

銘柄（3取引所とも現物+Perp の USDT ペア存在を確認。チェーン固有の
入出金メンテが起きうるネイティブ系中心）:
BTC / ETH / SOL / XRP / DOGE / ADA / LINK / AVAX / NEAR / SUI / TRX / APT
（TON は3取引所とも USDT ペアが無く対象外。KuCoin Perp の BTC は
XBTUSDTM）。

| 取引所 | 入出金ステータスAPI（実測200） | 現物板（実測200） | Perp板（実測200） |
|---|---|---|---|
| Bitget | `spot/public/coins?coin=X` の chains[] 全チェーン: rechargeable/withdrawable | `spot/market/tickers` bidPr/askPr | `mix/market/tickers?productType=USDT-FUTURES` bidPr/askPr/fundingRate |
| Gate | `spot/currencies/X` の chains[] 全チェーン: deposit_disabled/withdraw_disabled | `spot/tickers` highest_bid/lowest_ask | `futures/usdt/tickers` highest_bid/lowest_ask/funding_rate |
| KuCoin | `currencies/X`: isDepositEnabled/isWithdrawEnabled（通貨単位、チェーン分割なし） | `market/allTickers` buy/sell | `api-futures…/allTickers` bestBidPrice/bestAskPrice、funding は `funding-rate/{symbol}/current` の value |

1ラウンド = 36行（3取引所 × 12銘柄）。ティッカーは一括取得
（合計約3.5MB/ラウンド）で、銘柄別に叩くよりレート制限に優しい。
ステータスは銘柄別（36回）＋ KuCoin funding（12回）。

### 対象外にしたもの（理由を残す）

| 候補 | 理由 |
|---|---|
| Binance / Bybit | exp-019 実測で VM から 451/403（地域制限）。日本居住者向け提供外でもある |
| OKX | 入出金ステータスが要APIキー（exp-019 実測 401） |
| TON | 3取引所とも現物/Perp の USDT ペア無し（2026-12-20 実測） |
| 板の厚み（bid/ask サイズ） | Gate 現物ティッカーにサイズが無く、KuCoin Perp は契約数単位で銘柄別乗数が要るため v1 では記録しない。$65 が最良気配で約定するかは未測（`market_ref` の留保） |

### イベントと窓の定義（判定前に固定）

- **ステータス集約**: チェーン単位で取れる取引所は全チェーンを数える
  （`deposit_chains_enabled` / `withdraw_chains_enabled` / `chains_total`。
  `deposit_enabled_any` は1チェーンでも可なら1）。KuCoin は通貨単位で
  chains_total=1。実測例: Bitget BTC は LIGHTNING が常時不可で 2/3 が
  平常、Gate SUI は 2026-12-20 時点で SUI チェーン停止・SUINEW 可の 1/2。
- **停止イベント**: 入金可または出金可チェーン数が直前の既知状態より
  減少したラウンド（全面停止・部分停止の両方）。初回観測は基準であり
  イベントにしない（停止中なら `baseline_suspended` と記録するだけ）。
  取得失敗（unknown）は遷移として扱わず、直前の既知状態と比較する。
- **復旧**: 可チェーン数が増加したラウンド（減少が同時なら
  `mixed_change` として窓を維持し復旧扱いにしない）。
- **窓**: 停止検出から復旧検出+60分（`POST_RECOVERY_MIN`）まで。
  `in_event_window=1` の行だけ合格判定の対象。平常行も全て記録し、
  「普通の日」のベーシス分布と比較できる。告知時刻そのものは公開APIに
  無いため、窓の起点は「ステータス表示の停止検出」で近似する
  （告知〜表示反映のずれは留保。告知直前の行は timestamp と
  `suspend_start` 行から遡って分析できる）。
- **stale 扱い**: 直前の既知状態から10分超空いて遷移を観測した場合、
  遷移時刻が特定できないため `event_stale` として記録し窓は開かない。
  窓内での stale 復旧は検出時点で窓を閉じる（保守側）。
- **クラスタ**: 同一取引所で10分以内に始まった複数銘柄の停止は同一
  `event_id` に束ねる（1回のメンテで複数銘柄が止まっても「1件」）。
  窓内での追加停止は同一イベントを延長する（`suspend_extend` /
  復旧後の再停止は `suspend_again`）。
- **方向と実行可能性**: `short_perp_long_spot`（Perp売り+現物買い。
  現物借入不要）は取れる方向として数える。`long_perp_short_spot`
  （Perp買い+現物売り）は現物ショート／借入が必須のため
  `direction_feasible=0` で分離し、candidate/qualified に数えない
  （記録は継続し方向別に集計できる）。

### 指標（全行記録）

| 列 | 定義 |
|---|---|
| `deposit_enabled_any` / `withdraw_enabled_any` | 1チェーンでも可なら1。取得失敗は空欄（0で偽装しない） |
| `deposit_chains_enabled` / `withdraw_chains_enabled` / `chains_total` | 可チェーン数と総数 |
| `status_event` | `suspend_start` / `suspend_extend` / `suspend_again` / `recover` / `recover_stale` / `mixed_change` / `baseline_suspended` / `event_stale` / 空 |
| `event_id` / `event_phase` / `in_event_window` / `minutes_since_event_start` | 窓の識別・局面（suspended/post_recovery）・経過分 |
| `spot_bid` / `spot_ask` / `perp_bid` / `perp_ask` | 同一取引所の最良気配（USDT建て） |
| `funding_rate_pct` | funding 率×100。net には入れない分離記録。取得失敗は空欄 |
| `raw_short_perp_pct` | (perp_bid / spot_ask − 1)×100。コスト控除前 |
| `raw_long_perp_pct` | (spot_bid / perp_ask − 1)×100。コスト控除前 |
| `direction` / `direction_feasible` | 採用方向（raw 最大）と実行可能性 |
| `raw_spread_pct` | 採用方向の raw。`roundtrip_net = raw − cost` が成り立つ形で併記 |
| `cost_pct` | 往復コスト前提の合計% |
| `roundtrip_net_pct` | **判定値**。raw_spread − cost（出口込み・funding除外） |
| `candidate` | 窓内・取れる方向・異常値でなく net ≥ +0.10% |
| `qualified` | 窓内・取れる方向・異常値でなく net ≥ +0.30% |
| `is_qualified_event_first` | その event_id で初めて qualified になった行（件数の数え方） |
| `source_type` | 全行 `market_ref`（最良気配の参照価格。仮昇格・要再測） |
| `error` | 取得失敗の内容。空欄＝正常。失敗を「乖離なし」と誤読しない |

### コスト前提（env で上書き可、実測でないものは明記）

- 現物 taker: 0.10%（`SPOT_TAKER_PCT`、前提値。取引所・ティアで異なる）
- Perp taker: 0.06%（`PERP_TAKER_PCT`、前提値。同上）
- 往復コスト: 入口・出口とも現物+Perp を taker で約定する前提で
  2 × (0.10 + 0.06) = **0.32%**。出口はベーシスが0へ収束した時点の
  反対売買を想定する（収束しないまま閉じる場合の損益は未測）。
- funding: 保有期間が不定のため net に含めず分離記録のみ
  （exp-008 の教訓。funding 受取で合格にしない）。
- スリッページ・板の厚み・最小注文数量・証拠金コストは含めない
  （`market_ref` のため合格しても仮昇格・要再測）。

## 合格の形

- **イベント窓内で、出口込み往復 net +0.30% 以上（`market_ref`）が
  異なるイベントで5件以上／30日**（同一 event_id 内の複数行・複数銘柄は
  1件。行数は数えない。現物ショート必須方向は数えない）。
- 観測期間: 30日間（既定 43200回 × 60秒）。
- 合格しても `source_type=market_ref` のため、最良気配の参照価格であり
  約定保証ではない。**仮昇格・要再測**: 昇格前に板の厚み（$65 の
  約定可能性）・実手数料・checklist v2 の確認が要る。

## 終了条件（Fail Fast）

- **30日で入出金停止イベントが0件なら終了**（測る局面自体が来なかった。
  「乖離が無かった」ではなく「イベントが無かった」と記録する）。
- イベントはあったが**全イベントで窓内 net 最大値が +0.10% 未満**
  （candidate 0件）なら終了（仮説の乖離はコスト未満だったと記録）。
- qualified イベントが5件未満なら30日で判定し原則終了
  （イベント数・窓内 net 最大値・candidate 件数を数字で残す）。
- エラー率が20%超（error 列のある行 / 全行）で測定不能なら終了寄りの
  判定材料にする。403/429 は再試行せず error 列に即記録する。

## 実弾ボトルネック（合格しても即実弾にならない理由）

- **日本居住者制限・KYC**: Bitget / Gate / KuCoin はいずれも日本居住者
  向けに正式提供されていない（未確認事項として明記。実弾前に各社の
  利用規約・居住地制限・KYC 要否を公式確認すること）。本実験は公開
  オーダーブック観測のみで、口座・鍵・発注は一切使わない。
- **現物ショート／借入可否**: `long_perp_short_spot` 方向は現物借入が
  前提で、個人・日本居住者には実質取れない想定のため合格に数えない。
  借入可否・借入コストは未確認。
- **清算条件**: Perp ショートは証拠金維持率を割ると清算される。
  $65 想定でも、ベーシスが収束せず拡大した場合の含み損・追加証拠金・
  清算価格は本実験では測っていない。レバレッジ・証拠金モード
  （分離/クロス）の条件は取引所ごとに未確認。
- 入出金停止中は原資の移動自体ができないため、両側（現物・Perp証拠金）
  に事前に原資を置く必要がある。原資拘束コストは含めていない。

## 2026-12-20 実測スナップショット（設計の根拠、「普通の日」）

| 項目 | 実測 |
|---|---|
| API到達性 | 3取引所ともステータス・現物一括ティッカー・Perp一括ティッカーが HTTP 200（鍵なし） |
| SOL Perp板 | Bitget bid/ask 59.47/59.471（funding 0.01%）、Gate 59.46/59.47（funding 0.01%）、KuCoin 59.488/59.489（funding value 0.0001） |
| ステータス例 | Bitget BTC: BTC/BEP20 可・LIGHTNING 不可（2/3が平常）。Gate SUI: SUI チェーン停止・SUINEW 可（1/2、部分停止の実例）。KuCoin は通貨単位のみ |
| 銘柄カバレッジ | 候補20銘柄中 TON のみ3取引所とも USDT ペア無し。採用12銘柄は全て現物+Perp あり |

## 正直な留保

- 告知時刻は公開APIに無く、窓の起点はステータス表示の停止検出で近似
  する。告知〜表示反映の間に乖離が開いて閉じた場合、本実験は捉え
  損ねる（平常行の遡り分析で部分的に確認できる）。
- ステータスAPIの表示が実際の入出金可否・メンテ実施と一致する保証は
  ない。部分停止（1チェーンのみ）は他チェーン経由の裁定が残るため
  乖離が開きにくい可能性があり、全面停止と分けて集計すべき
  （chains 列で再集計可能）。
- 最良気配は $65 の成行約定を保証しない（`market_ref`）。板の厚み・
  スリッページは未測で、合格は仮昇格・要再測。
- 出口はベーシス0収束を前提とする。収束しない・拡大する局面の損益と
  清算リスクは測っていない。funding の受払いも net に含めていない。
- funding の周期（8時間等）は銘柄・取引所で異なりうるため、
  `funding_rate_pct` は生の率の記録であり時間換算していない。
- KuCoin はチェーン分割がなく、特定チェーンだけの停止を検出できない
  可能性がある。
- 30日で停止イベントが5件来る保証はない。来なければ終了条件どおり
  終わり、それ自体が「この型は頻度が足りない」という判定材料になる。
- 一括ティッカーは合計約3.5MB/ラウンド。1ラウンド所要は VM 実測で
  約34秒（54コール×200ms間隔＋取得時間）で、間隔60秒はラウンド終了後
  に数えるため実効周期は約94秒だった。PC 直結では短くなる見込みだが
  未確認。回線負荷と API レート制限は実測で要確認（エラーは error 列に
  可視化される）。

## 実行

- `cargo run --release`（既定 43200回 × 60秒 = 30日分。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 36行、30列）
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `POST_RECOVERY_MIN` /
  `SPOT_TAKER_PCT` / `PERP_TAKER_PCT` / `TRADE_USD` /
  `CALL_INTERVAL_MS` を環境変数で上書き可
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

（未実施。2026-12-20 実装、push 承認待ち）
