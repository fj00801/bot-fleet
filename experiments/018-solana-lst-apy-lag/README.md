# 018 Solana LST/DeFi報酬APY急変後の価格追随遅れ監視

Solana LST 6銘柄（jitoSOL / mSOL / bSOL / INF / JupSOL / dSOL）について、
DefiLlama yields でステーキング APY の急変イベントを検出し、その窓の中で
venue 指定 Jupiter quote（直接プール、`source_type=pool_quote`）による
クロス venue 往復の出口込み net と venue 間 raw_spread を300秒間隔で
定期記録する。型②専用。観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

状態: **未開始**（2026-12-20 実装、push 承認待ち）。
2026-12-20 実測では平常時の出口込み net は全銘柄負（−0.016〜−0.160%、
ガス控除前）で、|apyPct1D| >= 0.10pp の急変イベントは6銘柄中2件
（jitoSOL +0.12pp / mSOL −0.124pp）だった。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 対象6行）
- 合格の形: APY急変イベント窓（|apyPct1D| >= 0.10pp または
  前回更新比 |Δ| >= 0.05pp、検出後6時間）の中で出口込み net
  +0.25% 以上のエピソードが14日で3件以上（集計は行数でなく
  エピソード数。同一銘柄の再発は1時間超の途切れで別件）。
  開始7日時点でエピソード0件なら終了
- 調整: `THRESHOLD_PCT` / `EVENT_APY_1D_PP` / `EVENT_DELTA_PP` /
  `EVENT_WINDOW_SEC` / `YIELDS_EVERY_ROUNDS` / `QUOTE_INTERVAL_MS` /
  `GAS_PCT` / `START_SOL_LAMPORTS` を環境変数で上書き可
  （既定は DESIGN.md 参照）
- 注意: yields 取得失敗・APY 陳腐化・net 欠測は error 列に `⚠️` で残る。
  venue 個別のルート無しは quote_errors 列に分けて記録する
