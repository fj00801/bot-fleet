# 013 Pendle PT/YT 満期ディスカウント監視（型② インセンティブ/ポイント乖離）

## 背景（2026-12-19 panel 進捗相談 新ネタ exp-013）

- Pendle は利回り付き資産を PT（元本トークン、満期に会計資産1枚へ償還）と
  YT（利回りトークン、満期までの利回り＋ポイントを受け取る）に分ける。
  PT は満期まで割引価格で取引され、割引率が implied APY。YT 価格は概ね
  会計資産価格 − PT 価格（パリティ）で決まる。原資産の多くはポイント期待で
  価格が付くステーブル（sUSDe / siUSD / USDai 等）で、ポイント期待の剥落や
  満期接近で implied APY が跳ね、PT が割安化する局面がありうる、というのが
  型②の仮説。誰が損をするか: 満期を待てず今すぐ現金化したい PT 保有者。
  なぜ割引が残るか: 満期拘束、原資産の depeg リスク、薄いマーケット。
- 教訓（2026-12-16 判定、exp-009 出口検証）: 合格の形は quote 差ではなく
  出口込み net で書く。入口の割安は出口の割引で消えることがある。
- panel 改善（2026-12-19）: ①推計値を含む実験は CSV に `raw_spread` を併記。
  ②判定ゲート提出時に `source_type`（`pool_quote` / `aggregator_best` /
  `market_ref`）タグ必須。aggregator_best / market_ref のみの候補は
  「仮昇格（要再測）」。本実験は両方を実装（下記）。

## 何を測るか

対象9マーケット（$65 ≒ ¥10,000 相当、300秒間隔、1ラウンド = 9行）:

| target | chain | PT アドレス | 満期 | 残日数* | 流動性* |
|---|---|---|---|---:|---:|
| eth-PT-siUSD-7JAN2027 | Ethereum (1) | `0x76543ac61ba84c6feeee76c6a918127bf0ca5fd1` | 2027-01-07 | 19日 | $16.18M |
| eth-PT-reUSD-20MAY2027 | Ethereum (1) | `0x5fa2b8e778eefc416811cd13322fac6eb36f29e0` | 2027-05-20 | 152日 | $5.06M |
| eth-PT-sUSDE-25FEB2027 | Ethereum (1) | `0x425c0ba61271e6b7a538a4c34a77ed825a81017c` | 2027-02-25 | 68日 | $3.82M |
| eth-PT-strUSD-25FEB2027 | Ethereum (1) | `0xe987aa6f6e5444cdaa126f987b08f4de47594112` | 2027-02-25 | 68日 | $3.25M |
| arb-PT-sUSDai-25FEB2027 | Arbitrum (42161) | `0xe9d07c2a3588b9a25edd55664be44ecfe5f92fce` | 2027-02-25 | 68日 | $2.75M |
| arb-PT-USDai-25FEB2027 | Arbitrum (42161) | `0xfaf260b16d3fa1609c74799089ad3cedfcd703fc` | 2027-02-25 | 68日 | $0.17M |
| base-PT-USDe-28FEB2027 | Base (8453) | `0x065a77445757d6c1baa5441952cb5517a0e20cd7` | 2027-02-28 | 71日 | $0.010M |
| base-PT-USDe-31MAY2027 | Base (8453) | `0x8fd93a272dba4511d5c3a56de9d439f4851ae48e` | 2027-05-31 | 163日 | $0.016M |
| base-PT-USDe-31AUG2027 | Base (8453) | `0xbe454e51c5ab4af33e966448bb7c14fe2187a8c5` | 2027-08-31 | 255日 | $0.015M |

\* 2026-12-19 Pendle markets API 実測値。全対象 PT decimals 18、USDC 6桁、
isActive=true、満期は観測14日より先。検証ソースは全て同 API
（`GET /core/v1/{chainId}/markets?limit=100`、鍵なし）。

- 選定理由: Ethereum は流動性上位のステーブル系 PT 4件。Arbitrum の active は
  4件のみで流動性のある2件。Base は USDC 経路で convert できたのが USDe 系
  PT のみ（PT-reUSD / PT-sUSD.infra / PT-USD.infra は convert が
  "This token cannot be swapped" を返したため除外、2026-12-19 実測）。
  Base 3件は同一原資産・満期違いで割引の期間構造を見る。株式系 PT
  （NVDA/GOOGL 等）と ETH 系 PT は価格帯が違い型③/別仮説になるため v1 対象外。

1対象あたり2段で測る:

- **raw_spread_pct**（併記義務、raw_source_type=`market_ref`）: Pendle markets
  API の参照 PT 価格（pt.price.usd）に対し、買い quote の実効価格
  （$65 / 受け取り PT 枚数）が何%割安か。正 = 割安。あわせて
  `pt_discount_pct`（満期償還比の割引、markets API の ptDiscount）、
  `implied_apy_pct` / `underlying_apy_pct` / `liquidity_usd` を記録する。
- **net_pct**（判定用・出口込み、source_type=`aggregator_best`）: $65 USDC で
  Pendle convert API（`GET /core/v2/sdk/{chainId}/convert`、
  enableAggregator=true、鍵なし、receiver はダミー）により PT を買い、
  受け取った PT を即座に逆 convert で USDC へ売り戻す。戻り USDC の増減から
  ガス2tx分を控除する。**合格判定はこれだけ**で行う。
  - ガス USD = convert 応答 gasUsed 合計 × チェーン gasPrice（公開 RPC
    eth_gasPrice、鍵なし）× ETH 価格（DefiLlama coins）。換算材料が取れない
    行は net を空欄にし error 列に残す（推計で埋めない。net_gross は残す）。
  - Pendle 手数料 fee.usd は出力額に反映済みの前提で二重控除しない（列に記録）。

### 2026-12-19 実測で分かったこと（設計の根拠、VM から curl）

$65 USDC 往復 convert quote（ガス控除前 gross、ガス推計は上記方式）:

| target | PT 受け取り | 戻り USDC | gross net | ガス推計 | net（ガス込み概算） |
|---|---:|---:|---:|---:|---:|
| eth-PT-siUSD-7JAN2027 | 65.2580 | 65.0030 | +0.005% | 約$0.20 | 約−0.30% |
| eth-PT-reUSD-20MAY2027 | 67.3252 | 64.8298 | −0.262% | 約$0.08 | 約−0.39% |
| eth-PT-sUSDE-25FEB2027 | 65.5206 | 64.9579 | −0.065% | 約$0.10 | 約−0.21% |
| eth-PT-strUSD-25FEB2027 | 66.5019 | 64.9005 | −0.153% | 約$0.12 | 約−0.33% |
| arb-PT-sUSDai-25FEB2027 | 66.3625 | 64.9063 | −0.144% | 約$0.05 | 約−0.22% |
| arb-PT-USDai-25FEB2027 | 65.8294 | 64.9482 | −0.080% | 約$0.04 | 約−0.14% |
| base-PT-USDe-28FEB2027 | 65.8494 | 64.9498 | −0.077% | 約$0.005 | 約−0.09% |
| base-PT-USDe-31MAY2027 | 66.5624 | 64.9961 | −0.006% | 約$0.005 | 約−0.01% |
| base-PT-USDe-31AUG2027 | 67.8172 | 64.8792 | −0.186% | 約$0.005 | 約−0.19% |

- 平常時の往復 net は全対象負（概算 −0.01〜−0.39%）。これが「普通の日」の基準。
  mainnet はガスが支配的（gasUsed 計 1.2〜2.9M、gasPrice 0.044 gwei 実測でも
  $0.08〜0.20 = 0.12〜0.31%）。Base はガスほぼ無視できるが流動性が薄い。
- pt_discount（満期償還比）は平常時 0.38〜3.89% と大きいが、これは満期までの
  利回りそのもので利益ではない。implied APY − underlying APY は
  −0.91〜+7.24pp（USDe 系は underlying APY 0 表示のため大きく出る）。
- PT+YT パリティ乖離（会計資産価格 − (PT+YT) 価格）は大半の対象で 0.000%
  （YT 価格がパリティから逆算されている）。例外は eth-PT-strUSD +0.361%、
  eth-PT-reUSD +0.181%、eth-PT-siUSD −0.071%。パリティ自体は raw として
  弱いため、raw_spread は実行 quote と参照価格の差で定義した。
- convert は enableAggregator=false だと tokenIn が SY 入力トークンに限られる
  （USDC 不可、400 実測）。true では外部アグリゲータ（KYBERSWAP / OKX 実測）
  経由になるため source_type は aggregator_best。Paraswap 直接 quote は
  PT に対して "No routes found"（arb PT-sUSDai 実測）で使えない。
- markets API は limit 最大100（101以上は400）。Ethereum は total 527 件中
  先頭100件に全対象が入っていたが、順位変動で範囲外に落ちると参照が欠落する
  （error 列に "ref missing"、net 測定は継続）。

### 正直な留保

- **net は即時売り戻しという最も厳しい出口。** 割引を実際に取る出口は満期保有
  （19〜255日拘束、原資産 depeg リスク込み）か implied APY 低下待ちであり、
  即時往復で +0.45% が出るのはルート非対称性がある場合に限られる。逆に言えば
  ここで合格すれば出口は既に証明済み。raw / pt_discount が大きく net が
  伴わない状態が続けば exp-009 と同じ「取れない乖離」判定材料になる。
- **source_type は aggregator_best。** panel 改善ルールにより、ここで合格しても
  「仮昇格（要再測）」であり、pool_quote（Pendle AMM 直接、SY 入力トークン
  経由）での再測と出口検証を通過するまで昇格キューには入れない。
- 割引はタダの利益ではない。ポイント無価値化・原資産 depeg の実リスクが
  implied APY に織り込まれている局面では、割安はリスクの対価。合格しても
  即実弾ではなく、出口検証と checklist v2 に進むだけ。
- quote は約定ではない。convert 応答は tx 生成用の見積もりで、slippage=0.01
  設定。gasUsed は推計値、gasPrice は取得時点の値。Base 対象は流動性
  $10〜16k と薄く、$65 でも quote と実約定の差が出うる。
- YT 自体の往復は v1 では測らない（PT+YT パリティがほぼ恒等式のため）。
  YT 側に独立した歪みが出る局面は pt_discount / implied APY の動きとして
  間接的に記録される。

## 合格の形

- **出口込み net +0.45% 以上が30分以上持続するエピソードが、14日間で2回以上**
  （panel 2026-12-19）。
- 集計は行数でなくエピソード数: 同一対象で qualified（net ≥ +0.45%）が
  連続する区間を1エピソードとし、区間の時間幅（最初と最後の qualified 行の
  timestamp 差）が30分（1800秒）以上のものだけ数える。300秒間隔なら
  7ラウンド連続が目安。エラー行・閾値割れで区間は切れる（保守的に数える）。
  CSV の qualified / sustained_min 列が集計材料。
- 観測期間: 14日間（既定 4032回 × 300秒 = 14日分）。

## 終了条件（Fail Fast）

- **開始7日時点で最大 net < +0.20% なら Fail Fast 候補**（panel 条件。
  判定は CSV 集計表を見て FJ / panel が行う。raw_spread / pt_discount の
  最大も併記して「割引自体が無い」のか「あるが出口で消える」のかを区別する）。
- 403/429 等で quote が安定取得できず測定不能なら終了
  （error 列に残し、「0件」と「取得失敗」を区別する）。
- raw_spread / pt_discount だけ大きく net が伴わない状態が続く場合は
  「取れない乖離」として終了寄りの判定材料にする（exp-009 と同じ構造）。

## コスト前提

- サイズ $65（約¥10,000、資金ルール内）。ガスは gasUsed × gasPrice × ETH価格
  で往復2tx分を控除。スリッページと Pendle 手数料は quote 出力額に内包。
- 満期保有出口のコスト（拘束期間・depeg リスク）は v1 では未測（留保参照）。

## 実行

- `cargo run --release`（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象9行、32列）
- 調整: `THRESHOLD_PCT` を環境変数で上書き可。テスト用に
  `PENDLE_BASE_URL` / `LLAMA_BASE_URL` で API base を差し替え可（既定は本番）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。PC 実行前提
  （VM の reqwest からは Pendle / DefiLlama へ到達できず error 行になることを
  2026-12-19 実走で確認。curl では到達可、公開RPC gasPrice は reqwest でも可。
  PC 初回ダイジェストで実値確認が必要）

## 結果

（未開始。判定後にここへ数字と判定を書く）
