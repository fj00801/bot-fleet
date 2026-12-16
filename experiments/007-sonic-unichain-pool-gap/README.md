# 007 Sonic / Unichain プール歪み（往復 net 測定）

weak-evm-scanner で候補が集中した Sonic / Unichain の6プールについて、
基準価格（DefiLlama coins）に対する歪みと、¥10,000（約$65）相当の
entry（対象プール）+ exit（基準市場想定）の手数料後往復 net を測る。
設計と合格の形は DESIGN.md。

- 合格の形: net +0.30% 以上かつ10秒持続が1日5回以上。観測7日、48時間で0回なら即終了
- 実行: `cargo run --release`（既定 1440回 × 60秒 ≒ 24時間。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象6行、取得失敗は error 列に残る）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。spot 価格は約定ではない
