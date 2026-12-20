# 025 新規DEX/Vault初週のガス・手数料補助切れ乖離モニター（型①②）

age≤7日（初週）の DEX/Vault プールを GeckoTerminal 無料APIで自動発見し
（base/arbitrum/solana/unichain）、同一ペアの深い参照プールへの出口込み
往復 net（手数料・価格影響・補助なしガス控除後、$65）を300秒間隔で記録する
dry-run モニター。補助の有無は直接取れないため、pool age のフェーズ区分と
DefiLlama listedAt≤7日プロトコル照合を代理指標として併記する。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 864回 × 300秒 = 72時間。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 対象プール最大10行＋取得失敗行、45列）
- 合格の形: 出口込み往復 net +0.45% 以上の qualified エピソードが
  24時間区切りで各区間2件以上（72時間で計6件以上）。行数は数えない
- 終了条件: 48時間時点で候補（net +0.10% 以上）0件、または最大 net が
  +0.10% 未満なら Fail Fast 終了。72時間で合格の形に届かなければ原則終了
- 調整: `NETWORKS` / `MAX_TARGETS`（既定10）/ `CALL_INTERVAL_MS`（1500）/
  `GAS_USD_2TX` / `WATCH_DEX_IDS`（新規 venue として明示）/
  `SUBSIDY_DEX_ID`＋`SUBSIDY_END_TS`（補助終了時刻が判明した venue の窓記録）を
  環境変数で上書き可。閾値・フィルター変更は判定を無効にする
- 列: `raw_spread_pct`（コスト控除前、net = raw − cost）/ `subsidy_phase`
  （d0_1/d1_3/d3_7）/ `venue_match`（不明は空欄で0と区別）/ `fee_known`
  （0=前提手数料）/ `sanity_ok`（raw 10%超は合格にしない）/
  `source_type`（全行 `pool_quote`）/ `error`・`warn`（取得失敗・出口なしを明記）
- 注意: 補助の実在は未確認のまま測る（代理指標のみ）。合格しても補助裏取り・
  実行 quote 再測・素性確認（honeypot 等）なしに昇格しない（DESIGN.md 留保）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
- 状態: 2026-12-20 実装。push 承認待ち
