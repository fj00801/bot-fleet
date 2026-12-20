# 024 祝日/メンテ前後の LST ペッグ乖離監視

wstETH / weETH（Ethereum / Arbitrum / Base、計6ペア）について、$65 相当の
WETH で Paraswap quote により買い、出口込み往復 net（pool_quote 出口と
償還見積出口の大きい方）を300秒間隔で定期記録する。合格判定は祝日・
メンテナンス窓の前（pre）・最中（during）・後（post）の行だけに限定し、
窓外・週末は比較用の基準分布として記録する。観測のみ・dry-run・秘密鍵なし。
設計と窓の定義は DESIGN.md。

状態: **未開始**（2026-12-20 実装）。年末年始（12/25 US クリスマス〜
1/3 JP 銀行休業）の窓を跨ぐ開始が本命。メンテ窓は公式告知から
`MAINTENANCE_WINDOWS` で事前宣言しないと不活性。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release

# メンテ窓を宣言して開始する例（label:start_unix:end_unix を ; 区切り）
MAINTENANCE_WINDOWS="coinbase_eth_20261227:1766836800:1766844000" cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 対象6行）
- 合格の形: 窓内で出口込み net +0.35% 以上のエピソードが週2回以上
  （集計は行数でなくエピソード数、`episode_first` 列）。開始7日時点で
  窓内最大 net +0.15% 未満なら Fail Fast（窓を跨いでいない場合は保留）
- 調整: `THRESHOLD_PCT` / `PRE_HOURS` / `POST_HOURS` /
  `REDEMPTION_FEE_PCT` / `LOCK_DAYS` / `OPPORTUNITY_APY_PCT` と
  429対策（`QUOTE_INTERVAL_MS` 等、exp-011 と同形式）を環境変数で上書き可
- 注意: 参照レートは DefiLlama 市場価格で償還レートではない。
  償還見積出口で成立した合格は出口検証まで昇格させない（DESIGN.md の留保参照）。
  内蔵祝日カレンダーは 2027-02-23 まで（以降は `calendar_stale=1`）
