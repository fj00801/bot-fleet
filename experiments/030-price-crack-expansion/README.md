# 030 価格の割れ拡張（型④）

weak-evm / lead-scanner が拾う薄いプールの価格の割れを、既存実験の
外側の7チェーン（Optimism / Polygon / Ink / Soneium / Katana / Linea /
Mantle）で出口込み net として測る dry-run モニター。対象プールは
GeckoTerminal top pools から毎ラウンド自動発見し、DefiLlama coins
参照価格との割れ `raw_spread_pct`、model net、出口実測 net
（Relay 同チェーン swap quote）、5分中央値を記録する。

## 実行

```bash
# 動作確認（2ラウンド）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 10080回 × 60秒 = 7日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象プール行、39列）
- 合格の形: 7日で net 中央値 ≥ +0.25% の5分持続エピソード1件以上、
  または net ≥ +0.25% のエピソード10件以上。raw > 5% は出口確認
  （exit quote 2回とも合格水準以上）必須で、未確認は合格に数えない
- Fail Fast: 7日でどちらにも届かなければ終了。72時間で候補0件または
  最大 net < +0.10% なら早期終了寄り
- 調整: `THRESHOLD_PCT`（既定0.25）/ `CANDIDATE_PCT`（既定0.10）/
  `NETWORKS` / `MAX_TARGETS` 等を環境変数で上書き可
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

合格の形・終了条件・実測根拠・留保は [DESIGN.md](DESIGN.md)。
