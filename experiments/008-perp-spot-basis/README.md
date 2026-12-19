# 008 Perp vs 現物乖離（ベーシス）＋ Funding Rate モニター

Hyperliquid 全 Perp 銘柄の markPx / oraclePx（現物指数）/ funding を定期取得し、
funding を除外した価格乖離 net（price_spread_net_pct）が +0.40% を超えて
30分持続する銘柄を探す（2026-12-19 panel で funding 分離・厳格化）。
観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（3回だけ）
ROUNDS=3 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 2016回 × 300秒 = 7日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（閾値超え全件＋毎ラウンド上位10件）
- 合格の形: funding 除外 net +0.40% 以上・30分持続が週2銘柄以上
  （short_perp_long_spot 限定）。72時間で再現なければ終了
- 前提の調整: `THRESHOLD_PCT` / `MIN_VOL_USD` / `DEX_SWAP_PCT` /
  `PERP_TAKER_PCT` / `GAS_PCT` を環境変数で上書き可
- 列: `price_spread_net_pct`（funding 除外、判定基準）/ `funding_est_pct`
  （方向に合った funding 8時間分）/ `net_est_pct`（和、比較用の楽観上限）
- 注意: net_est は楽観前提の上限値。現物側の実価格は未測（DESIGN.md の留保参照）
- 状態: 2026-12-19 panel 結論を受け funding 分離を実装。XTEN が2銘柄目で
  即終了回避（01:46–02:16、30分ちょうど境界、旧 net_est +0.53〜+1.84%）
