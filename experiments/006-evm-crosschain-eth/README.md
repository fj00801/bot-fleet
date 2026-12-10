# 006 EVMクロスチェーン ETH 実効価格（Base × Arbitrum）

同じ量の ETH（0.044 ETH ≒ ¥10,000）を両チェーンで USDC に売る quote を KyberSwap API で取り、
チェーン間の実効価格差 gap_pct と各チェーンの往復ロスを測る。設計と合格の形は DESIGN.md。

- 実行: `cargo run`（ROUNDS / INTERVAL_SEC は環境変数で変更可。既定 60回 × 30秒）
- 記録: `data/run-<起動時刻>.csv`（実行ごとに別ファイル。Actions の競合回避）
- quote のみ・dry-run。鍵・ウォレット・発注コードなし
