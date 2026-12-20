# 019 Solana系メンテ・出金停止解除直後ラグ（型④専用）

## 背景・仮説

- Solana 系銘柄は、チェーン混雑・ウォレットメンテ・ノード障害等で取引所が
  入金／出金を一時停止することがある。停止中は裁定の「現物を運ぶ」脚が
  切れるため、CEX 価格と Solana DEX 価格の乖離が通常より開きうる
  （出金停止＝CEX 内に閉じ込められて割安、入金停止＝持ち込めず割高、が典型）。
- 解除（再開）直後は、①ステータス表示の更新と実際の送金可能化のずれ、
  ②入金確認数（例: Bitget SOL は depositConfirm 32）分の着金待ち、
  ③板・裁定資本の戻りの遅れ、により乖離が数分〜数十分残る可能性がある。
  本実験はこの「解除直後ラグ」だけを測る。型④（クロスチェーン・
  ブリッジ遅延）の専用実験であり、平常時の乖離は合格に数えない。
- exp-010/012/014（ブリッジ見積もりの往復 net）との違いは、見積もりの
  甘さではなく「送金可否の状態遷移」をトリガーにすること。exp-002
  （CEX 間価格差）との違いは、相手が Solana DEX の pool quote であり、
  判定窓が再開イベント直後に限定されること。
- 教訓の反映: 合格の形は quote 差でなく手数料後 net で書く（2026-12-16
  判定）。出口込みでないと数えない（exp-009）。行数でなくイベント
  （エピソード）数で数える。推計を含むため `raw_spread_pct` を全行併記し、
  `source_type` 列を持つ（2026-12-19 panel 改善）。

## 何を測るか

60秒間隔で、対象取引所×銘柄の入出金ステータス・CEX 板価格・Solana DEX
quote を取得し、再開イベント直後60分窓（`EVENT_WINDOW_MIN`）の net 乖離を測る。
既定 20160回 × 60秒 = 14日分。$65 相当（`TRADE_USD`）。

### 対象リスト（2026-12-20 curl 実測で鍵なし取得可を確認したものだけ）

銘柄（Solana ネイティブ／SPL、mint は Bitget/Gate の contractAddress と一致確認）:

| 銘柄 | mint | decimals | 備考 |
|---|---|---:|---|
| SOL | So11111111111111111111111111111111111111112 | 9 | チェーン代表。再開時は同一取引所の全銘柄に窓を波及 |
| JUP | JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN | 6 | |
| BONK | DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263 | 5 | |
| WIF | EKpQGSJtjMFqKZ9KQanSqYXRcF8fBopzLHYxdM65zcjm | 6 | |
| RAY | 4k3Dyjzvzp8eMZWUXbBCjEvwSkkk59S5iCNLY3QrkX6R | 6 | |
| PYTH | HZ1JovNiVvGrGNiiYvEozEVgZ58xaU3RKwX8eACQBCt3 | 6 | Jupiter 流動性は相対的に薄い（実測約$0.34M） |
| JTO | jtojtomepa8beP8AuQc6eXt5FriJwfFMwQx2v2f9mCL | 9 | 同上（実測約$0.23M） |
| USDC | EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v | 6 | ステータス専用行（価格乖離は測らない）。SOL チェーンの再開はチェーン全体の合図として全銘柄に窓を波及 |

取引所（入出金ステータスがチェーン単位で鍵なし取得できる所だけ）:

| 取引所 | 対象銘柄 | ステータスAPI（実測） | 価格API（実測） |
|---|---|---|---|
| Bitget | SOL/JUP/BONK/WIF/RAY/PYTH/JTO/USDC（8） | `GET api.bitget.com/api/v2/spot/public/coins?coin=X` の chains[]（chain=SOL）: withdrawable/rechargeable/withdrawFee/congestion | `spot/market/tickers?symbol=XUSDT` bidPr/askPr |
| Gate | 同上8 | `GET api.gateio.ws/api/v4/spot/currencies/X` の chains[]（name=SOL）: withdraw_disabled/deposit_disabled/withdraw_delayed | `spot/tickers?currency_pair=X_USDT` highest_bid/lowest_ask |
| KuCoin | SOL/BONK/WIF/RAY/PYTH/JTO（6） | `GET api.kucoin.com/api/v1/currencies/X`: isWithdrawEnabled/isDepositEnabled（チェーン分割なし＝通貨単位） | `market/orderbook/level1?symbol=X-USDT` bestBid/bestAsk |
| Coinbase | SOL/BONK/WIF/PYTH/USDC（5） | `GET api.exchange.coinbase.com/currencies/X` の supported_networks[]（id=solana）: status online/その他 | `products/X-USD/ticker` bid/ask（USD建て） |

1ラウンド = 27行（8+8+6+5）。DEX 側は Jupiter lite API（鍵なし）:
`price/v3` で $65 相当の数量を決め、`swap/v1/quote` で
token→USDC（売り）と USDC→token（買い）の両方向 quote を取る。
Solana 全体の状態は `status.solana.com/api/v2/status.json` の indicator を併記。

### 対象外にしたもの（2026-12-20 実測、理由を残す）

| 候補 | 実測 | 理由 |
|---|---|---|
| Binance | ticker が HTTP 451（地域制限） | VM から取得不可。PC でも日本居住者向け提供外のため対象外 |
| Bybit | ticker が HTTP 403（CloudFront 地域ブロック） | 同上 |
| OKX | `asset/currencies` が HTTP 401（要APIキー） | 価格は取れるが入出金ステータスが鍵なしで取れないため対象外 |
| Kraken | `Assets` の status=enabled のみ | 入金/出金の区別がなく再開イベントを定義できないため対象外 |
| KuCoin JUP | currencies が code 400302（IP制限地域） | VM 実測で取得不可のため KuCoin×JUP のみ除外 |
| KuCoin USDC | contractAddress が ERC20 のみ表示 | SOL チェーン単位の状態が分からないため除外 |
| Coinbase JUP | status=delisted（ethereum ネットワークのみ） | 上場廃止のため除外。RAY/JTO は対象リストに入れていない |
| Solana RPC getHealth | POST がタイムアウトし未確認（⚠️） | 代替として status.solana.com を使う。RPC ヘルスは v1 に入れない |

### イベントと窓の定義（判定前に固定）

- **再開イベント**: 同一（取引所, 銘柄）で withdraw または deposit が
  `false → true` に遷移したラウンド。初回観測は基準でありイベントにしない。
  取得失敗（unknown）は false として扱わず、直前の既知状態と比較する。
- **stale 扱い**: 直前の既知状態から10分超空いて true を観測した場合、
  再開時刻が特定できないため `resume_stale` として記録するが窓は開かない
  （ラグ窓の水増し防止）。
- **窓**: 再開から60分（`EVENT_WINDOW_MIN`）。窓内の行だけ合格判定の対象。
  平常行も全て記録し、「普通の日」の乖離分布と比較できるようにする。
- **チェーン波及**: SOL または USDC（SOLチェーン）の再開はチェーン全体の
  メンテ解除とみなし、同一取引所の全対象銘柄に同じ event_id で窓を開く。
  個別銘柄の再開が10分以内に同一取引所で複数起きた場合も同一 event_id に
  束ねる（1回のメンテ解除で複数銘柄が光っても「1件」と数える）。
- **実行可能性**: `buy_cex_sell_dex` 方向は withdraw_enabled=1 の行だけ、
  `buy_dex_sell_cex` 方向は deposit_enabled=1 の行だけ qualified になりうる。
  窓が開いていても当該銘柄の送金がまだ止まっていれば数えない。

### 指標（全行記録）

| 列 | 定義 |
|---|---|
| `withdraw_enabled` / `deposit_enabled` | 1/0。取得失敗・不明は空欄（0で偽装しない） |
| `status_event` | `withdraw_resume` / `deposit_resume` / `both_resume` / `chain_resume` / `resume_stale` / 空 |
| `event_id` / `minutes_since_resume` / `in_event_window` | 窓の識別と経過分 |
| `cex_bid` / `cex_ask` / `cex_quote_ccy` | CEX 板（USDT、Coinbase のみ USD） |
| `dex_sell_price_usd` | Jupiter quote token→USDC の $65 相当実効価格 |
| `dex_buy_price_usd` | Jupiter quote USDC $65→token の実効価格 |
| `dex_route` | quote の routePlan ラベル（プール名の証跡） |
| `raw_buy_cex_pct` | (dex_sell / cex_ask − 1)×100。コスト控除前 |
| `raw_buy_dex_pct` | (cex_bid / dex_buy − 1)×100。コスト控除前 |
| `raw_spread_pct` | 採用方向（net 最大）の raw。`net = raw − cost` が成り立つ形で併記 |
| `direction` | `buy_cex_sell_dex` / `buy_dex_sell_cex` |
| `cost_pct` | 下記コスト前提の合計% |
| `withdraw_fee_usd` / `withdraw_fee_known` | Bitget は API 実値×価格、他は前提値（known=0） |
| `net_pct` | **判定値**。raw_spread − cost |
| `above_candidate` | 窓内・実行可能方向で net ≥ +0.20% |
| `qualified` | 窓内・実行可能方向で net ≥ +0.40% |
| `is_qualified_event_first` | その event_id で初めて qualified になった行（件数の数え方） |
| `solana_network_status` | status.solana.com indicator（none/minor/major/critical/unknown） |
| `source_type` | 全行 `pool_quote+market_ref`（DEX はプール quote、CEX 板は参照価格） |
| `error` | 取得失敗の内容。空欄＝正常。失敗を「乖離なし」と誤読しない |

### コスト前提（env で上書き可、実測でないものは明記）

- CEX taker: 0.10%（`CEX_TAKER_PCT`、前提値。取引所・ティアで異なる）
- DEX swap 手数料・価格影響: Jupiter quote の outAmount に控除済みのため
  二重に引かない（route と priceImpact は quote 側の値）
- Solana ガス: $0.01/回（`GAS_USD`、前提値。混雑時は優先手数料で増える）
- 出金手数料: Bitget は API の withdrawFee（token建て）×DEX価格で実値。
  実測例（2026-12-20）: SOL 0.001 / JUP 5.01 / BONK 490,196 /
  USDC(SOL) 0.5。$65 に対して JUP・BONK は約$1（約1.5%）と重い。
  Gate/KuCoin/Coinbase は公開APIに手数料が無いため前提 $0.50
  （`ASSUMED_WITHDRAW_FEE_USD`、`withdraw_fee_known=0` で区別し、
  raw_spread から再集計可能にする）
- 入金手数料: 0 と仮定（多くの取引所で無料だが未確認。留保参照）
- 両側に原資（CEX の USDT/USD と Solana ウォレットの USDC/SOL）を
  置く前提の片道裁定。原資のリバランス費用は出金手数料以外含めない。

## 合格の形

- **再開イベント直後60分窓で、手数料後 net +0.40% 以上
  （`pool_quote+market_ref`）が、異なる再開イベントで3件以上**
  （同一 event_id 内の複数行・複数銘柄は1件。行数は数えない）。
- 観測期間: 14日間（既定 20160回 × 60秒）。
- 合格しても `source_type=pool_quote+market_ref` のため、CEX 側は板の
  参照価格であり約定保証ではない。昇格前に CEX 側の実執行可能性
  （板の厚み・最小出金額・着金時間）と checklist v2 の確認が要る。

## 終了条件（Fail Fast）

- **14日間で再開イベントが0件なら終了**（測る局面自体が来なかった。
  「乖離が無かった」ではなく「イベントが無かった」と記録する）。
- 再開イベントはあったが qualified イベントが3件未満なら、14日で判定し
  原則終了（窓内 net の最大値・候補件数を数字で残す）。
- エラー率が20%超（error 列のある行 / 全行）で測定不能なら終了寄りの
  判定材料にする。403/429 は再試行せず error 列に即記録する。

## 2026-12-20 実測スナップショット（設計の根拠、「普通の日」）

| 項目 | 実測 |
|---|---|
| ステータス | 対象27組すべて入出金可（Bitget congestion=normal、Coinbase solana network=online、status.solana.com indicator=none） |
| SOL 価格 | Bitget bid/ask 59.34/59.35、Gate 59.32/59.33、KuCoin 59.31/59.32、Coinbase 59.27/59.28、Jupiter price 59.262 |
| Jupiter quote | SOL 1.1 → USDC 65.302（route: Deriverse）、USDC 65 → JUP 326.30（route: Scorch+Whirlpool）、BONK→USDC も取得可 |
| 平常時の乖離感 | CEX 間・DEX 間とも数 bp〜0.1%程度。+0.40% は平常時には出ない水準で、イベント窓限定の判定として妥当 |
| 出金手数料の重さ | Bitget 実値で JUP/BONK/WIF/RAY/PYTH/JTO は $65 に対し約0.7〜1.5%。buy_cex_sell_dex 方向は手数料でほぼ消える見込みで、取れるなら主に SOL か入金側方向、という事前予想も記録しておく |

## 正直な留保

- ステータスAPIの表示が実際の送金可否と一致する保証はない（表示が先に
  戻る／遅れる両方ありうる）。本実験は「表示の再開」をトリガーに測る
  もので、実送金での確認は昇格後の精査事項。
- 着金までの時間（入金確認数・取引所の処理待ち）中にも価格は動く。
  窓60分はその分の割り引きとして置いたもので、約定の保証ではない。
- CEX 板価格は最良気配であり、$65 の成行でその価格で約定する保証はない
  （`market_ref`）。Jupiter quote も署名時点では変わりうる。
- USDT 建てと USD 建て（Coinbase）と USDC 建て（DEX）を等価として比べている。
  ステーブルコイン間の乖離が大きい局面では net が歪む（raw 併記で再集計可）。
- KuCoin はチェーン分割がなく通貨単位の状態。SOL チェーンだけ止まって
  他チェーンが生きている場合に検出できない可能性がある。
- Gate の `withdraw_delayed` は「遅延」であり停止ではないため、イベント
  判定には使わず記録のみ（v1）。Bitget `congestion` も同様に記録のみ。
  ただし現行CSVには専用列が無く、error 列にも入れていない（v2 候補）。
- メンテは予告型（計画停止）が多く、解除時刻が事前に分かる場合がある。
  その場合「ラグ」は裁定参加者も待ち構えるため残りにくい。予告なし停止
  （混雑・障害）の解除の方が本命だが、本実験は両者を区別しない
  （区別は判定時のイベント精査で行う）。
- 14日で再開イベントが3件来る保証はない。来なければ終了条件どおり
  終わり、それ自体が「この型は頻度が足りない」という判定材料になる。

## 実行

- `cargo run --release`（既定 20160回 × 60秒 = 14日分。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 27行）
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `EVENT_WINDOW_MIN` /
  `CEX_TAKER_PCT` / `GAS_USD` / `ASSUMED_WITHDRAW_FEE_USD` / `TRADE_USD` /
  `CALL_INTERVAL_MS` を環境変数で上書き可
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

（未実施。2026-12-20 実装、push 承認待ち）
