# 005 venue ペア往復

設計は DESIGN.md。USDC→SOL→USDC の往復を4通り（A方向／B方向／同 venue ベンチマーク×2）quote で測る dry-run モニター。

## 実行

```
cargo run                       # 60回 × 30秒
ROUNDS=1 INTERVAL_SEC=0 cargo run   # 1回だけ（Actions 用）
```

結果は `data/roundtrip.csv` に追記される。
