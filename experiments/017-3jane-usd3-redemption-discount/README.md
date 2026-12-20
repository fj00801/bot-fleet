# 017 3Jane USD3 償還割引モニター

3Jane USD3（Ethereum、シニア ERC-4626）について、オンチェーン NAV
（`convertToAssets`）と Paraswap 買い quote の割安度（raw_spread）、
即時売り戻し・NAV 直接償還・SEAL 割引約定の各出口込み net を
$65・300秒間隔で定期記録する。観測のみ・dry-run・秘密鍵なし。
設計と素性確認の詳細は DESIGN.md。

状態: **⚠️ 測定開始不可（ゲート未通過）**（2026-12-20 時点）。
SEAL 公式条項・最低額・二次購入分の適格性・直接償還の現況・出口ガスが
未確認のため、panel 条件「未確認のまま測定開始不可」により開始しない。
コードも `EXP017_GATE_PASSED=1` なしではチェックリストを表示して終了する。
2026-12-20 実測: NAV 1.197337 USDC、買い実効 1.174638（raw +1.896%）、
即時売り戻し net −0.265%（ガス込み）。割引は償還/SEAL 出口が取れる
場合にのみ利益になる。

## 実行（PC、ゲート通過後のみ）

```bash
# ゲート未通過時はこれがチェックリストを表示して終了する（正常動作）
cargo run --release

# テスト（ゲート通過後、2回だけ）
EXP017_GATE_PASSED=1 ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（出口確定後。既定 4032回 × 300秒 = 14日分）
EXP017_GATE_PASSED=1 EXIT_MODE=seal SEAL_DISCOUNT_PCT=<確認値> SEAL_GAS_USD=<確認値> cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 1行）
- 合格の形: 出口込み net_exit +0.50% 以上・30分持続のエピソードが
  14日で2回以上（集計は行数でなくエピソード数）。
  source_type=aggregator_best のため合格しても仮昇格（要再測）
- 調整: `EXIT_MODE`（immediate / redeem_nav / seal）、`REDEEM_GAS_USD` /
  `SEAL_DISCOUNT_PCT` / `SEAL_GAS_USD`（確認値の明示入力のみ。
  未入力のシナリオ列は空欄）、`THRESHOLD_PCT`、`ETH_RPC_URL`、
  429対策は `QUOTE_INTERVAL_MS` / `PARASWAP_429_TRIP` /
  `PARASWAP_COOLDOWN_ROUNDS` / `PARASWAP_429_BACKOFF_MS` で上書き可
- 注意: DefiLlama 価格は NAV 近似で市場価格ではない（判定に使わない）。
  未確認項目が解消しないまま14日経過したら実験を取り下げる（DESIGN.md）
