# 011 LRT/LST DEX ディスカウント監視（型② インセンティブ/ポイント乖離）

## 背景（2026-12-19 panel 土曜バッチ 新ネタ exp-011）

- weETH（ether.fi）/ ezETH（Renzo）/ rsETH（Kelp）は LRT、wstETH（Lido）は LST で、、ステーキング＋リステーキング
  報酬とポイント期待で価格が決まる LRT。償還（withdrawal queue）は数日〜数週間
  かかるため、DEX 価格は償還レートに対して割引（ディスカウント）になりうる。
  ポイント期待が剥がれる局面・償還待ちが長い局面では割引が深くなる、というのが
  型②の仮説。誰が損をするか: 今すぐ ETH が欲しくて償還を待てない売り手。
  なぜ割引が残るか: 償還キュー拘束・ポイント価値の不確実性・depeg リスク。
- 教訓（2026-12-16 判定、exp-009 出口検証）: 合格の形は quote 差ではなく
  出口込み net で書く。入口の割安は出口の割引で消えることがある
  （exp-009: 入口 +0.664% → 出口込み最大 −0.064% で終了）。
- panel 改善（2026-12-19）: 推計値を含む実験は CSV に `raw_spread` を併記する。
  本実験は raw_spread_pct（参照レート比の割安度）を全行に記録する。

## 何を測るか

対象11ペア（$65 ≒ ¥10,000 相当、300秒間隔、1ラウンド = 11行）:

| pair | chain | LST アドレス | 検証ソース |
|---|---|---|---|
| eth-weeth | Ethereum (1) | `0xcd5fe23c85820f7b72d0926fc9b05b43e359b7ee` | Paraswap tokens API + DefiLlama coins |
| eth-ezeth | Ethereum (1) | `0xbf5495efe5db9ce00f80364c8b423567e58d2110` | GeckoTerminal 検索 + DefiLlama coins |
| eth-rseth | Ethereum (1) | `0xa1290d69c65a6fe4df752f95823fae25cb99e5a7` | GeckoTerminal 検索 + DefiLlama coins |
| arb-weeth | Arbitrum (42161) | `0x35751007a407ca6feffe80b3cb397736d2cf4dbe` | Paraswap tokens API + DefiLlama coins |
| arb-ezeth | Arbitrum (42161) | `0x2416092f143378750bb29b79ed961ab195cceea5` | GeckoTerminal 検索 + DefiLlama coins |
| arb-rseth | Arbitrum (42161) | `0x4186bfc76e2e237523cbc30fd220fe055156b41f` | GeckoTerminal 検索 + DefiLlama coins |
| base-weeth | Base (8453) | `0x04c0599ae5a44757c0af6f9ec3b93da8976c150a` | Paraswap tokens API + DefiLlama coins |
| base-ezeth | Base (8453) | `0x2416092f143378750bb29b79ed961ab195cceea5` | GeckoTerminal 検索 + DefiLlama coins |
| eth-wsteth | Ethereum (1) | `0x7f39c581f595b53c5cb19bd0b3f8da6c935e2ca0` | DefiLlama coins + Paraswap quote 実測 |
| arb-wsteth | Arbitrum (42161) | `0x5979d7b546e38e414f7e9822514be443a4800529` | GeckoTerminal 検索 + DefiLlama coins + Paraswap quote 実測 |
| base-wsteth | Base (8453) | `0xc1cba3fcea344f92d9239c08c0568f6f2f0ee452` | GeckoTerminal 検索 + DefiLlama coins + Paraswap quote 実測 |

- 全対象 decimals 18（DefiLlama coins で確認、confidence 0.99）。WETH は各チェーン
  標準アドレス（Paraswap tokens API で確認）。
- **base-rseth はアドレス未確認のため v1 対象外**（推測で入れない）。
- ezETH / rsETH は Paraswap の tokens リストに無いが、quote 自体は取得できた
  （下記実測）。リスト掲載と quote 可否は別、という記録。

1ペアあたり2段で測る:

- **raw_spread_pct**（併記義務）: DefiLlama coins 参照価格から作る参照レート
  （LST価格 / ETH価格、市場参照）に対し、Paraswap 買い quote（WETH→LST）の
  実効レートが何%割安か。正 = ディスカウント。
- **entry_net_pct**: 参照レートで評価した入口の得 − 買いガス%。
- **net_discount_pct**（判定用・出口込み）: 買いで受け取った LST を即座に
  逆 quote（LST→WETH）で売り戻し、開始 WETH 比の増減 − ガス2tx%。
  **合格判定はこれだけ**で行う。raw / entry は「どこで何が起きたか」の記録。

### 2026-12-19 実測で分かったこと（設計の根拠、VM から curl）

ETH $1,564.7、開始 0.041542 WETH（$65）での往復 quote:

| pair | 参照レート (ETH) | 買い実効レート | 往復 net（ガス込み） |
|---|---:|---:|---:|
| eth-weeth | 1.1091 | 1.1099 | −0.069% |
| eth-ezeth | 1.0842 | 1.0860 | −0.169% |
| eth-rseth | 1.0553 | 1.0695 | −1.388% |
| arb-weeth | 1.1091 | 1.1083 | −0.039% |
| arb-ezeth | 1.0842 | 1.0846 | −1.131% |
| arb-rseth | 1.0553 | 1.0677 | 未測（買いのみ確認） |
| base-weeth | 1.1091 | 1.1098 | −0.026% |
| base-ezeth | 1.0842 | 1.0850 | −0.123% |
| eth-wsteth | 1.2521 | 1.2514 | −0.071% |
| arb-wsteth | 1.2521 | 1.2509 | −0.030% |
| base-wsteth | 1.2521 | 1.2516 | −0.019% |

- 平常時の往復 net は全ペア負（−0.03〜−1.39%）。これが「普通の日」の基準。
  rsETH / arb-ezeth は流動性が薄く（GeckoTerminal プール reserve 数千ドル級）、
  売り戻し側の滑りが大きい。weETH は mainnet プール reserve $3〜8M 級で往復も浅い。
- Paraswap は VM から約15回連続呼び出しで HTTP 429（rate limit）。
  当初対策は quote 間隔 1500ms、403/429 は再試行せず error 列に即記録する設計
  （exp-010 の教訓）だったが、**初夜（2026-12-19 16:15〜12-20 10:19、2,127行）
  のエラー率は13.6%で全て429** だった（qualified 0件、net 最大 −0.004%）。
- 2026-12-20 panel 結論を受けて429対策を強化（exp-010/012 と同形式）:
  ① quote 間隔 1500ms → **4000ms**（22 quote/ラウンドで約88秒、300秒間隔内に
  収まる）② **ペア別サーキットブレーカー**（連続429が3回でそのペアを
  6ラウンド＝約30分停止し、1回プローブ。プローブ再429で即再停止、
  成功で復帰）③ **429直後の追加バックオフ15秒**（次の quote 前に1回だけ）。
  停止中の行は error 列に `skipped:` と明記し、実APIエラー率とは分けて
  数える（summary.py が別計数。欠測を「候補なし」と読ませない）。
  調整は `QUOTE_INTERVAL_MS` / `PARASWAP_429_TRIP` /
  `PARASWAP_COOLDOWN_ROUNDS` / `PARASWAP_429_BACKOFF_MS` で上書き可。
  効果は次回 CSV のエラー率（skipped 除く）と skipped 率で判定材料にする。
- DefiLlama `yields.llama.fi/lsdRates` には LRT（weETH/ezETH/rsETH）が
  含まれていない（2026-12-19 確認、31件は LSD のみ）。償還レートの鍵なし
  参照源は未確認のため、v1 の参照は市場価格（coins）を使う（留保参照）。

### 正直な留保

- **参照レートは市場価格であって償還レートではない。** 市場全体が償還レート比で
  割引いていても raw_spread には出ない（参照も一緒に下がる）。raw が拾うのは
  「そのチェーン・その瞬間の DEX が市場参照より割安か」だけ。償還レートとの差は、
  合格候補が出た後の出口検証（償還キュー日数・手数料・拘束中の価格リスク込み）
  で別途測る。panel の型②仮説（償還比ディスカウント）そのものの直接測定ではない。
- net_discount は即時売り戻しという**最も厳しい出口**。実際に割引を取る出口は
  償還（数日〜数週間拘束）か割引縮小待ち（保有リスク）であり、即時往復で
  +0.40% が出るのはルート非対称性がある場合に限られる。逆に言えば、ここで
  合格すれば出口は既に証明済み。entry_net が大きく net が伴わない状態が続けば
  exp-009 と同じ「取れない乖離」判定材料になる。
- ディスカウントはタダの利益ではない。depeg（スラッシング・プロトコル事故・
  ポイント無価値化）の実リスクが価格に織り込まれている局面では、割安は
  リスクの対価。合格しても即実弾ではなく、出口検証と checklist v2 に進むだけ。
- quote は約定ではない。$65 でも薄いプール（rsETH 等）では quote と実約定の
  差が大きい可能性がある。ガスは Paraswap の gasCostUSD 推計値。
- L2 の ezETH / rsETH はブリッジ版であり、正規性（canonical かどうか）は
  未確認。exp-009 の非正規 bridged USDT の教訓から、合格候補が出たら
  まずトークンの素性と出口（ブリッジ戻し可否）を確認すること。
- 参照価格取得失敗時は直近 ETH 価格でサイズ決めを続け、error 列に明記する
  （raw / entry は空欄。net はサイズ近似でも % として有効）。

## 合格の形

- **出口込み net_discount +0.40% 以上が30分以上持続するエピソードが、
  14日間で2回以上**（panel 2026-12-19）。
- 集計は行数でなくエピソード数: 同一ペアで qualified（net ≥ +0.40%）が
  連続する区間を1エピソードとし、区間の時間幅（最初と最後の qualified 行の
  timestamp 差）が30分（1800秒）以上のものだけ数える。300秒間隔なら
  7ラウンド連続が目安。エラー行・閾値割れで区間は切れる（保守的に数える）。
  CSV の qualified / sustained_min 列が集計材料。
- 観測期間: 14日間（既定 4032回 × 300秒 = 14日分）。

## 終了条件（Fail Fast）

- **開始7日時点で最大 net_discount < +0.20% なら Fail Fast 候補**
  （panel 条件「最大ディスカウント +0.20%未満が続けば終了」の運用化。
  判定は CSV 集計表を見て FJ / panel が行う。raw_spread の最大も併記して
  「割引自体が無い」のか「あるが出口で消える」のかを区別する）。
- 403/429 等で quote が安定取得できず測定不能なら終了
  （error 列に残し、「0件」と「取得失敗」を区別する）。
- entry_net だけ大きく net_discount が伴わない状態が続く場合は
  「取れない乖離」として終了寄りの判定材料にする（exp-009 と同じ構造）。

## コスト前提

- サイズ $65（約¥10,000、資金ルール内）。ガスは Paraswap gasCostUSD を
  往復2tx分そのまま控除。スリッページは quote 自体に内包。
- 償還出口のコスト（キュー拘束・償還手数料）は v1 では未測（留保参照）。

## 実行

- `cargo run --release`（既定 4032回 × 300秒 = 14日分。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象11行）
- 調整: `THRESHOLD_PCT` を環境変数で上書き可。429対策は
  `QUOTE_INTERVAL_MS`（既定4000）/ `PARASWAP_429_TRIP`（既定3）/
  `PARASWAP_COOLDOWN_ROUNDS`（既定6）/ `PARASWAP_429_BACKOFF_MS`
  （既定15000）で上書き可。テスト用に
  `PARASWAP_BASE_URL` / `LLAMA_BASE_URL` で API base を差し替え可（既定は本番）
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし。PC 実行前提
  （VM は Paraswap 429 が出やすい）

## 結果

（未開始。判定後にここへ数字と判定を書く）
