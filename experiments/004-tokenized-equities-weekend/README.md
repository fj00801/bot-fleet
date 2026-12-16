# 004 トークン化株式の週末乖離観測

NVDAx（xStocks）と Backpack NVDA の Jupiter quote 実効価格（1株分、売り/買い両方向）と、
金曜終値からの乖離を定期記録する。観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 週末本観測（金曜終値を渡す。既定 48回 × 1時間 = 2日分）
FRIDAY_CLOSE_USD=<金曜のNVDA終値> cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（Ctrl+C で止めても残る）
- 合格の形: 終値乖離 0.5% 超が3回以上、かつ30分以上持続する回があれば有望（DESIGN.md）
- 注意: Backpack 版は日本居住者購入不可。観測のみで実弾の道はない
