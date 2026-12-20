# 022 非対称L2（Soneium/Abstract系）Canon/サードパーティ見積もり乖離（型④）

公式出金が遅い非対称L2（Soneium 約7日 / Abstract 最大約24時間）の
公式 par（1:1）参照値と、サードパーティ即時見積もり
（Relay 本線、LI.FI はレート制限のため6時間に1回のプローブ、
いずれも鍵なし）の乖離 `canon_gap_pct` と、出口込み往復 net を
測る dry-run モニター。Abstract は両社未対応のため60ラウンドに
1回の Relay プローブのみ（未対応は `skipped:` に分離記録）。

## 実行

```bash
# 動作確認（2ラウンド）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 10080回 × 60秒 = 7日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 記録: `data/run-<起動時刻>.csv`（通常4行/ラウンド、23列、
  `source_type=market_ref`）
- 合格の形: 出口込み往復 net ≥ +0.35% のエピソード2回/日以上、
  かつ skipped < 20%。market_ref のため合格しても仮昇格
- Fail Fast: 72時間で欠測（error+skipped）> 40%、または
  往復 net 最大値 < 0% なら終了
- 調整: `THRESHOLD_PCT`（既定0.35）/ `CANDIDATE_PCT`（既定0.20）/
  `CANON_CLAIM_GAS_USD` / `RELAY_INTERVAL_MS` 等を環境変数で上書き可
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

合格の形・終了条件・実測根拠・留保は [DESIGN.md](DESIGN.md)。
