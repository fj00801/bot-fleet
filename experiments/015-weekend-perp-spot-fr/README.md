# 015 週末 Perp vs 現物 FR 乖離モニター

Hyperliquid 全 Perp 銘柄（24h出来高 $500k 以上）の markPx / oraclePx（現物指数）/
funding を600秒間隔で取得し、週末（JST 土00:00〜月00:00）に往復net
（`roundtrip_net_pct`、funding 8時間分込み・コスト前提控除後）が +0.40% 以上で
60分持続するエピソードを探す。平日行も記録し週末/平日の分布比較材料にする。
観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 2016回 × 600秒 = 14日分で2週末を含む。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（候補 raw_spread ≥ 0.25% 全件＋毎ラウンド上位10件、25列）
- 合格の形: 週末・取れる方向（short_perp_long_spot）・raw_spread ≥ 0.25%・
  往復net ≥ +0.40% が60分持続するエピソードが2週末で2回以上
- 終了条件: 乖離（raw_spread）≥ +0.25% が2週末で0回（解釈の留保は DESIGN.md）
- 前提の調整: `THRESHOLD_PCT` / `CANDIDATE_RAW_PCT` / `MIN_VOL_USD` /
  `DEX_SWAP_PCT` / `PERP_TAKER_PCT` / `GAS_PCT` を環境変数で上書き可
- 列: `raw_spread_pct`（乖離そのもの）/ `price_spread_net_pct`（funding除外）/
  `funding_est_pct` / `roundtrip_net_pct`（判定値）/ `fr_excess_8h_pct`（基準FR超過分）/
  `source_type`（全行 market_ref＝仮昇格・要再測）
- 注意: oraclePx は現物指数で執行価格ではない。合格しても現物側の実価格確認が先
- 状態: 2026-12-19 panel 新ネタとして実装。push 承認待ち
