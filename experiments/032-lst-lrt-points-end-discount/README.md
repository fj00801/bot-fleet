# 032 LST/LRT ポイント付与終了直前ディスカウント収束モニター（型②）

ポイント系 LRT（weETH/ezETH/rsETH、既定7ペア）について、公式告知で
事前宣言したポイント付与終了イベントの**告知〜スナップショット直前**の
窓内だけ、Paraswap 買い quote の出口込み往復 net（収束出口評価 − ガス
2tx − 償還/スワップ手数料前提 − 保有コスト前提、$65）を合格対象として
300秒間隔で記録する dry-run モニター。窓外（告知前・スナップショット後・
未宣言）も比較用に全行記録する。exp-027（急落検出後の事後リバーサル）
とは窓の定義で分離。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ。イベント未宣言なら全行 window_phase=no_event）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（イベントを公式告知から事前宣言して開始する）
POINTS_END_EVENTS="label:weETH:<announce_unix>:<snapshot_unix>" cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 7行、29列）
- 合格の形: 窓内 net +0.35% 以上に達したイベントが3件以上
  （1イベント1件、`is_episode` 合計）。観測はイベント前後14日
- 終了条件: 有効イベント0件、または全イベント窓内 net < 0 で終了
- `source_type=aggregator_best`（Paraswap quote）のため合格しても仮昇格。
  `pool_quote` での再測と償還レート・出口の裏取りが要る
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `EXIT_FEE_PCT` /
  `HOLD_COST_PCT` / `QUOTE_INTERVAL_MS`（既定4000、exp-011 の429教訓）/
  `TARGET_IDS` / `CUSTOM_TARGETS` を環境変数で上書き可
- 列: `window_phase` / `raw_spread_pct`（コスト控除前）/
  `exit_sellback_net_pct`（出口の床）/ `is_episode`（イベント数）/
  `error`・`warn`（⚠️ 可視化、429 停止中は `skipped:` で分離）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
- 状態: 2026-12-20 実装。push 承認待ち。既定の宣言済みイベントは無し
  （開始前に公式告知から宣言すること）
