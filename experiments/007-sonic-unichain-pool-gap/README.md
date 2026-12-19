# 007 Unichain プール歪み 精査フェーズ（往復 net 測定）

weak-evm-scanner で候補が集中した Unichain の3プールについて、
基準価格（DefiLlama coins）に対する歪みと、¥10,000（約$65）相当の
entry（対象プール）+ exit（基準市場想定）の手数料後往復 net を測る。
設計と合格の形は DESIGN.md。

- 最終精査（2026-12-19 panel）: Unichain のみ。候補検知時に入口＋出口の両レグ
  Paraswap（network 130）quote で `roundtrip_exec_net_pct`（両レグ実測）を記録し、
  持続確認は30秒・60秒の2段階。従来 `exec_net_pct` は比較用
- 合格の形: `roundtrip_exec_net_pct` +0.30% 以上 かつ `persist_60s_net_pct` +0.30% 以上
  （初回 net と完全一致しない）が1日3回以上（CSV の `qualified=1`）。
  修正後48時間で合格0回なら Fail Fast
- 実行: `cargo run --release`（既定 1440回 × 60秒 ≒ 24時間。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象3行、取得失敗は error 列に残る）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。spot 価格は約定ではない
