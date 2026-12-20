# 011 LRT/LST DEX ディスカウント監視

weETH / ezETH / rsETH / wstETH（Ethereum / Arbitrum / Base、計11ペア）について、
$65 相当の WETH で Paraswap quote により買い、即座に逆 quote で売り戻す
出口込み net_discount と、DefiLlama 参照レート比の raw_spread を
300秒間隔で定期記録する。観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

状態: **測定中**（2026-12-19 開始）。初夜は qualified 0件・net 最大 −0.004%、
エラー率13.6%（全て Paraswap 429）のため、2026-12-20 に429対策を強化
（quote 間隔4000ms＋ペア別サーキットブレーカー＋429直後バックオフ15秒。
停止行は error 列に `skipped:` 明記で実エラーと別計数）。
2026-12-19 実測では平常時の往復 net は全ペア負（−0.03〜−1.39%）。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 対象11行）
- 合格の形: 出口込み net_discount +0.40% 以上・30分持続のエピソードが
  14日で2回以上（集計は行数でなくエピソード数）。7日時点で最大 net
  +0.20% 未満なら Fail Fast 候補
- 調整: `THRESHOLD_PCT` を環境変数で上書き可。429対策は
  `QUOTE_INTERVAL_MS` / `PARASWAP_429_TRIP` / `PARASWAP_COOLDOWN_ROUNDS` /
  `PARASWAP_429_BACKOFF_MS` で上書き可（既定は DESIGN.md 参照）
- 注意: 参照レートは DefiLlama 市場価格で償還レートではない。
  base-rseth はアドレス未確認のため対象外（DESIGN.md の留保参照）
