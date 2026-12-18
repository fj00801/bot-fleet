# 009 同チェーン内ラップド資産ペッグ乖離モニター

Arbitrum / Base / Sonic / Unichain のペッグ資産ペア（USDC vs USDC.e、
USDbC vs USDC 等）について、プール価格比の乖離（シグナル）と
Paraswap 実行 quote 両方向の手数料後 net（判定用）を $65 相当で定期記録する。
観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

状態: **終了（2026-12-18判定）**。Unichain USDC/USDT が net_exec +0.65%前後を
77ラウンド持続したが、出口検証で出口込み net 最大 −0.064%（割安は非正規
bridged USDT、出口割引が入口の得を全て食う）。panel条件該当で「取れない乖離」
として終了。他7ペアは net_exec 最大 +0.12% で閾値未達。詳細は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 2016回 × 300秒 = 7日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 対象8行）
- 合格の形: net_exec +0.30% 以上・10分持続のエピソードが14日で3回以上。
  7日時点で net_exec 最大 < +0.10% かつ signal 最大 < 0.30% なら終了
- 調整: `THRESHOLD_PCT` を環境変数で上書き可
- 注意: Sonic 2ペアは実行 quote が取れず signal のみ（DESIGN.md の留保参照）
