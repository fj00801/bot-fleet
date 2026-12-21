# 008 Perp vs 現物乖離（ベーシス）＋ Funding Rate 観測

idea-panel 判定（2026-12-16、新ネタA）で判定キュー枠2として実験化。
プレマーケット／新規上場銘柄は Perp に投機が偏り、現物との価格乖離（ベーシス）と
極端な Funding Rate が出る、という仮説を測る。型②派生。

## 何を測るか

- Hyperliquid 公開API（鍵なし）`POST https://api.hyperliquid.xyz/info`
  `{"type":"metaAndAssetCtxs"}` を定期取得（2026-12-16 curl 実測: HTTP 200、
  235銘柄、markPx / oraclePx / funding / dayNtlVlm / openInterest 取得可）
- 全銘柄について `basis_pct = (markPx / oraclePx - 1) * 100` を計算。
  oraclePx は現物指数価格で、現物側の基準として使う
- `net_est_pct = |basis_pct| + 方向に合った funding 8時間分 − 往復手数料前提`
  - 方向: basis>0 は Perpショート+現物ロング（funding>0 で受取）、
    basis<0 は Perpロング+現物ショート（funding<0 で受取）
  - 往復手数料前提（env で上書き可）: DEX Swap 0.30% + Perp Taker 0.045%×2
    + ガス 0.15%（$65想定）= 合計 0.54%。Perp Taker は基礎ティア想定で未確認
- 流動性フィルター: 24h出来高 $50,000 未満は除外（`MIN_VOL_USD`）
- 記録: 閾値（net_est +0.50%）超え全件＋毎ラウンド上位10件を CSV に。
  取得失敗は error 列に残す（空欄にしない）
- 持続追跡: 閾値超えが30分以上続いた銘柄を標準出力に表示

## 合格の形

- 往復 net（手数料後）**+0.50% 以上が30分以上持続**する状態が、
  **週に3銘柄以上**出現すること
- 正直な留保: net_est は「乖離が全て収束し funding を8時間分受け取る」楽観前提の
  上限値。実際の収束速度・現物側の執行価格（DEX 実価格・スリッページ）は未測。
  合格しても即実弾ではなく、現物側の実価格確認（第2段階）に進むだけ
- 現物ショートが必要な方向（basis<0）は、現物を借りられない個人には
  そのままでは取れない。方向別に数えること

## 観測期間・終了条件

- 観測7日（既定 2016回 × 300秒）
- **72時間監視して net +0.50% 超の30分持続ケースが0件なら終了**（Fail Fast）
- API のレート制限に当たったら間隔を広げて継続

## API 検証メモ（2026-12-16、VM から curl 実測）

| API | 結果 |
|---|---|
| Hyperliquid `metaAndAssetCtxs` | HTTP 200、235銘柄。funding は1時間ごと（例: PNUT −0.2375%/h、basis −2.606%） |
| Hyperliquid `spotMetaAndAssetCtxs` | HTTP 200。現物ペア価格も取得可（第2段階の候補） |
| Bybit linear tickers | HTTP 403（VM の地域ブロック）。PC では未確認 |
| DexScreener search / GeckoTerminal search | HTTP 200。ただしシンボル検索は同名便乗と区別できず、現物価格の自動照合には使わない（v1） |

## 結果

（未実施。2026-12-16 実装）

## panel 結論（2026-12-19 土曜バッチ）— funding 分離

- 経緯: 取れる方向（short_perp_long_spot）で XTEN が2銘柄目として出現し、
  「PURR 以外の2銘柄目がなければ即終了」（2026-12-18 panel）は回避。
  ただし XTEN の持続は 01:46–02:16 の30分ちょうど境界で、net_est は
  +0.53〜+1.84%（funding 込みの楽観上限）だった。
- 問題: 旧 `net_est_pct = |basis| + funding 8時間分 − 往復コスト前提` は
  funding で膨らむため、価格乖離自体が取れるのか判別できない。
- 修正（本変更）: 列を分離した。
  - `price_spread_net_pct` = |basis_pct| − 往復コスト前提（**funding 除外**）
  - `funding_est_pct` = 方向に合った funding 8時間分
    （既存 `funding_8h_pct` は生の funding×8 で符号そのまま。別物）
  - `net_est_pct` = 上記2列の和。比較用の楽観上限として残す
  - `above_threshold` は **price_spread_net_pct 基準**に切り替え。
    上位10件の記録順も price_spread_net_pct 順に変更
- 合格条件（厳格化）: **funding 除外 net ≥ +0.40%・30分持続・週2銘柄**、
  かつ **short_perp_long_spot 限定**（long_perp_short_spot は現物ショートが
  要るため above_threshold に数えない。記録自体は継続）。
  旧条件（net_est +0.50%・週3銘柄）は廃止。`THRESHOLD_PCT` の既定値も
  0.50 → 0.40 に変更し、意味は funding 除外 net への閾値になった。
- 終了条件: **72時間で再現がなければ終了**（funding 除外 net ≥ +0.40% の
  30分持続が72時間で0件なら Fail Fast）。旧「72時間 net +0.50% 超0件で終了」
  を上記基準に読み替える。
- 留保: XTEN の境界30分は旧基準（funding 込み）での観測であり、新基準で
  合格していたかは未確認。再測定で判定する。コスト前提 0.54% は従来どおり
  前提値で、現物側の実価格・スリッページは未測。

## 判定（2026-12-21 FJ最終判断）— 観測降格（判定キュー外・測定継続）

- ノヴァ見立て・むぎ意見とも「昇格審査に入れない」で一致。FJ判定: **観測降格。判定キューから外し、測定は継続する。**
- 根拠数値（2026-12-20夜〜21朝集計）: 取れる方向（short_perp_long_spot）funding除外net≥+0.40%はPURR 32行・RESOLV 7行。30分持続はPURR 2件（80分・30分）のみ、RESOLV最長20分で未達。合格銘柄はPURR 1つのみ（合格の形は週2銘柄）。
- exp-015 PURR（60分持続1件、market_ref）は同一乖離の補助観測として従属させ、独立成功に数えない。
- 運用反映: fleet.sh一覧に残して測定継続。summary.pyは観測再確認を2026-12-21起算14日後に置く。昇格審査への再入場は、2銘柄目の30分持続が出た場合のみ改めて判定する。
