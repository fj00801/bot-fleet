# 016 Lighter vs Hyperliquid 執行コスト差モニター

同一 Perp 銘柄の Lighter / Hyperliquid 価格差を、mark 差（スクリーニング）と
両レグ板 VWAP（$65、候補のみ）の2段階で測り、手数料・出口コスト控除後の
往復net（`roundtrip_net_pct`）が +0.10% 以上で10分持続するエピソードを探す。
観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 10080回 × 60秒 = 7日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（板検証行＋raw 上位10件の market_ref 行、29列）
- 合格の形: 往復net ≥ +0.10%（`qualified`）が10分持続するエピソードが
  7日で3回以上・2銘柄以上。+0.20%（`qualified_strong`）は別集計
- 終了条件: 7日でエピソード0件なら終了。72時間で qualified 行0件なら
  Fail Fast 候補として判定に上げる
- 前提の調整: `NOTIONAL_USD` / `THRESHOLD_PCT` / `STRONG_PCT` /
  `CANDIDATE_PCT` / `CANDIDATE_RAW_PCT` / `MIN_VOL_USD` / `BOOK_TOP_N` /
  `HL_TAKER_PCT` / `GAS_PCT` を環境変数で上書き可
- 列: `raw_spread_pct`（mark 差、併記）/ `exec_spread_pct`（板入口エッジ）/
  `exit_cost_est_pct` / `fee_cost_pct`（Lighter は API 値、HL は前提）/
  `roundtrip_net_pct`（判定値）/ `source_type`（exec_book＝判定行、
  market_ref＝mark のみで判定不可）
- 注意: mark 差が大きくても板では取れない例あり（DESIGN.md の PONS 実測）。
  未測定列は空欄、取得失敗は error 列（ゼロ偽装しない）
- 状態: 2026-12-20 panel 判定を受け実装。push 承認待ち
