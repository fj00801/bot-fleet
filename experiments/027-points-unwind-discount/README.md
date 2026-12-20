# 027 ポイント巻き戻し割引モニター（型②）

ポイント系 LRT（weETH/ezETH/rsETH）の対ETH相対急落（−3pp以下）を
巻き戻しイベントとみなし、検出後6時間の窓内だけ、Paraswap 買い quote の
正常化想定 net（ガス・保有コスト前提控除後、$65）を合格対象として
300秒間隔で記録する dry-run モニター。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ。イベント検出には12時間以上の履歴が要る）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 7行、27列）
- 合格の形: 窓内 net +0.30% 以上に達したイベントが14日で3件以上
- 終了条件: 7日時点でイベント0件なら終了寄り。窓内最大 net +0.10% 未満が
  2イベント続けば「取れない乖離」として終了寄り
- `source_type=market_ref` のため合格しても仮昇格。ポイント終了等の
  公式発表の裏取りが必須（価格急落は代理指標）
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `EVENT_DROP_PP` /
  `EVENT_WINDOW_SEC` / `HOLD_COST_PCT` / `QUOTE_INTERVAL_MS`（既定4000、
  exp-011 の429教訓）を環境変数で上書き可
- 列: `rel_return_pp` / `event_active` / `raw_spread_pct` /
  `exit_sellback_net_pct`（床）/ `is_episode`（1イベント1件）/
  `error`・`warn`（429 停止中は `skipped:` で分離）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
- 状態: 2026-12-20 実装。push 承認待ち
