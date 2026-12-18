# 010 ブリッジ遅延・リレイヤー在庫偏りモニター

Across / Relay の見積もりAPI（鍵なし）をポーリングし、Base / Arbitrum /
Optimism / Unichain 間 USDC $65 の着金額を全方向で記録する。往路×復路の
手数料後往復 net で、リレイヤー在庫偏りによる「取れる乖離」があるかを測る。
観測のみ・dry-run・秘密鍵なし。設計は DESIGN.md。

状態: **実装済み・測定開始待ち**（2026-12-18 panel 新ネタA、型④）。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 20160回 × 60秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 24行）
- 合格の形: 往復 net +0.30% 以上・3分持続のエピソードが週3回以上。
  14日で候補（+0.20% 以上）0件、または 403/429 で測定不能なら終了
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `ORIGIN_GAS_USD` を環境変数で上書き可
- 注意: Stargate は VM から 403 のため v1 対象外（DESIGN.md の留保参照）
