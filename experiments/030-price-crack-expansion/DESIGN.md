# 030 価格の割れ拡張（型④、スキャナ/型④実験のターゲット拡張）

## 背景・位置づけ

- weak-evm-scanner（弱小EVMの薄いプール歪み拾い）と lead-scanner 型④軸が
  拾う「価格の割れ」を、既存実験の外側のチェーンで出口込み net として測る。
  exp-007 は Sonic/Unichain 3プール固定で最終精査中、exp-025 は
  Base/Arbitrum/Solana/Unichain の初週プール限定、exp-012/022 は
  ブリッジ見積もり側。どれも「成熟寄りL2・新興L2の薄いプール価格そのものの
  割れ」は測っていないため、ターゲット拡張として本機を置く。
- 既存機への直接追加でなく新規番号（030）にした理由: exp-007 は
  48時間再測定の判定条件が固定済みで対象追加が測定を汚す。スキャナは
  日次ダイジェスト形式で net 中央値・持続判定の CSV を持たない。
  拡張の意図は対象チェーン範囲に明記し、既存機の測定・判定は不変とする。
- 教訓の反映: 合格の形は quote 差でなく手数料後・出口込み net
  （2026-12-16 判定）。出口込みでないと数えない（exp-009）。
  推計を含むため `raw_spread_pct` を全行併記し `source_type` 列を持つ。
  行数でなくエピソード数・中央値持続で数える（exp-008 の行数水増し防止）。

## 何を測るか

60秒間隔・7日（既定 10080回）。$65（約¥10,000）相当。
対象チェーン（拡張範囲、判定前に固定）:

| network (GT) | coins slug | chain_id | 備考 |
|---|---|---:|---|
| optimism | optimism | 10 | Paraswap 対応だが出口確認は Relay に統一 |
| polygon_pos | polygon | 137 | 同上 |
| ink | ink | 57073 | exp-012 の新興側。プール価格の割れは未測 |
| soneium | soneium | 1868 | USDC.e 建てプール中心 |
| katana | katana | 747474 | vbUSDC/vbETH 建て |
| linea | linea | 59144 | — |
| mantle | mantle | 5000 | — |

### 対象プールの発見（毎ラウンド自動）

- GeckoTerminal `networks/{net}/pools?page=1&include=base_token,quote_token`
  （鍵なし）で各チェーン top pools を取得。
- フィルター（判定前に固定）: reserve $5k〜$1M（薄い側に割れが残る仮説）、
  24h出来高 $1k 以上、24h取引20件以上、片側がメジャー
  （USDC/USDC.e/USDT/USDT0/USDbC/vbUSDC/DAI/WETH/ETH/vbETH/WBTC/BTC/SOL/
  OP/ARB/POL/WMATIC/MNT/WMNT）。両側非メジャーは参照価格の信頼性が無く対象外。
- 参照価格は DefiLlama coins（鍵なし）で両トークンを一括取得。
  confidence 0.5 未満・欠落は「不明」として対象から外し件数を数える
  （ゼロ偽装禁止。heartbeat 行とログに `no_ref` 件数）。
- 選抜は `raw_spread_pct` の大きい順に最大12プール。前ラウンドで測った
  プールは中央値の連続性のため優先残留し（上限16）、top pools から
  落ちたら個別取得で最大4件まで追う。

### 指標（全行記録、39列）

| 列 | 定義 |
|---|---|
| `pool_ratio` / `ref_ratio` | プール価格比（base/quote）と coins 参照比 |
| `raw_gap_pct` | (pool_ratio/ref_ratio − 1)×100、符号付き |
| `raw_spread_pct` | 割安側を買って参照価格で売る gross%。base 割安時は逆数換算（gap −10% → +11.11%） |
| `direction` | `buy_base_sell_ref` / `sell_base_buy_ref` |
| `fee_pct` / `fee_known` | プール手数料。GT 値 or プール名の %、不明時は前提0.30%（known=0） |
| `impact_cost_pct` | 価格影響近似 (trade/reserve)×100（exp-007 と同じ近似） |
| `model_net_pct` | raw_spread − 手数料 − impact − 出口手数料想定0.05% − ガス% |
| `exit_net_pct` | 出口実測 net。入口はプール spot（手数料・impact 控除後数量）、出口は Relay 同チェーン swap quote で売り戻した受取額の参照価格評価 − ガス。model が合格水準以上、または raw > 5% のときだけ測る |
| `exit_confirm_net_pct` | raw > 5% 時の2回目の出口 quote net |
| `exit_check_required` / `exit_confirmed` | raw_spread > 5% で 1 / 出口 quote 2回とも合格水準以上で 1 |
| `roundtrip_net_pct` | **判定値**。exit_net があればそれ、無ければ model_net |
| `median_5m_pct` / `median_samples` / `median_span_sec` | 同一プール・同一方向の直近5分窓の net 中央値・サンプル数・span。空白180秒超で窓は切れる |
| `candidate` / `qualified` | net ≥ +0.10% / net ≥ +0.25% かつ raw>5% 出口確認ゲート通過 |
| `qualified_persist` | 中央値 ≥ +0.25% かつ span ≥ 270秒・サンプル5件以上（raw>5% 行は出口確認済みも必須） |
| `is_episode` / `episode_id` | qualified エピソードの初回行。件数はこの合計 |
| `is_persist_episode` | qualified_persist エピソードの初回行 |
| `source_type` | `pool_quote`（model のみ）/ `pool_quote+exec_exit`（出口実測あり） |
| `error` / `warn` | 取得失敗は error 行、出口未確認・対象なしは warn。失敗を「割れなし」と誤読しない |

### raw > 5% の出口確認（必須ゲート）

raw_spread が 5% を超える割れは、stale 価格・詐欺トークン・同名別トークンの
疑いが強い（exp-025 の sanity 上限10% と同じ問題意識）。本機では捨てずに
記録するが、**出口 quote を2回取り、2回とも exit_net ≥ +0.25% の場合だけ
`exit_confirmed=1` として qualified / qualified_persist に数える**。
1回目で水準未満、2回目で未満、取得失敗はいずれも warn に
`exit_unconfirmed: ...` と理由を残し、合格には数えない。

### 2026-12-20 実測（設計の根拠、VM から curl / python）

| 対象 | 結果 |
|---|---|
| GT `networks/{net}/pools` | optimism / polygon_pos / ink / soneium / katana / linea / mantle 全て HTTP 200。top pools は reserve 数千〜数十万ドル中心で、薄いプール仮説の対象域に一致（例: Soneium USDC.e/WETH 0.05% reserve $10,693、Ink USDC/USD₮0 $86,261） |
| GT `pool_fee_percentage` | top pools では null が多い。プール名末尾の %（例 `0.085%`）から読む方式にし、読めない場合は前提0.30%＋`fee_known=0` |
| coins 参照価格 | ink / soneium / katana / optimism / polygon / linea / mantle の slug で WETH・USDC 系とも取得可（confidence 0.99〜0.999、decimals 付き） |
| Relay 同チェーン swap | Ink USDC→WETH $65→0.0420786、Soneium USDC.e→WETH→0.0420013、Katana vbUSDC→vbETH→0.0420748、Linea USDC→WETH→0.0420712 と全て HTTP 200。出口確認の手段として使える |
| Paraswap | 対応チェーンは 1/10/56/100/130/137/146/999/4663/8453/42161/43114 のみ（400 応答で確認）。Ink/Soneium/Katana/Linea/Mantle は未対応のため、出口確認は全チェーン Relay に統一した（測定条件をチェーン間で揃えるため） |
| GT レート制限 | 短時間の連続取得で 429 を実測（search 経由）。呼び出し間隔1200ms、429 は再試行せず error 行に記録する |

## 合格の形

7日観測で次のどちらかを満たすこと（判定前に固定）:

- **net 中央値（`median_5m_pct`）≥ +0.25% が5分持続するエピソード
  （`is_persist_episode` 合計）が1件以上**、または
- **net ≥ +0.25% の qualified エピソード（`is_episode` 合計）が10件以上**。

どちらも raw > 5% の行は出口確認ゲート通過分だけを数える。
`source_type=pool_quote` の model net が主体のため、合格しても
**仮昇格**（入口レグの実行 quote 再測と checklist v2 が要る）。

## 終了条件（Fail Fast）

- **7日で上記どちらにも届かなければ終了**（中央値持続0件かつ
  エピソード10件未満）。最大 net・最大 raw_spread・対象プール数の推移を
  数字で残し、「割れ自体が無かった」のか「割れはあったが出口/コストで
  消えた」のかを分けて読む。
- **72時間時点で候補（net ≥ +0.10%）0件、または最大 net < +0.10% なら
  早期終了寄り**の判定材料にする（集計表を見て FJ / panel が判定）。
- エラー率20%超（error 行 / 全行）で測定不能なら終了寄り。
  403/429 は再試行せず error 行に即記録する。
- raw > 5% が頻出しても出口確認が一度も通らない場合は
  「取れない割れ」（stale/詐欺プールの価格表示）として終了寄りに読む。

## コスト前提

- サイズ $65（約¥10,000、資金ルール内）。
- プール手数料・impact は model 側で控除。impact 近似は集中流動性
  プールでは過大評価側（保守的）。`raw_spread_pct` 併記で再集計可能。
- ガスは往復2tx 前提 $0.10（`GAS_USD_2TX`）。exit_net では Relay 出口
  ガス実測＋入口想定（半分）に置き換える。
- 両側に原資を置く前提の片道裁定。リバランス・ブリッジ費用は含めない
  （同一チェーン内のみ測るため）。

## 正直な留保

- **入口レグはプール spot であって約定 quote ではない。** 出口だけ実測
  しても、入口で spot どおり買える保証はない。合格は仮昇格であり、
  入口 venue 固定 quote の再測（exp-021 の方式）が次の検証。
- Relay 出口 quote はソルバー見積もりであり、出口プールを特定しない。
  割れたプール自身へ売り戻す経路が選ばれれば exit_net は保守側に出る。
- coins 参照価格は市場参照であり、薄いチェーンでは参照自体が当該
  プール由来の可能性がある（自己参照で割れが小さく見える方向の誤差）。
- 対象は毎ラウンド自動発見のため、素性の薄いトークンが混ざりうる。
  片側メジャー条件と raw>5% 出口確認で緩和するが、合格候補は
  checklist v2 の前に素性確認（lead-scanner 第0関門の観点）が要る。
- 中央値窓はプロセス内状態。プロセス再起動で窓とエピソード履歴は
  リセットされる。判定時は CSV の timestamp 空白で再起動を確認すること。
- GT top pools page1 のみを見るため、page2 以降の薄いプールは対象外。
  「割れが無かった」は「top pools 範囲で無かった」と読むこと。

## 実行

- `cargo run --release`（既定 10080回 × 60秒 = 7日分。Ctrl+C で止めても CSV は残る）
- 動作確認: `ROUNDS=2 INTERVAL_SEC=5 cargo run --release`
- 記録: `data/run-<起動時刻>.csv`（1ラウンド = 対象プール行＋取得失敗行、39列）
- 調整: `THRESHOLD_PCT` / `CANDIDATE_PCT` / `EXIT_FEE_PCT` / `GAS_USD_2TX` /
  `MIN_RESERVE_USD` / `MAX_RESERVE_USD` / `MIN_VOL24_USD` / `MIN_TXNS24` /
  `MAX_TARGETS` / `NETWORKS` / `GT_INTERVAL_MS` / `RELAY_INTERVAL_MS` を
  環境変数で上書き可。閾値・フィルター系の変更は判定を無効にする
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 結果

（未開始。2026-12-20 実装、push 承認待ち。判定後にここへ数字と判定を書く）
