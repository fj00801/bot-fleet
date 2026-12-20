# 031 ブリッジ資産ずれ拡張（型④）

同一チェーン内の native / bridged 資産（Arbitrum・Optimism・Polygon の
USDC vs USDC.e、Base の USDC vs USDbC、対照として Unichain USDT0 vs
bridged USDT）のペッグずれを、入口 quote だけでなく出口込み
（同チェーンで戻す Paraswap quote と、Relay でハブチェーンの native へ
出す quote の良い方）で測る dry-run モニター。exp-009 の
「入口は割安でも出口込みで消える」教訓を定義に焼き込んだ拡張。

## 実行

```bash
# 動作確認（2ラウンド）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 10080回 × 60秒 = 7日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 10行、21列）
- 合格の形: 出口込み往復 net ≥ +0.20% のエピソードが7日で5件以上
- Fail Fast: 7日で5件未満なら終了。72時間で候補0件かつ最大 net < 0%
  なら早期終了寄り
- 調整: `THRESHOLD_PCT`（既定0.20）/ `CANDIDATE_PCT`（既定0.10）/
  `RELAY_INTERVAL_MS` 等を環境変数で上書き可
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

合格の形・終了条件・実測根拠・留保は [DESIGN.md](DESIGN.md)。
