# 026 Solana LST 償還キュー割引モニター（型④）

Solana LST 6種（jitoSOL/mSOL/bSOL/INF/JupSOL/dSOL）を Jupiter quote で
買い、償還キュー（unstake epoch 待ち）想定の net（unstake手数料・
キュー拘束・ガス前提控除後、$65）を300秒間隔で記録する dry-run
モニター。即時売り戻し net は出口の床として併記。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 2880回 × 300秒 = 10日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 6行、22列）
- 合格の形: 償還想定 net +0.20% 以上の qualified エピソードが10日で5件以上
- 終了条件: 5日時点で候補（net +0.10% 以上）0件、または最大 net +0.10%
  未満なら Fail Fast 候補。10日で5エピソード未達なら原則終了
- `source_type=aggregator_best`（参照は市場価格）ため合格しても仮昇格。
  unstake レート・手数料・待ち日数の裏取り再測が要る
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `QUEUE_DAYS` /
  `QUEUE_APR_PCT` / `UNSTAKE_FEE_PCT` / `GAS_PCT` / `QUOTE_INTERVAL_MS`
  を環境変数で上書き可（既定は DESIGN.md。閾値変更は判定を無効にする）
- 列: `raw_spread_pct`（コスト控除前）/ `exit_sellback_net_pct`（床）/
  `is_episode`（行数でなくエピソード数）/ `error`・`warn`
  （取得失敗は error、429 停止中は `skipped:` で分離）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
- 状態: 2026-12-20 実装。push 承認待ち
