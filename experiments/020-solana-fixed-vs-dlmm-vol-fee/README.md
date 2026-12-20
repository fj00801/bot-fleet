# 020 Solana 固定手数料 vs Meteora DLMM 変動手数料のボラ時差モニター

SOL 急変時に、固定手数料（Raydium CLMM）と変動手数料（Meteora DLMM）の
手数料の上がり方・減衰の時差で venue 間 quote が歪み、$65 の連鎖往復
（安い venue で買って高い venue で売る）が手数料後プラスになる窓が出るかを
測る dry-run モニター。平常時は exp-001/005 で往復マイナス確定済みのため、
合格は急変窓の中だけ数える。設計は DESIGN.md。観測のみ・秘密鍵なし。

## 実行（PC、ターミナル名は exp-020）

```bash
cd experiments/020-solana-fixed-vs-dlmm-vol-fee

# 動作確認（2回だけ）
ROUNDS=2 INTERVAL_SEC=2 cargo run --release

# 本観測（既定 80640回 × 15秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド1行、41列。取得失敗行も
  `error` 列付きで残る）
- 合格の形: 急変窓内（60秒で±0.25% or 300秒で±0.40% のトリガーから
  600秒以内）かつ往復net（`roundtrip_net_pct`、ガス前提0.02%控除後）
  ≥ +0.15% が、異なる急変エピソードで5件以上（14日）
- 終了条件: 14日で急変エピソード10回未満なら判定不能として終了。
  急変10回以上で合格5件未満なら不合格
- 前提の調整: `START_USDC` / `GAS_PCT` / `THRESHOLD_PCT` /
  `CANDIDATE_PCT` / `SUDDEN_60S_PCT` / `SUDDEN_300S_PCT` /
  `SUDDEN_WINDOW_SEC` / `FIXED_DEX`（既定 `Raydium CLMM`）を
  環境変数で上書き可。観測開始前に固定し、判定後に動かさない
- 列: `raw_spread_pct`（mid乖離の絶対値）/ `roundtrip_net_pct`（判定値）/
  `dlmm_dynamic_fee_pct`（Meteora datapi の変動手数料、補助）/
  `persist_5s_net_pct`（候補の5秒後再測）/ `source_type`（全行
  `pool_quote`）/ `error`・`warn`（⚠️可視化）
- 注意: 再起動すると急変履歴がリセットされ、直後約5分は急変判定不能
  （`ret_*` 空欄）。quote は約定ではない
- 状態: 2026-12-20 実装。push 承認待ち
