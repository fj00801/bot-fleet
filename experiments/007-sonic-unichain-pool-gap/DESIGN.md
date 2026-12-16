# 007 Sonic / Unichain プール歪み（往復 net 測定）

## 背景（2026-12-16 panel 判定、判定キュー枠1）

- weak-evm-scanner（2026-12-15）で Sonic / Unichain にプール歪み候補が集中した。
  Sonic USDC.e/WETH 0.05%（Oku Trade）は流動性約 $7k に対し回転率 18.0 と異常値で、
  AMM 間のルーティング不全や手数料設定ミスによる「純粋なプール歪み」の可能性がある（panel）。
- Unichain は TVL $16.5M・出来高/TVL 比 0.81 と健全なフローがあり、ガス代負けしない歪みを狙える。
- Elysium（出来高/TVL 比 3.55、価格変動 ±26〜44%）は歪みではなく流動性枯渇/崩壊挙動として対象外。
- 教訓（2026-12-16 判定）: 合格の形は quote 差ではなく手数料後往復 net で書く。

## 何を測るか

対象6プール（2026-12-15 ダイジェスト＋2026-12-16 GeckoTerminal 実測で選定）:

| 対象 | プール | 流動性（12-16実測） |
|---|---|---:|
| sonic-usdce-weth-oku | USDC.e / WETH 0.05% `0xcfd41df8…c477e` | 約 $6.9k |
| sonic-weth-ws-shadow | WETH / wS 0.15% `0xb6d9b069…8d3` | 約 $59.8k |
| sonic-usdce-ws-shadow | USDC.e / wS 0.15% `0x324963c2…9e70` | 約 $115.6k |
| unichain-hype-usdc-v4 | HYPE / USDC 0.05% `0xc4f39378…a53279c` | 約 $307k |
| unichain-usdc-weth-v3 | USDC / WETH 0.3% `0x89270589…e49` | 約 $734.8k |
| unichain-wbtc-eth-v4 | WBTC / ETH 0.05% `0x51f9d63d…771` | 約 $129.3k |

- プール価格: GeckoTerminal 無料API（鍵なし）`/networks/{sonic,unichain}/pools/{address}`。
  価格比・`pool_fee_percentage`・`reserve_in_usd`・24h出来高が取れる（2026-12-16 curl 実測）。
- 基準価格: DefiLlama coins（鍵なし）で ETH / S / HYPE / BTC / USDC を1回で取得し、
  asset/建値 の基準比を作る（2026-12-16 curl 実測、confidence 0.999）。
- 往復 net（¥10,000 ≒ $65 相当、2方向計算して良い方）:
  entry = 対象プール spot ±（プール手数料 + impact 近似）、
  exit = 基準価格 ∓ exit 想定手数料（Sonic 0.15% / Unichain 0.05%）、gas 2 tx 分を控除。
- 候補（net +0.30% 以上）は10秒後に再測し `persist_10s_net_pct` に記録する（持続確認）。

### 正直な留保（net は実行可能 quote ではない）

- Paraswap quote は Unichain (130) では使える（$65 USDC→WETH、gas 約 $0.0005 を実測）が、
  Sonic (146) は対応リストに載っているのに `Invalid network` で弾かれる（2026-12-16 実測）。
  KyberSwap は 429、OpenOcean は Cloudflare 403、LI.FI は keyless レート制限。
  そのため exit は想定手数料で計算し、net の内訳（gross / fee / impact / exit / gas）を
  全て CSV に残して再計算可能にした。
- impact 近似 `trade / reserve` は集中流動性プールでは過大評価になりうる
  （流動性 $6.9k のプールでは 0.94% と大きく出る）。感度を見るため
  `net_no_impact_pct`（impact なし版）も併記する。判定は両方を見て行う。
- USDC.e（ブリッジ版）の基準は USDC で代用している。USDC.e 自体のペッグ乖離は
  gross に混ざる（それ自体が歪みの一部でもある）。
- spot 価格は約定ではない。合格しても即実弾ではなく、次の検証
  （実行可能 quote での再測、atomic 実行可否）に進むだけ。

## 合格の形

- **往復 net +0.30% 以上かつ10秒以上持続する機会が、1日あたり5回以上**観測されること。
- 観測期間: 7日間（2026-12-17 〜 2026-12-23 目安）。

## 終了条件（Fail Fast）

- 開始から48時間経過時点で net +0.30% 超の機会が **0回** なら即終了。
- API レート制限に当たったら間隔を広げて継続。取得失敗は error 列に残し、
  「0件」と「取得失敗」を区別する（weak-evm-scanner の教訓）。

## 実行

- `cargo run --release`（既定 1440回 × 60秒 ≒ 24時間。Ctrl+C で止めても CSV は残る。
  7日観測は日ごとに起動し直す想定）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象6行）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

（未実施。2026-12-16 実装、panel 判定キュー枠1）
