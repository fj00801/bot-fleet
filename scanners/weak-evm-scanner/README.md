# weak-evm-scanner（弱小EVMチェーンのネタ供給源）

idea-panel 提案 #4（2026-12-15、FJ 承認）の実装。
DefiLlama で TVL $1M〜$50M の弱小EVMチェーンを絞り、GeckoTerminal で各チェーンの
プールを取得して、回転率（出来高/流動性）と価格変動の大きい候補を
`digests/YYYY-MM-DD.md` に表で出す。DefiLlama 監視（チェーンTVL急変 / APY異常 /
DEX出来高比）も同じダイジェストにセクション分けして統合（2026-12-15）。
土曜バッチ／panel で候補を選ぶ材料にする。PC 起動中だけ回す前提で常駐不要。

- 合格の形：4週間で「パネルに諮る価値のある候補」が週1件以上出ること（初期値）
- 注意：ダイジェストは「見る価値」までで、素性チェックなしに実験化しない
- 実行：`cargo run`（DIGEST_DATE=YYYY-MM-DD で日付指定可、MAX_CHAINS で巡回チェーン数変更可）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし
- 設計の詳細は DESIGN.md
