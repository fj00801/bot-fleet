# 021 ポイント/報酬終了直後の LP 離脱ラグ観測

DefiLlama yields で報酬プール（主に Base aero-slipstream）を15分ごとに
動的スキャンし、報酬終了・報酬カット+TVL急落・TVL急落（LP離脱）・
プール消失を検出した直後6時間窓だけ、対象 venue 限定 quote で買い
（両方向）、アグリゲーター最良 quote で売り戻す出口込み往復 net と
raw_spread（ガス前 gross）を180秒間隔で記録する。型②専用。
観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

状態: **未開始**（2026-12-20 実装、push 承認待ち）。
2026-12-20 実測では平常時の往復 net は Base WETH-VVV で約-0.99%
（合格ライン +0.40% には約1.39pp の乖離拡大が必要）だった。

## 実行（PC）

```bash
# テスト（2回だけ。初回は基準スナップショットのみで heartbeat 行）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 1440回 × 180秒 = 72時間。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（イベント無しは heartbeat 1行、
  イベント有りは1イベント1行、42列）
- 合格の形: 窓内・出口込み往復 net +0.40% 以上で persist 60秒後も
  +0.40% 以上かつ同値でないエピソードが3件/日（72時間で9件以上）、
  かつ persist 同値率 < 15%。集計は行数でなくエピソード数
  （同一ペアの再発は1時間超の途切れで別件）
- 終了条件: 24時間時点で候補（窓内 net +0.10% 以上）0件、または
  最大 net +0.10% 未満なら Fail Fast 終了
- `source_type=aggregator_best`（出口がアグリゲーター最良）のため、
  合格しても仮昇格。venue 固定の再測が要る
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `TRADE_USD` /
  `EVENT_WINDOW_SEC` / `MAX_ACTIVE_EVENTS` / `YIELDS_EVERY_ROUNDS` /
  `QUOTE_INTERVAL_MS` / `PERSIST_SEC` / `MIN_TVL_USD` / `MAX_TVL_USD` /
  `MIN_PREV_REWARD_PP` / `REWARD_END_PP` を環境変数で上書き可
  （既定は DESIGN.md 参照）
- 注意: yields 取得失敗・価格欠落・net 欠測は error 列に `⚠️` で残る。
  venue 多段経路・no_route 等の個別失敗は quote_errors 列に分けて記録する。
  イベント上限（同時6件）超過はログに ⚠️ 件数で残る
