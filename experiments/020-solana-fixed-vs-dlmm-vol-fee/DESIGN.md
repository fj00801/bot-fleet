# 020 Solana 固定手数料 vs Meteora DLMM 変動手数料のボラ時差（型⑤）

## 背景・仮説

- Meteora DLMM の手数料は base fee ＋ variable fee で、variable fee は
  ボラティリティ（bin を跨ぐ動き）で上がり、落ち着くと遅れて減衰する。
  一方 Raydium CLMM / Orca Whirlpool の手数料はプールごとに固定の fee tier。
- 仮説: SOL 急変の最中〜直後、この手数料の上がり方・下がり方の時差と、
  固定手数料プールの価格の遅れが重なると、venue 間の実効価格差が
  両プールの手数料合計を超える窓が一時的に出る。損をするのは、急変時に
  安く売り／高く買わされる側の LP（価格が遅れたプール・手数料が
  ボラに見合っていないプール）。歪みが残る理由の候補: variable fee の
  更新・減衰の遅れ、bin step の離散性、裁定資本の到達遅れ。
- 平常時は既に否定済み: exp-001（venue 別 quote 差は見えるが）＋
  exp-005（往復では取れない、A 平均 −0.465% / B 平均 −0.185%）で
  「やらない」判定。**本実験は平常時の再測ではなく、急変窓の中だけ**を
  数える条件付き再検証。平常行は対照群として記録するが合格に数えない。
- 教訓の反映: 合格の形は quote 差でなく手数料後往復 net（2026-12-16 判定）。
  数える単位は行数でなくエピソード数。推計を含む列には `raw_spread_pct`
  を併記し、`source_type` 列を持つ（2026-12-19 panel 改善）。

## 何を測るか

- Jupiter lite quote（鍵なし）`GET https://lite-api.jup.ag/swap/v1/quote` に
  `dexes` で venue を限定し `onlyDirectRoutes=true` で、$65（約1万円）を
  両方向に連鎖往復させる（exp-005 の方式を流用）。15秒間隔。
  - A: USDC → SOL（固定: Raydium CLMM）→ USDC（Meteora DLMM）
  - B: USDC → SOL（Meteora DLMM）→ USDC（固定: Raydium CLMM）
  - 買い quote の `outAmount` をそのまま売り入力にするので、往復損益は
    プール手数料・価格影響込みの実効値。A/B の実行順はラウンドごとに
    入れ替えて順序バイアスを消す（`order` 列）。
- あわせて Meteora datapi（鍵なし）
  `GET https://dlmm.datapi.meteora.ag/pools/{amm_key}` で、実際に quote された
  DLMM プールの `dynamic_fee_pct` / `base_fee_pct` / `bin_step` / `tvl` を記録し、
  「変動手数料が実際に上がっていたか」を機構の裏取りに使う。取得失敗は
  `warn` 列に残し、往復行は捨てない（⚠️可視化、ゼロ偽装禁止）。
- API 負荷: quote 4回 ＋ datapi 1回 / 15秒 = 20 req/分。429 が返ったら
  60秒追加待機する。どちらかの方向の quote が失敗したラウンドは行ごと
  `error` として残し、片方向だけの net を判定に混ぜない。急変履歴も
  更新しない（持続・窓を水増ししない）。

| 列 | 定義 |
|---|---|
| `ref_price_usd` | 両 venue mid の平均（急変判定の参照価格） |
| `ret_60s_pct` / `ret_300s_pct` | 参照価格の 60秒／300秒リターン%（履歴不足時は空欄） |
| `is_sudden_start` / `sudden_episode_id` / `in_sudden_window` | 急変エピソードの開始／番号／窓内か（下記定義） |
| `fixed_buy_eff` / `fixed_sell_eff` / `fixed_mid` / `fixed_spread_pct` | 固定側の買い・売り実効価格（USD/SOL）、mid、実効スプレッド% |
| `dlmm_buy_eff` / `dlmm_sell_eff` / `dlmm_mid` / `dlmm_spread_pct` | DLMM 側の同上。急変で `dlmm_spread_pct` が広がるかを見る |
| `mid_gap_pct` | (dlmm_mid / fixed_mid − 1) × 100。符号付き価格乖離 |
| `raw_spread_pct` | \|mid_gap_pct\|。コスト控除前の乖離（併記義務） |
| `a_gross_pct` / `b_gross_pct` | 連鎖往復の損益%（手数料・影響込み、ガス前） |
| `best_direction` / `roundtrip_gross_pct` | 良い方の方向とその gross% |
| `gas_pct` / `roundtrip_net_pct` | ガス前提（既定 0.02%）と **判定値 = gross − gas** |
| `candidate` | `roundtrip_net_pct` ≥ +0.05%（窓内外問わず）なら1 |
| `qualified` | 急変窓内 かつ `roundtrip_net_pct` ≥ **+0.15%** なら1 |
| `is_episode` | その急変エピソードで最初の qualified 行に1（合格の数え単位） |
| `persist_5s_net_pct` | candidate 時に5秒後へ同方向を再 quote した net%（持続の記録。合格ゲートではない） |
| `dlmm_dynamic_fee_pct` ほか | datapi の変動手数料・base fee・bin step・TVL（取得失敗時は空欄＋`warn`） |
| `*_amm` | 全レグのプールアドレス（プール切替の検出用） |
| `source_type` | 全行 `pool_quote` |
| `error` / `warn` | quote 失敗／補助取得失敗・プール不一致の ⚠️ 可視化 |

## 急変の定義（事前固定）

- トリガー: \|60秒リターン\| ≥ 0.25% または \|300秒リターン\| ≥ 0.40%。
- トリガーが続く間は同じ急変エピソード。最後のトリガーから 600秒後までを
  「急変窓」とし、窓が閉じた後のトリガーが次のエピソードになる。
- 閾値は env（`SUDDEN_60S_PCT` / `SUDDEN_300S_PCT` / `SUDDEN_WINDOW_SEC`）で
  変更可能だが、**観測開始前に固定し、判定後に動かさない**。
  `ret_*` 列を残すので、別閾値での再集計は診断用にのみ可能。

## 合格の形（panel 指定＋本設計の固定）

- **qualified（急変窓内 かつ往復net ≥ +0.15%）が、異なる急変エピソードで
  5件以上**（`is_episode` 合計 ≥ 5）、観測期間 **14日**（既定
  80640回 × 15秒）。行数は数えない。平常窓のプラスは数えない。
- `source_type=pool_quote` のため、合格は「出口検証（実執行・約定可能性・
  checklist v2）へ進む」合図であり、実弾判断ではない。

## 終了条件

- 14日で **急変エピソードが10回未満なら判定不能として終了**
  （`is_sudden_start` 合計 < 10。合格扱いにしない。PC 稼働時間が短くて
  急変を取り逃した可能性は、累積稼働時間と併せて報告する）。
- 急変10回以上あって合格エピソード5件未満なら不合格として終了。
- quote の 403/429 等で測定不能が続く場合は `error` 列のエラー率を
  判定材料にする（取得失敗を「候補なし」と誤読しない）。

## コスト前提

- プール手数料・価格影響は quote に含まれるため二重に引かない。
  控除するのは往復2 swap のガス＋priority 前提 `gas_pct`（既定 0.02%、
  $65 に対して約 $0.013）のみ。実執行では priority fee / Jito tip が
  これを超えうるため、合格時は実コストで再評価する。
- 金額 $65 は資金1万円水準。金額を上げると価格影響で net は悪化しうる
  ため、合格しても同額前提の結果として扱う。

## API 実測（2026-12-20 13時台 JST、VM から curl）

SOL ≈ $59.37 の平常時スナップショット。$65 買い／1 SOL 売りの実効価格:

| venue（Jupiter `dexes`） | 買い実効 | 売り実効 | 実効スプレッド | 備考 |
|---|---:|---:|---:|---|
| Raydium CLMM（固定・採用） | 59.390 | 59.353 | 約0.061% | 買い/売りで別プールが選ばれた |
| Meteora DLMM（変動） | 59.383 | 59.364 | 約0.031% | 下記プール |
| Orca V2（固定・不採用） | 59.468 | 59.105 | 約0.612% | 最良プールでも高 fee tier |
| Raydium（AMM・不採用） | 59.485 | 59.187 | 約0.503% | 同上 |

- 固定側に Orca V2 / Raydium AMM を使うと、スプレッドだけで往復
  −0.5% 級になり +0.15% が構造的に不可能なため、固定側は
  **Raydium CLMM** を採用（`FIXED_DEX` で切替可能）。この時点の最良往復は
  gross 約 −0.042%（固定買い→DLMM売り）、net 約 −0.062% で、平常時は
  exp-005 と同じくマイナス。合格には急変時に約 +0.21% 分の歪みが要る。
- Jupiter が選んだ DLMM プール `HTvjzsfX3yU6BUodCjZ5vZkUrAxMDTrBs3CJaq43ashR`:
  bin_step 1、base_fee_pct 0.01、dynamic_fee_pct 0.000613、TVL 約 $108k、
  24h出来高 約 $4.84M（datapi 実測）。TVL が薄いため、急変時に Jupiter が
  より大きなプール（例: bin_step 4 / base 0.04% / TVL 約 $2.15M）へ
  切り替える可能性があり、その切替自体が変動手数料効果を隠しうる
  （だから `*_amm` を全レグ記録する）。
- Jupiter quote 応答に手数料額（feeAmount）は含まれていなかった。
  手数料の内訳は datapi の `dynamic_fee_pct` と実効スプレッドから読む。
- 旧 `dlmm-api.meteora.ag/pair/{address}` は 404。現行は
  `dlmm.datapi.meteora.ag/pools/{address}`（HTTP 200、鍵なし）。

## 正直な留保

- **quote ≠ 約定**。2 swap はアトミックではなく、レグ間で価格が動く。
  急変時ほどこのリスクは大きい。`persist_5s_net_pct` は持続の目安で
  あって約定保証ではない。
- venue 限定 quote であって単一プール固定ではない。Jupiter が venue 内で
  最良プールを選ぶため、「固定 vs 変動」の対比はプール切替でぼやける。
  `*_amm` の切替頻度と `warn` の不一致フラグを判定時に必ず見ること。
- datapi の `dynamic_fee_pct` の更新頻度・鮮度は未確認。quote の実効
  スプレッド（`dlmm_spread_pct`）が主証拠で、datapi は補助。
- 15秒間隔のスナップショットであり、秒未満で消える歪みは測れない
  （exp-001 の持続時間の限界と同種）。本実験が狙うのは変動手数料の
  減衰遅れのような分単位の時差であり、ミリ秒裁定ではない。
- プロセス再起動で急変履歴はリセットされ、直後約5分は急変判定不能
  （`ret_*` 空欄で判別可能）。PC の日中空白がある場合、14暦日でも
  実観測はその一部になる。急変10回未満の終了は「edge が無い」ではなく
  「判定不能」として報告すること。
- 急変窓の定義（600秒）は仮説側の置き方であり、窓の外で出た qualified
  水準の行（`candidate`）は診断材料として残るが合格には数えない。

## 結果

（未実施。2026-12-20 実装、push 承認待ち）
