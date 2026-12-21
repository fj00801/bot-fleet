# 007 Unichain プール歪み 最終精査（両レグ実測 往復 net）

## 背景（2026-12-16 panel 判定、判定キュー枠1）

- weak-evm-scanner（2026-12-15）で Sonic / Unichain にプール歪み候補が集中した。
  Sonic USDC.e/WETH 0.05%（Oku Trade）は流動性約 $7k に対し回転率 18.0 と異常値で、
  AMM 間のルーティング不全や手数料設定ミスによる「純粋なプール歪み」の可能性がある（panel）。
- Unichain は TVL $16.5M・出来高/TVL 比 0.81 と健全なフローがあり、ガス代負けしない歪みを狙える。
- Elysium（出来高/TVL 比 3.55、価格変動 ±26〜44%）は歪みではなく流動性枯渇/崩壊挙動として対象外。
- 教訓（2026-12-16 判定）: 合格の形は quote 差ではなく手数料後往復 net で書く。

## 精査フェーズ移行（2026-12-18 panel 判定）

夜間集計（12-17〜12-18）で persist 込み合格13回（12-17: 5回、12-18: 8回。
Unichain 9回 / Sonic 4回）となり、panel は「条件付き昇格（精査フェーズ移行）、
Unichain のみ」と判定した。留保: persist 値が初回 net と完全一致したのが
13回中11回（stale quote / 過疎プールの疑い）、GeckoTerminal 429 エラー約10%、
Sonic は実行 quote 不可で出口が想定値。Sonic 3プールは切り離す。

精査フェーズの変更点:

- 対象を Unichain 3プールのみに絞る
- 候補（net +0.30% 以上）検知時に、入口レグの実行 quote（Paraswap Unichain
  network 130、$65 相当）を取得し、実際に受け取れる数量を基準価格で評価した
  `exec_net_pct`（exit 想定手数料・gas 2tx 控除後）を記録する
- 持続確認を10秒1回から30秒・60秒の2段階（`persist_30s_net_pct` /
  `persist_60s_net_pct`）に変更
- 合格判定を CSV の `qualified` 列に記録する（下記「合格の形」）

## 何を測るか

対象3プール（2026-12-15 ダイジェスト＋2026-12-16 GeckoTerminal 実測で選定し、
2026-12-18 panel で Unichain のみに絞った）:

| 対象 | プール | 流動性（12-16実測） |
|---|---|---:|
| unichain-hype-usdc-v4 | HYPE / USDC 0.05% `0xc4f39378…a53279c` | 約 $307k |
| unichain-usdc-weth-v3 | USDC / WETH 0.3% `0x89270589…e49` | 約 $734.8k |
| unichain-wbtc-eth-v4 | WBTC / ETH 0.05% `0x51f9d63d…771` | 約 $129.3k |

- プール価格: GeckoTerminal 無料API（鍵なし）`/networks/unichain/pools/{address}`。
  価格比・`pool_fee_percentage`・`reserve_in_usd`・24h出来高が取れる（2026-12-16 curl 実測）。
- 基準価格: DefiLlama coins（鍵なし）で ETH / HYPE / BTC / USDC を1回で取得し、
  asset/建値 の基準比を作る（2026-12-16 curl 実測、confidence 0.999）。
- 往復 net（¥10,000 ≒ $65 相当、2方向計算して良い方）:
  entry = 対象プール spot ±（プール手数料 + impact 近似）、
  exit = 基準価格 ∓ exit 想定手数料（Unichain 0.05%）、gas 2 tx 分を控除。
- 候補（net +0.30% 以上）は検知時に Paraswap 実行 quote で `exec_net_pct` を取り、
  30秒後・60秒後に再測して `persist_30s_net_pct` / `persist_60s_net_pct` に
  記録する（持続確認）。取得失敗は error 列にラベル付きで残す。

### 正直な留保（net は実行可能 quote ではない）

- Paraswap quote は Unichain (130) で使える（2026-12-18 curl 実測: HYPE/USDC・
  WBTC/ETH とも対象プール経由のルートと `destAmount` / `gasCostUSD` が返る）。
  Sonic (146) は対応リストに載っているのに `Invalid network` で弾かれる
  （2026-12-16 実測）ため、精査フェーズで Sonic は切り離した。
  実行 quote は入口レグのみで、exit は想定手数料で計算する。net の内訳
  （gross / fee / impact / exit / gas）は全て CSV に残して再計算可能。
- WBTC / ETH プールの建値は native ETH だが、実行 quote は WETH で代用する。
  トークンアドレス・桁数: HYPE `0x15d0e0c5…f68d`（18桁、GT 実測）、
  USDC `0x078d782b…ad6`（6桁）、WETH `0x4200…0006`（18桁）、
  WBTC `0x0555e30d…b9c`（8桁、Paraswap 受取額と整合）。
- impact 近似 `trade / reserve` は集中流動性プールでは過大評価になりうる
  （流動性 $6.9k のプールでは 0.94% と大きく出る）。感度を見るため
  `net_no_impact_pct`（impact なし版）も併記する。判定は両方を見て行う。
- spot 価格は約定ではない。合格しても即実弾ではなく、次の検証
  （実行可能 quote での再測、atomic 実行可否）に進むだけ。

## 合格の形

- 初期フェーズ（〜2026-12-18）: 往復 net +0.30% 以上かつ10秒持続が1日5回以上。
  夜間集計で13回（両日とも5回以上）を満たし、精査フェーズへ移行した。
- **精査フェーズ（2026-12-18 panel）: 実行 quote net（`exec_net_pct`）+0.30% 以上
  かつ `persist_60s_net_pct` +0.30% 以上（初回 net と完全一致しないもの）が
  1日3回以上**観測されること。CSV の `qualified=1` がその回数。

## 終了条件（Fail Fast）

- 精査フェーズ修正後48時間で合格（`qualified=1`）が **0回** なら即終了。
- API レート制限に当たったら間隔を広げて継続。取得失敗は error 列に残し、
  「0件」と「取得失敗」を区別する（weak-evm-scanner の教訓）。

## 実行

- `cargo run --release`（既定 1440回 × 60秒 ≒ 24時間。Ctrl+C で止めても CSV は残る。
  7日観測は日ごとに起動し直す想定）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象3行。列は精査フェーズで
  `persist_10s_net_pct` を `persist_30s/60s`・`exec_net_pct`・`exec_gas_usd`・
  `qualified` に置き換えた）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

- 初期フェーズ夜間集計（2026-12-17 18:59 〜 12-18 07:56、2,509行）:
  persist 込み合格13回（12-17: 5回、12-18: 8回）。対象別候補は
  unichain-hype-usdc-v4 6回（最大 +0.440%）、unichain-wbtc-eth-v4 5回
  （最大 +0.590%）、sonic-usdce-ws-shadow 5回（最大 +0.467%）、
  unichain-usdc-weth-v3 2回（最大 +0.801%）。persist 同値11/13、429 約10%。
- 2026-12-18 panel: 条件付き昇格（精査フェーズ、Unichain のみ）。本ファイルの
  精査フェーズ仕様で再測定する。

## 最終精査（2026-12-19 panel 判定）

精査版初夜（12-18 22:16〜12-19 09:22）で qualified 6回（合格ライン1日3回を
初夜クリア、候補24回、persist同値2/24、エラー率0.1%）。ただし qualified は
23:02〜01:52 に集中し、exec_net が net を大きく上回る回が多かった
（入口quoteが想定より良いのか、基準価格の取り方のズレか未特定）。
panel は「最終精査（出口quote追加）へ進行」と判定。

- 出口レグにも Paraswap quote を追加: 入口で受け取る数量そのものを
  逆向き quote の投入量にし、最終受取額を基準価格で評価した
  `roundtrip_exec_net_pct`（両レグ実測、想定手数料なし、gas は両 quote 実測）
  を記録する。従来 `exec_net_pct`（入口実測＋exit想定）は比較用に残し、
  差分で exec_net>net の乖離原因を切り分ける。
- **合格の形（最終精査）: `roundtrip_exec_net_pct` +0.30% 以上 かつ
  `persist_60s_net_pct` +0.30% 以上（初回 net と完全一致しない）が
  1日3回以上**（CSV の `qualified=1`）。両レグ実測で満たせば昇格完了。
- 48時間再測定し、合格0回なら Fail Fast。

## 判定（2026-12-21 FJ最終判断）— 終了（再測なし）

- ノヴァ見立て: 終了保留・429対策後に再測48時間。むぎ意見: 条件付き賛成（再測1回限り）。
- FJ判定: **終了。再測しない。**
- 根拠数値（2026-12-20夜〜21朝集計、commit `1ea4a50`）: 候補23行（初期net最大+1.6617%）だが両レグexec quote全23件がHTTP 429で失敗し、両レグ実測値0/2,700行、qualified 0。エラー154行（5.7%）、persist_60s同値6/23。
- 留保: qualified 0は「取れない」証拠ではなく両レグ測定の全欠測。合格ライン（両レグ実測net≥+0.30%・persist_60s≥+0.30%かつ同値でない・3件/日）は緩和していない。
- 運用反映: fleet.sh一覧から除外、summary.pyはended扱い。フォルダとCSVは記録として残す。
