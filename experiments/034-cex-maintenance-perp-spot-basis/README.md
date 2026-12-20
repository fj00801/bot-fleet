# 034 CEXメンテ告知前後の先物-現物ベーシス乖離モニター（型外）

Bitget / Gate / KuCoin × 12銘柄（BTC/ETH/SOL/XRP/DOGE/ADA/LINK/AVAX/
NEAR/SUI/TRX/APT）の入出金ステータスを60秒間隔で監視し、停止検出〜
復旧+60分のイベント窓内だけ、同一取引所の現物板 vs Perp板（最良気配、
`market_ref`）の出口込み往復 net 乖離を判定する dry-run モニター。
平常行も全て記録し「普通の日」の分布と比較できる。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 43200回 × 60秒 = 30日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 36行、30列）
- 合格の形: イベント窓内で往復 net +0.30% 以上が異なるイベントで
  5件以上／30日（同一イベント内の複数行・複数銘柄は1件。
  現物ショート必須方向は数えない）。`market_ref` のため合格しても
  仮昇格・要再測
- 終了条件: 30日で停止イベント0件、または全イベント窓内 net 最大値
  +0.10% 未満なら終了。qualified 5件未満なら30日で判定し原則終了
- 調整: `THRESHOLD_PCT`（既定0.30）/ `CANDIDATE_PCT`（0.10）/
  `POST_RECOVERY_MIN`（60）/ `SPOT_TAKER_PCT` / `PERP_TAKER_PCT` /
  `TRADE_USD` / `CALL_INTERVAL_MS` を環境変数で上書き可
- 列: `raw_spread_pct`（コスト控除前、net = raw − cost）/
  `in_event_window`・`event_id`（窓フラグ）/ `direction_feasible`
  （0=現物ショート必須で合格に数えない）/ `source_type`
  （全行 `market_ref`）/ `error`（取得失敗は空欄にせず明記、
  不明ステータスは空欄で0と区別）
- 注意: 日本居住者制限・KYC・現物借入可否・清算条件が実弾
  ボトルネック（DESIGN.md に明記）。本実験は公開API観測のみ
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
- 状態: 2026-12-20 実装。push 承認待ち
