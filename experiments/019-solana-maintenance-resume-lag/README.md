# 019 Solana系メンテ・出金停止解除直後ラグモニター（型④）

Bitget / Gate / KuCoin / Coinbase の Solana系銘柄（SOL/JUP/BONK/WIF/RAY/
PYTH/JTO＋USDCステータス専用）の入出金ステータスを60秒間隔で監視し、
停止→再開の遷移直後60分窓だけ、CEX 板価格（market_ref）と Solana DEX の
Jupiter quote（pool_quote）の手数料後 net 乖離を判定する dry-run モニター。
平常行も全て記録し「普通の日」の分布と比較できる。設計は DESIGN.md。

## 実行（PC）

```bash
# テスト（2回だけ）
ROUNDS=2 INTERVAL_SEC=5 cargo run --release

# 本観測（既定 20160回 × 60秒 = 14日分。Ctrl+C で止めても CSV は残る）
cargo run --release
```

- 出力: `data/run-<起動時刻>.csv`（1ラウンド = 27行、31列）
- 合格の形: 再開直後60分窓で net +0.40% 以上が異なる再開イベントで3件以上
  （同一イベント内の複数行・複数銘柄は1件）
- 終了条件: 14日で再開イベント0件なら終了。イベントがあっても
  qualified 3件未満なら14日で判定し原則終了
- 調整: `THRESHOLD_PCT`（既定0.40）/ `CANDIDATE_PCT`（0.20）/
  `EVENT_WINDOW_MIN`（60）/ `CEX_TAKER_PCT` / `GAS_USD` /
  `ASSUMED_WITHDRAW_FEE_USD` / `TRADE_USD` / `CALL_INTERVAL_MS` を
  環境変数で上書き可
- 列: `raw_spread_pct`（コスト控除前、net = raw − cost）/
  `withdraw_fee_known`（0=前提値、再集計用）/ `source_type`
  （全行 `pool_quote+market_ref`）/ `error`（取得失敗は空欄にせず明記、
  不明ステータスは空欄で0と区別）
- 注意: Binance（451）/ Bybit（403）/ OKX（ステータス要キー）は対象外。
  出金手数料が $65 に対して重い銘柄（JUP/BONK 等）は buy_cex 方向が
  手数料で消えやすい（DESIGN.md の実測表）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
- 状態: 2026-12-20 実装。push 承認待ち
