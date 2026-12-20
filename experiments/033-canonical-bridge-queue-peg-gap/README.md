# 033 Canonicalブリッジ出金キュー混雑時のラップド資産ペグ乖離（型④）

公式ブリッジ出金キューの混雑局面に限定して、bridged 資産
（Arbitrum・Optimism の USDC.e、Base の USDbC）の native 比ペグ乖離を
出口込み往復 net で測る dry-run モニター。公式キュー長は無料 API で
直接取れる経路が未確認のため、Relay / Across の L2→L1 quote 割引率と
fill 時間見込みを代理指標として事前固定し、混雑トリガー
（`queue_congested=1`）が立った行だけを合格集計に入れる。
通常時の乖離は記録するが数えない（exp-026 / exp-031 との差別化）。

## 実行

```bash
# 動作確認（2ラウンド）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 6行、26列）
- 合格の形: 混雑時・buy_bridged で出口込み往復 net ≥ +0.25% の
  エピソードが14日で5件以上
- Fail Fast: `window_coverage < 50%`、または混雑行の往復 net
  日次中央値 ≤ 0（混雑行ゼロの日を含む）が7日継続で終了判定
- 調整: `THRESHOLD_PCT`（既定0.25）/ `CANDIDATE_PCT`（既定0.10）/
  `QUEUE_RELAY_DISCOUNT_PCT` 等を環境変数で上書き可
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

合格の形・終了条件・代理指標の定義・留保は [DESIGN.md](DESIGN.md)。
