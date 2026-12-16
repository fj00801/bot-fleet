# 008 Perp vs 現物乖離（ベーシス）＋ Funding Rate モニター

Hyperliquid 全 Perp 銘柄の markPx / oraclePx（現物指数）/ funding を定期取得し、
手数料前提を引いた往復 net 推定が +0.50% を超えて30分持続する銘柄を探す。
観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（3回だけ）
ROUNDS=3 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 2016回 × 300秒 = 7日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（閾値超え全件＋毎ラウンド上位10件）
- 合格の形: net +0.50% 以上・30分持続が週3銘柄以上。72時間0件で終了
- 前提の調整: `THRESHOLD_PCT` / `MIN_VOL_USD` / `DEX_SWAP_PCT` /
  `PERP_TAKER_PCT` / `GAS_PCT` を環境変数で上書き可
- 注意: net_est は楽観前提の上限値。現物側の実価格は未測（DESIGN.md の留保参照）
