# 023 新規トークン卒業直後の AMM / CLMM 初期レンジ乖離モニター（型①）

卒業直後（Pump.fun→PumpSwap 等）の AMM プールを GeckoTerminal で発見し、
GoPlus 素性フィルター（honeypot 相当・譲渡不可・transfer hook/fee・
mint+freeze 両権限・なりすまし・⚠️不明3件以上を除外）を通したうえで、
CLMM 系プール（Raydium CLMM / Orca / Meteora DLMM）との間で
1 SOL / $65 の出口込み連鎖往復 quote（Jupiter、venue 群指定・direct のみ・
pool_quote 必須）を測る dry-run モニター。設計は DESIGN.md。
観測のみ・秘密鍵なし。

## 実行（PC、ターミナル名は exp-023）

```bash
cd experiments/023-new-token-graduation-amm-clmm

# 動作確認（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 2880回 × 60秒 = 48時間。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（発見・除外・測定を1行ずつ、55列。
  CLMM ルート無しは `status=no_clmm_route` で error と区別）
- 合格の形: 出口込み往復net（`roundtrip_net_pct`、ガス前提0.10%控除後）
  ≥ +0.60% が2エピソード/日（48時間で異なるトークン4件以上）、
  error率（NO_ROUTES除く quote 失敗/試行）< 5%、pool_quote 必須
  （AMM レグが卒業プール一致の行のみ qualified）
- 終了条件（Fail Fast）: 24時間時点で CLMM ルート成立トークン0件、
  または best net < +0.15% なら自動で打ち切って終了
- 前提の調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `GAS_PCT` /
  `START_SOL` / `START_USDC` / `MIN_RESERVE_USD` / `MAX_RESERVE_USD` /
  `MAX_AGE_MIN` / `MIN_TXNS_H1` / `GT_PAGES` /
  `MAX_TARGETS_PER_ROUND` / `MAX_NEW_PER_ROUND` / `PERSIST_DELAY_SEC` /
  `FAILFAST_HOURS` を環境変数で上書き可。観測開始前に固定し、
  判定後に動かさない
- 列: `raw_spread_pct`（mid乖離の絶対値、片方向のみの行は空欄＋warn）/
  `roundtrip_net_pct`（判定値）/ `amm_match_graduation` /
  `clmm_route_found` / `persist_30s_net_pct` / `source_type`
  （全行 `pool_quote`）/ `error`・`warn`（⚠️可視化）
- 注意: 再起動すると watchlist・集計がリセットされる。卒業直後は
  CLMM プールが無いことが普通で、対象0の Fail Fast 終了もありうる。
  quote は約定ではない
- 状態: 2026-12-20 実装。push 承認待ち
