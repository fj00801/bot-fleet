# lead-scanner（ネタ流入の自動供給源）

crypto-idea-panel の運用改善相談（2026-12-10）で選ばれた「改善1点」の実装。
GeckoTerminal 無料 API で solana / base / arbitrum の新規プールを1日1回巡回し、
フィルター（流動性 $10k〜$500k / 年齢7日以内 / 24h取引50件以上）を通った候補を
`digests/YYYY-MM-DD.md` に回転率順の表で出す。土曜バッチで候補を選ぶ材料にする。

- 合格の形：4週間で「パネルに諮る価値のある候補」が週1件以上出ること。出なければフィルターか経路を見直す
- 注意：新規プールは詐欺・rug の巣でもある。ダイジェストは「見る価値」までで、素性チェックなしに実験化しない
- 実行：`cargo run`（DIGEST_DATE=YYYY-MM-DD で日付指定可）。Actions では1日1回
- 読み取り専用・dry-run。鍵・ウォレット・発注コードなし

## 探索軸拡張：型②④（2026-12-19 panel 手動拡張）

2026-12-11〜16 の通過27件が全て型①（新規ローンチ）で型②③④を拾えなかったため、
ダイジェスト末尾に2セクションを追加した。`LEAD_AXES=0` で止められる。
`AXES_ONLY=1` は型①を止めて軸だけ回す（動作確認用）。

### 型② インセンティブ乖離（DefiLlama Yields 報酬APY急変）

`yields.llama.fi/pools`（鍵なし、全プール一括）から、報酬APYが主役で
1日に大きく動いたプールを拾う。急上昇はインセンティブ開始直後、
急低下はインセンティブ終了・退出圧力の候補。

| フィルター | 閾値 |
|---|---|
| TVL | $100k以上 |
| 報酬APY（apyReward） | 5%以上 |
| APY | 1000%以下（突出値はデータ異常が多い） |
| outlier | 除外 |
| \|APY変化1日（apyPct1D）\| | 10pp以上（pp = パーセントポイント差、chart 実測で確認） |

2026-12-19 実測：全15,514プール中通過10件（例：Solana reflect-tranches PRIME
報酬67.7%・1日+61.9pp、Avalanche blackhole-clmm USDT-USDC 報酬8.6%・1日−38.2pp）。

### 型④ ブリッジ遅延（新興L2 TVL急変 + Relay 出金非対称）

監視リスト7チェーン（Abstract / Ink / Monad / Plasma / Soneium / Katana / Unichain。
panel が新チェーンを挙げたら `BRIDGE_WATCHLIST` へ手動追加）について、
DefiLlama `historicalChainTvl` の TVL 1日/7日変化と、Base⇔新興 $65 の
Relay 見積もり raw%（入金・出金・非対称・出金fill秒）を並べる。

| 候補判定 | 閾値 |
|---|---|
| \|TVL1日変化\| | 10%以上 |
| \|TVL7日変化\| | 20%以上 |
| 出金raw（新興→Base） | −0.25%以下（exp-012 候補帯と同じ） |
| 非対称（入金raw − 出金raw） | 0.20pp以上 |

留保・設計上の注意：

- 公式ブリッジの出金遅延そのもの（challenge period 等）は未測定。
  見積もり目減りと fill 時間が代理指標。DefiLlama bridges API は
  2026-12-19 実測で 503（Site not available）のためブリッジ出来高は使っていない
- Abstract は Relay 未対応（/chains に無い）ため見積もりは ⚠️未測定と明示し、
  TVL急変だけを見る。Soneium は USDC.e（bridged）、Katana は Vault Bridge USDC
- TVL直近7点が完全一致したら ⚠️TVL停滞（更新遅れ）と明示し、変化0%と誤読させない
- Relay 429 対策：呼び出し間隔10秒＋429時は20秒待って1回再試行。
  それでも失敗したら ⚠️ として残す（ゼロ・空欄で偽装しない）
- 取得失敗はセクション/行ごとに ⚠️取得失敗と明示する。「候補なし（取得成功で0件）」とは区別する

## lead inflow JSON（2026-12-19 panel 提案）

ダイジェスト生成時に、型② Yields差分・型④ TVL差分・RSS見出しを
`returns/inbox/YYYY-MM-DD.jsonl` へ1行（1実行=1 JSON）自動追記する。
panel へ渡す材料を機械可読にするためのもので、ダイジェスト（.md）と併記される。

| 項目 | 内容 |
|---|---|
| 出力先 | 既定 `returns/inbox/`（実行ディレクトリ相対）。`LEAD_INBOX_DIR` で変更可（PC実行時に ai-context-pack の `returns/inbox` を直接指せる）。`LEAD_INBOX=0` で止める |
| レコード | `schema_version` / `date` / `generated_at_unix` / `digest_path` / `candidate_total`（型②+型④）/ `missing_reason` / `warnings` / `type2_yields` / `type4_bridge_tvl` / `rss` |
| 型② | `status`（ok/error/disabled）/ `total_pools` / `candidate_count` / `candidates`（上位10件、TVL・APY内訳・変化pp） |
| 型④ | `status`（ok/partial/disabled）/ `candidate_count` / `warning_row_count` / `rows`（全監視チェーンのTVL差分・見積もりraw・候補理由・⚠️notes） |
| RSS | 検証済み12フィード（note 10 / Zenn 2、rss_watch.py と同じ一覧）から各3件の見出し（author/platform/title/link/published）。`LEAD_RSS=0` で止める。重複は `link` で除去する前提 |
| 候補0件 | `missing_reason` に固定1行で欠損理由を残す（例：`候補0件: 型②通過0件（取得成功） / 型④候補0件（一部⚠️あり） / RSS見出し5件`）。取得失敗は⚠️付きで「判定不能」と区別し、0件を「新着なし」と読ませない |
| 追記 | 同日再実行は行が増える（履歴として残す）。追記失敗はダイジェスト本文と標準エラーに⚠️明示 |

注意：VM の reqwest からは外部API・RSSへ到達できず全件⚠️になる（curl では note/Zenn とも200確認済み、2026-12-19）。PC/Actions の初回実行で実値確認が必要。

## 第0関門：素性フィルター（2026-12-16 panel 改善提案）

SUPERIOR / DELA のような素性不良候補を人手チェック前に機械的に足切りするため、
回転率上位10件/ネットワークについて GoPlus Security API（鍵なし）で検査トークン
（通常 base、base がメジャー銘柄なら quote）の素性を自動付記する。

付記項目：

- EVM（base / arbitrum）：LPロック率・EOA未ロック保有率 / contract検証（is_open_source）/
  honeypot・全量売却不可・売却税 / 上位10 EOA保有率（コントラクト・タグ付き・バーン先を除く）
- Solana：LPバーン率（dex の burn_percent 最大値）/ mint・freeze権限 / 譲渡不可 / 上位10保有率（生値）

除外（「除外（参考ログのみ）」に分類）条件：

| 条件 | 閾値 |
|---|---|
| honeypot 判定 | あり |
| 全量売却不可（cannot_sell_all）/ 譲渡不可（non_transferable） | あり |
| 売却税 | 50%以上（実質売却不可） |
| LPロック率 | 10%未満 かつ EOA未ロック保有10%以上（流動性引出可能） |
| 上位10 EOA保有率 | 50%超（EVMのみ。Solana はプール口座を判別できないため警告止まり） |
| ⚠️不明項目 | 3件以上（2026-12-17追加。下記） |

⚠️不明項目の数え方（2026-12-17、初回ダイジェストの穴ふさぎ）：
EVM は honeypot判定 / 売却税 / LPロック / contract検証 / 保有分布 の5項目、
Solana は LPバーン率 / mint権限 / freeze権限 / 保有分布 の4項目のうち、
取得できなかった（フィールド欠落・空）ものを数える。3件以上で「除外（参考ログのみ）」へ落とし、
理由文に不明項目を列挙する。素性取得そのものが失敗した場合も全項目不明として同じ扱い。
例：2026-12-17 base Christmas（売却税・LPロック・保有分布が不明＝3件）は参考ログ落ち、
solana GIB（LPバーン率不明1件＋上位10保有100%警告）は候補のまま。
留保：GoPlus の情報が遅れて付く新規プールでは良い候補まで落とす可能性があるが、
参考ログには残るので後から拾い直せる。

警告（候補には残す）：LPロック率50%未満 / contract未検証 / 売却税10%超 /
上位10保有30%超 / Solana の mint・freeze権限・LPバーン率低下など。

設計上の注意：

- UniV3 の LP NFT をコントラクトが保有するケースは GoPlus 上 `is_locked=0` で出るため、
  「ロック率が低い」だけでは除外せず、EOA が未ロックで握っているかで分ける
  （SUPERIOR 型＝creator EOA が LP 99.9% 保有は除外、コントラクト保有は警告）
- GoPlus のフィールドは欠けることがある（`is_honeypot` なし、`sell_tax: ""`、
  `lp_holders` なし等）。欠落・取得失敗は ⚠️不明 / ⚠️取得失敗 と明示し、
  空欄で「問題なし」に見せない。取得は最大3回再試行する
- GoPlus の percent は割合（0〜1）と %表記が混在するため正規化している
- 一括クエリは鍵なしでは1件しか返らない（実測）ため候補ごとに1リクエスト
- テストケース：SUPERIOR（LP 0%ロック・creator 99.9%・未検証）と
  DELA（1ウォレットで流動性100%引出可能・上位5で90%保有）は除外条件に該当する想定。
  実測例では Arbitrum 新規の ULYS（LP 99.999% EOA未ロック・上位EOA 86%）が除外、
  UPDOGE（honeypot判定）が除外になることを確認済み（2026-12-16）
- 閾値は初期値。panel が「素性不良で見送り」と判定した特徴量はここへ書き戻して育てる
  （Negative Filter の自動更新、panel 改善提案）
