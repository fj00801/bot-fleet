# 001 全レジ比べ

設計は DESIGN.md。venue 別（Orca V2 / Raydium / Meteora DLMM）に Jupiter quote を取り、実効価格差を記録する dry-run モニター。

## 実行

```
cargo run          # 約30分（30秒おき × 60ラウンド）
```

結果は `data/quotes.csv`（venue ごとの quote）と `data/summary.csv`（ラウンドごとの best/worst/spread）に追記される。
