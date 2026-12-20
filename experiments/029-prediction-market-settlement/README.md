# 029 予測市場 決着収束モニター

Polymarket で決着間近（終了まで1〜48時間）かつ
outcomePrice 0.95 以上の市場を Gamma API で自動発見し、勝ち側トークンの
CLOB 最良 ask から期待値ベースの収束 net（覆り確率・手数料・ガス控除
前提後、$65）を300秒間隔で記録する dry-run モニター。設計は DESIGN.md。

## ⚠️ 日本制限注記

Polymarket は日本居住者への提供が制限されている可能性がある。
本実験は公開データの観測のみで、実弾の前提にしない。昇格判定では
規約・法務面の確認を必須条件とする。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 2016回 × 300秒 = 7日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 最大10行＋heartbeat、24列）
- 合格の形: 収束 net +0.25% 以上の qualified エピソードが7日で10件以上
- 終了条件: 72時間時点で候補（net +0.10% 以上）0件、または最大 net
  +0.10% 未満なら Fail Fast 候補
- `source_type=market_ref` のため合格しても仮昇格。実決着照合・
  手数料表裏取り・日本制限確認が要る
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `MIN_OUTCOME_PRICE` /
  `MIN_LIQUIDITY_USD` / `FEE_PCT` / `GAS_USD` / `RISK_HAIRCUT_PCT` /
  `MAX_TARGETS` を環境変数で上書き可
- 列: `raw_spread_pct`（コスト控除前）/ `ask_size_usd`（板の厚み）/
  `is_episode` / `error`・`warn`（対象0件は heartbeat 行、429 停止中は
  `skipped:` で分離）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
- 状態: 2026-12-20 実装。push 承認待ち
