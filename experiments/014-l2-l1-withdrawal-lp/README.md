# 014 L2→L1出金遅延中のLP乖離（型④）

Ethereum（ハブ）⇔成熟L2 3チェーン（Arbitrum / Optimism / Base）の
USDC $65 ブリッジ見積もり（Across / Relay、鍵なし）を両方向で記録し、
出金側（L2→L1）の LP プレミアム非対称と往復 net を測る dry-run モニター。
参照値として Paraswap の ETH 実行価格乖離（L2 vs L1）も併記する。

## 実行

```bash
# 動作確認（2ラウンド）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 20160回 × 60秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 12行、18列、`source_type` 列付き）
- 調整: `THRESHOLD_PCT`（既定0.50）/ `CANDIDATE_PCT`（既定0.25）/
  `ORIGIN_GAS_USD` / `L1_ORIGIN_GAS_USD` / `RELAY_INTERVAL_MS` 等を
  環境変数で上書き可
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

合格の形・終了条件・対象チェーンの選定根拠は [DESIGN.md](DESIGN.md)。
