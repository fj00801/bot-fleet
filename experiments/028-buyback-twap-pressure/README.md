# 028 バイバック TWAP 圧力モニター（第5型）

Hyperliquid Perp の mark/oracle premium 持続（+0.05%以上・10分）を
買い圧力シグナルとし、60分後の forward net（手数料・滑り前提控除後）と
方向一致を確定記録する dry-run モニター。対象は `BUYBACK_SYMBOLS`
（既定 HYPE）。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 10080回 × 60秒 = 7日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 対象銘柄数行、22列）
- 合格の形: 7日で確定エピソード10件以上、方向一致率70%以上、かつ
  qualified（forward net +0.20% 以上）エピソード10件以上
- 終了条件: 72時間時点で確定3件未満、または方向一致率50%未満
  （確定5件以上）なら Fail Fast 候補
- `source_type=market_ref`（mark は執行可能価格ではない）ため合格しても
  仮昇格。板 VWAP 再測とバイバック公式発表の裏取りが要る
- 調整: `BUYBACK_SYMBOLS`（カンマ区切り）/ `PREMIUM_PCT` / `SUSTAIN_SEC` /
  `HORIZON_SEC` / `THRESHOLD_PCT` / `FEE_PCT` / `SLIP_PCT` を環境変数で
  上書き可（銘柄追加は公式発表確認後だけ）
- 列: `premium_pct` = `raw_spread_pct`（併記義務）/ `direction_match` /
  `roundtrip_net_pct`（確定行のみ）/ `is_episode` / `error`
  （429 停止中は `skipped:` で分離）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
- 状態: 2026-12-20 実装。push 承認待ち
