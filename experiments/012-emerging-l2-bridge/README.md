# 012 新興L2ブリッジ初期・出金遅延プレミアム（型④）

Base（ハブ）⇔新興5チェーン（Ink / Monad / Plasma / Soneium / Katana）の
USDC $65 ブリッジ見積もり（Across / Relay、鍵なし）を両方向で記録し、
出金側プレミアムと往復 net を測る dry-run モニター。

## 実行

```bash
# 動作確認（2ラウンド）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 20160回 × 60秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 14行）
- 調整: `THRESHOLD_PCT`（既定0.50）/ `CANDIDATE_PCT`（既定0.25）/
  `ORIGIN_GAS_USD` / `RELAY_INTERVAL_MS` 等を環境変数で上書き可
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

合格の形・終了条件・対象チェーンの選定根拠は [DESIGN.md](DESIGN.md)。
