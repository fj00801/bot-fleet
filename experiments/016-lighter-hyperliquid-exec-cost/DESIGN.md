# 016 Lighter vs Hyperliquid 執行コスト差（Perp×Perp クロスベニュー）

panel 判定（2026-12-20）で実験化。合格の形は panel 指定「$65 往復net
+0.10〜0.20% 以上」。細部（持続条件・集計単位・コスト内訳）は panel 要約に
無いため本設計で明示して固定する。変更する場合は判定前に行い、事後に動かさない。

## 背景・仮説

- Lighter は taker 手数料 0 表示（下記 API 実測: 全246市場 `taker_fee: "0.0000"`）、
  Hyperliquid は taker 前提 0.045%。執行コスト差がある分、同一 Perp 銘柄の
  両会場価格差が「手数料・出口コスト控除後」でも残る局面があるのではないか。
- 取引の形（dry-run の想定）: 割安な会場で Perp ロング、割高な会場で Perp ショート
  （両レグ Perp なので現物ショート問題なし。exp-008/015 の取れない方向問題を回避）。
  乖離が 0 に収束したら両レグを閉じる。誰が損をするか: 薄い側の板に成行で入る側、
  または価格更新が遅い会場の LP。なぜ残るか: 資金の会場間移動（入出金）の摩擦、
  裁定資本が両会場に常駐していないこと。
- 教訓の反映: 合格の形は quote 差でなく手数料後往復 net（2026-12-16 判定）。
  mark 価格差は執行可能価格ではない（下記 PONS 実測）ため、判定は両レグ板 VWAP
  測定行（`source_type=exec_book`）のみ。`raw_spread_pct` は全行併記
  （2026-12-19 panel 改善）。

## 何を測るか

2段階測定（60秒間隔、既定 10080回 = 7日分）:

1. **スクリーニング**（毎ラウンド2コール、鍵なし）:
   Lighter `GET /api/v1/orderBookDetails`（全銘柄）×
   Hyperliquid `POST /info {"type":"metaAndAssetCtxs"}`。
   銘柄名の**完全一致**のみ突合（1000PEPE と kPEPE のような倍率違いは突合しない）。
   両会場とも 24h 出来高 $100k 以上（`MIN_VOL_USD`）の銘柄について
   `raw_spread_pct = |lt_mark / hl_mark − 1| × 100` を計算。
   raw 上位10件を `source_type=market_ref` 行で記録（分布比較用、判定には使わない）。
2. **板検証**（候補のみ）: raw ≥ 0.05%（`CANDIDATE_RAW_PCT`）の上位5銘柄
   （`BOOK_TOP_N`）について両会場の板を取得
   （Lighter `GET /api/v1/orderBookOrders?market_id=&limit=20` /
   HL `POST /info {"type":"l2Book","coin":...}`）し、
   **$65**（`NOTIONAL_USD`）の VWAP で執行可能価格を測る。`source_type=exec_book`。

| 列 | 定義 |
|---|---|
| `raw_spread_pct` | mark 価格差。コスト控除前（併記義務） |
| `lt_bid_vwap` ほか | $65 分を板で食ったときの VWAP（板不足なら行を error にし推計しない） |
| `exec_spread_pct` | 入口で両レグを板にぶつけた価格差（入口スリッページ込み）。方向は `direction` 列 |
| `exit_cost_est_pct` | 両会場の現在 VWAP スプレッド半分ずつの合計。出口で板を渡るコストの推計 |
| `fee_cost_pct` | 2×Lighter taker（**API 値**）+ 2×HL taker（前提 0.045% ⚠️） |
| `gas_pct` | 入出金・ガス償却前提 0.02% ⚠️（未実測、env 上書き可） |
| `roundtrip_net_pct` | exec_spread − exit_cost_est − fee_cost − gas。**判定値（往復net）** |
| `lighter_funding_rate` | Lighter funding 生値。周期未確認 ⚠️ のため net に含めず記録のみ |
| `hl_funding_pct_h` | HL funding（%/h）。記録のみ |
| `candidate` | exec_book 行で roundtrip_net ≥ +0.05% なら1 |
| `qualified` / `qualified_strong` | roundtrip_net ≥ +0.10% / ≥ +0.20% なら1 |
| `qualified_sustained_sec` / `is_episode` | qualified 連続秒数／10分持続を達成した行に1 |
| `source_type` | `exec_book`（判定行）/ `market_ref`（mark のみ、判定不可） |

- 未測定の列は空欄にする（0 と書かない＝ゼロ偽装禁止）。取得失敗は `error` 列に
  理由を残す。スクリーニング失敗ラウンドはエピソード追跡をリセットする。
- funding を net に含めない理由: 保有時間（収束までの時間）が不定で、
  Lighter funding の周期も未確認。両レグ funding 差は保有中の損益要因として
  記録から事後評価する。

## 合格の形（panel 指定＋本設計の固定）

- panel 指定: **$65 往復net +0.10〜0.20% 以上**。
- 本設計の固定: `qualified`（roundtrip_net ≥ **+0.10%**、exec_book 行のみ）が
  **10分以上持続**するエピソードが、**7日で3回以上・2銘柄以上**出現したら合格。
  エピソードは（銘柄, 方向）ごとに数え、行数は数えない。
  +0.20% 到達（`qualified_strong`）は別集計し、判定材料に併記する。
- 合格しても即実弾ではない。次段階は入出金経路・最小注文・証拠金・清算条件の
  確認と checklist v2。特に両会場に資金を置く資本効率（$65×2レグ＋証拠金余裕）は
  本実験では測っていない。

## 終了条件

- **7日観測でエピソード0件なら終了**（Fail Fast）。
- **72時間で qualified 行が0件**なら Fail Fast 候補として panel / FJ 判定に上げる
  （プログラムは自動で止めない。判定は人と panel）。
- API の 403/429 等で測定不能が続く場合は `error` 列のエラー率で判定材料にする
  （取得失敗を「候補なし」と誤読しない）。

## API 実測（2026-12-20 13:07 JST 前後、VM から curl）

| 対象 | 結果 |
|---|---|
| Lighter `GET /api/v1/orderBooks` | HTTP 200、246市場（perp active 216 / inactive 19 / spot 11）。**全市場 `taker_fee: "0.0000"`・`maker_fee: "0.0000"`**（`is_taker_fee_enabled: true`） |
| Lighter `GET /api/v1/orderBookDetails`（引数なし） | HTTP 200、256件。symbol / market_id / mark_price / index_price / daily_quote_token_volume / taker_fee 取得可 |
| Lighter `GET /api/v1/orderBookOrders?market_id=0&limit=5` | HTTP 200。個別注文列（price / remaining_base_amount）。ETH best bid 1546.17 / ask 1546.29 |
| Lighter `GET /api/v1/funding-rates` | HTTP 200、749件（lighter 216 / binance 198 / bybit 201 / hyperliquid 134）。⚠️ rate の周期（1h/8h）は未確認 |
| Hyperliquid `metaAndAssetCtxs` | HTTP 200、235銘柄（exp-008/015 実績どおり） |
| Hyperliquid `l2Book`（BTC） | HTTP 200。levels[0]=bids / levels[1]=asks、px/sz 文字列 |
| 共通銘柄（完全一致・両会場出来高 $100k 以上） | 49銘柄。うち raw_spread ≥ 0.10% が10銘柄、≥ 0.05% が21銘柄（スナップショット） |
| PONS（raw 0.207%）板検証 | LT bid/ask 0.15394/0.15408、HL 0.15389/0.15404。$65 VWAP 入口エッジは両方向マイナス（−0.123% / −0.065%）。**mark 差は取れない**ことの実例 |
| BTC / ETH 板検証 | 入口エッジ −0.003〜−0.039%（ETH の逆方向のみ +0.024%）。メジャーは手数料前にほぼゼロ |

- 「普通の日」の基準: メジャーの執行エッジは数 bp 以内。mark 差が大きいのは
  中小型銘柄だが、板では消えている例（PONS）がある。本実験の判定が
  exec_book 行のみなのはこのため。

## 正直な留保

- ⚠️ **Lighter taker 0% は API 表示値**。実際のアカウント種別（プレミアム等）・
  将来の手数料有効化・最小注文（min_quote_amount $10 表示）での約定可否は未確認。
  コードは API の `taker_fee` を毎ラウンド読むので、0 でなくなれば net に反映される。
- ⚠️ **HL taker 0.045% は基礎ティア前提で未確認**（exp-008/015 と同値）。
  実際のティア・maker 化可否で net は変わる。
- ⚠️ **gas 前提 0.02% は未実測**。入出金を何往復で償却するかで大きく変わる。
  $65 では固定費の誤差が相対的に大きい。感度は `GAS_PCT` を変えた再集計で見る。
- `roundtrip_net_pct` は「乖離が 0 に収束し、出口スプレッドが現在と同じ」前提の推計。
  収束しない・逆行する・出口時に板が薄い場合は実現しない。10分持続は入口の
  安定性条件であって、収束の保証ではない。
- 両会場の取得時刻は数百 ms〜数秒ずれる。急変時は見かけの乖離が出る
  （持続条件と板検証で緩和するが、完全には除けない）。
- funding 差（保有中コスト/収益）、証拠金・清算、入出金停止・会場リスクは未測。
  歪みが大きい銘柄は上場廃止・流動性枯渇を織り込んでいる場合があるため、
  合格候補が出たらまず銘柄の素性と出口を確認すること。
- レート制限は未確認 ⚠️。毎ラウンド最大でスクリーニング2＋funding1＋板10コール。
  429 が出たら `INTERVAL_SEC` を広げるか `BOOK_TOP_N` を下げる。
- ⚠️ Lighter の証明書チェーンは reqwest の webpki roots で検証できず
  `UnknownIssuer` になる（2026-12-20 実測。curl のシステム CA では検証 OK）。
  本実験だけ Cargo.toml を `rustls-tls-native-roots`（OS の証明書ストア）にしている。
  PC（Windows/macOS/Linux）でも OS ストアで検証される想定だが、PC 実機では未確認。

## 結果

（未実施。2026-12-20 実装、push 承認待ち）
