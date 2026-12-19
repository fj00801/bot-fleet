# 013 Pendle PT/YT 満期ディスカウント監視

Pendle の PT（Ethereum / Arbitrum / Base、計9マーケット）について、
$65 USDC で convert API quote により買い、即座に逆 quote で売り戻す
出口込み net と、markets API 参照価格比の raw_spread を
300秒間隔で定期記録する。観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

状態: **実装済み・未開始**（2026-12-19 panel 進捗相談提案、push 承認待ち）。
2026-12-19 実測では平常時の往復 net は全対象負（ガス込み概算 −0.01〜−0.39%）。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 対象9行、32列）
- 合格の形: 出口込み net +0.45% 以上・30分持続のエピソードが
  14日で2回以上（集計は行数でなくエピソード数）。7日時点で最大 net
  +0.20% 未満なら Fail Fast 候補
- 調整: `THRESHOLD_PCT` を環境変数で上書き可
- 注意: source_type は aggregator_best（合格しても仮昇格・要再測）。
  pt_discount は満期までの利回りそのもので利益ではない（DESIGN.md の留保参照）
