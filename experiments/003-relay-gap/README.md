# 003 リレー乖離（SOL→USDC→USDT→SOL）

¥10,000 相当の SOL を出発点に3段リレー quote を連鎖させ、同じ回の直接往復（SOL→USDC→SOL）と比べる。
リレーが直接往復より安くなる場面（relay_advantage_pct > 0）があるかを測る。設計と合格の形は DESIGN.md。

- 実行: `cargo run`（ROUNDS / INTERVAL_SEC は環境変数で変更可。既定 60回 × 30秒）
- 記録: `data/run-<起動時刻>.csv`（実行ごとに別ファイル。Actions の競合回避）
- quote のみ・dry-run。鍵・ウォレット・発注コードなし
