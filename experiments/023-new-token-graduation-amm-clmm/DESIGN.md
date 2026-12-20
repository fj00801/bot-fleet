# 023 新規トークン卒業直後の AMM / CLMM 初期レンジ乖離（型①）

## 背景・仮説

- 新規トークンの「卒業」（ボンディングカーブ完了 → AMM プールへ移行）の直後は、
  ①卒業先 AMM プールの初期価格、②直後に誰かが作る CLMM 系プール
  （Raydium CLMM / Orca Whirlpool / Meteora DLMM）の初期レンジ設定、
  の2つが短時間に独立に決まる。レンジの置き間違い・片側だけの流動性・
  裁定資本の到達遅れがあると、AMM と CLMM の実効価格が一時的にずれ、
  安い venue で買って高い venue で売る出口込み往復が手数料後もプラスに
  なる窓が出る可能性がある。損をするのは、ずれたレンジに流動性を置いた
  LP と、卒業直後の高値で買わされる参加者。
- 逆の可能性も同程度にある: CLMM プール自体が卒業直後にはほとんど作られず
  （下記実測でも CLMM ルート無しが普通）、対象が成立しないまま終わる。
  その場合は Fail Fast で「対象が無い」という数字を残して終了する。
- 教訓の反映: 合格の形は quote 差でなく手数料後・出口込み往復 net
  （2026-12-16 判定）。出口 quote が返らない方向は数えない（exp-009）。
  行数でなくエピソード（distinct token）で数える。`raw_spread_pct` を併記し、
  `source_type` 列を持つ（2026-12-19 panel 改善）。本実験は
  `source_type=pool_quote` 必須で、aggregator_best / market_ref の行は作らない。

## 何を測るか

60秒間隔・48時間（既定 2880回）。1ラウンドの流れ:

1. **発見**: GeckoTerminal 無料 API（鍵なし）
   `GET api.geckoterminal.com/api/v2/networks/solana/new_pools?page=1..3` から
   卒業先 AMM プールだけを抜く。
   - dex id が `pumpswap`（Pump.fun 卒業）/ `raydium`（LaunchLab 等の移行先）/
     `meteora-damm-v2`（Meteora DBC 卒業）のいずれか。`pump-fun` 本体
     （卒業前のボンディングカーブ）は対象外。
   - 片側が SOL / USDC、もう片側が対象トークン。
   - reserve $10,000〜$2,000,000（lead-scanner の流動性下限と同水準。
     上限超は競争が厚く「初期レンジの歪み」の対象から外す）。
   - プール年齢 120分以内（「卒業直後」の定義。`MAX_AGE_MIN`）。
   - 直近1時間の取引（buys+sells）10件以上。
   - 発見したトークンは watchlist に入り、年齢120分を超えたら外れる。
     CLMM プールは卒業より遅れて作られることがあるため、発見時点で
     CLMM が無くても追跡を続け、毎ラウンド再 quote する。
2. **素性フィルター（第0関門）**: 下記。除外トークンは測定せず
   `status=excluded_security` 行だけ残す。
3. **測定**: 素性通過トークンのうち最大5件/ラウンド（未測定・久しく
   測っていない順、同点は reserve 順）を Jupiter lite quote（鍵なし、
   `dexes` 指定＋`onlyDirectRoutes=true`）で両方向に連鎖往復させる。
   - A: AMM 買い → CLMM 売り（AMM = Pump.fun Amm / Raydium / Raydium CP /
     Meteora DAMM v2）
   - B: CLMM 買い → AMM 売り（CLMM = Raydium CLMM / Orca V2 / Meteora DLMM）
   - 開始額は SOL 建てプール 1 SOL、USDC 建てプール $65（約1万円水準）。
     買い quote の `outAmount` をそのまま売り入力にするので、往復損益は
     プール手数料・価格影響込みの出口込み実効値。A/B の実行順は
     ラウンド奇偶で入れ替えて順序バイアスを消す。
   - **pool_quote 検証**: 両レグとも routePlan 1件・`label` が想定 venue 群・
     `ammKey` 非空でなければその方向を無効化し error に数える。
     さらに AMM レグの `ammKey` が発見した卒業プールと一致しない行は
     `amm_match_graduation=0` として合格に数えない（卒業プールそのものの
     乖離でなければ仮説の検証にならないため）。
   - CLMM ルートが無い（`NO_ROUTES_FOUND`）のは error ではなく
     「CLMM 未出現・片側レンジ」という観測結果（`status=no_clmm_route`）。
     片方向だけ成立した行は `one_sided` として、その方向の出口込み net は
     判定対象にする（片側レンジこそ初期レンジ歪みの形でありうるため）。
     ただし両方向成立しないと mid が作れず `raw_spread_pct` は空欄＋warn。
   - 合格水準（net ≥ +0.60%）の行は30秒後に同方向を再 quote し
     `persist_30s_net_pct` に記録する（持続の記録。合格ゲートではない）。

| 列 | 定義 |
|---|---|
| `status` | `discovered` / `excluded_security` / `ok` / `one_sided` / `no_clmm_route` / `no_amm_route` / `error` |
| `pool_age_min` / `reserve_usd` / `txns_h1` | 卒業プールの年齢・流動性・直近1h取引数（発見 API の値） |
| `security_status` / `security_reasons` | 素性判定と除外・警告理由（⚠️不明も明記） |
| `amm_buy_eff` / `amm_sell_eff` / `amm_mid` | AMM 実効価格と mid（quote資産 / token raw×1e-6 尺度。decimals 不明のため尺度は任意だが比は正しい） |
| `clmm_buy_eff` / `clmm_sell_eff` / `clmm_mid` | CLMM 側の同上 |
| `mid_gap_pct` / `raw_spread_pct` | (clmm_mid/amm_mid−1)×100 とその絶対値。コスト控除前の乖離（併記義務） |
| `a_gross_pct` / `b_gross_pct` | 両方向の連鎖往復損益%（手数料・影響込み、ガス前） |
| `best_direction` / `roundtrip_gross_pct` | 良い方の方向とその gross% |
| `gas_pct` / `roundtrip_net_pct` | ガス前提（既定 0.10%）と **判定値 = gross − gas** |
| `candidate` | net ≥ +0.30%（診断用。合格ではない） |
| `qualified` | net ≥ **+0.60%** かつ `amm_match_graduation=1` かつ CLMM ルート成立 かつ年齢120分以内 |
| `is_episode` | そのトークンで最初の qualified 行に1（合格の数え単位。1トークン最大1件） |
| `persist_30s_net_pct` | qualified 時に30秒後へ同方向を再 quote した net% |
| `*_label` / `*_pool` | 全レグの venue label とプールアドレス（pool_quote の証跡） |
| `quote_calls` / `quote_errors` | その行の quote 試行数と失敗数（NO_ROUTES は失敗に数えない） |
| `source_type` | 全行 `pool_quote` |
| `error` / `warn` | quote 失敗／no-route・プール不一致等の ⚠️ 可視化 |

API 負荷: 発見3回＋測定最大5件×4 quote＋新規 GoPlus 最大10件 / 60秒。
429 が返ったら60秒追加待機する。

## 素性フィルター（lead-scanner 第0関門の考え方）

lead-scanner（2026-12-16 追加、2026-12-17 強化）の「素性不良候補を人手
チェック前に機械的に足切りする。取得失敗・欠落は ⚠️不明として明示し、
不明が重なったら参考ログへ落とす」を本実験にも適用する。卒業直後は
rug・honeypot・なりすましの巣でもあるため、乖離が大きく見える行ほど
素性を疑う。

- 取得: GoPlus Security API（鍵なし）`solana/token_security` を
  トークンごとに1回（失敗時1回再試行）。取得失敗は全項目不明として除外。
- Solana には EVM の `is_honeypot` / `cannot_sell_all` / `sell_tax` が無い。
  相当物として次を**除外**に置く:
  - `non_transferable=1`（譲渡不可＝出口が塞がれている、honeypot 相当）
  - transfer hook / transfer fee の存在（Token-2022。出口で追加徴収・
    転送停止がありうるが quote に反映される保証がない）
  - mint 権限と freeze 権限の**両方**が残存（発行＋凍結が同時に可能）
  - major symbol（SOL/USDC/USDT/BTC/ETH 等）のなりすまし（mint 不一致）
  - ⚠️不明項目3件以上（譲渡可否 / mint権限 / freeze権限 / LPバーン率 /
    保有分布のうち3つ。lead-scanner の 2026-12-17 ルール）
- **警告止まり**（除外しない）: mint・freeze の片方だけ残存、
  LPバーン率10%未満、上位10保有50%超（Solana はプール口座を判別できず
  生値のため。lead-scanner と同じ扱い）。
- 最終的な売り可否は測定そのもので確認する: 売り quote が返らない方向は
  net を作れず合格に数えない。つまり「出口込み往復が quote 上成立した」
  ことが honeypot 実地チェックを兼ねる。ただし quote ≠ 約定（留保参照）。

## 合格の形（事前固定。途中で緩めない）

- **出口込み往復net（`roundtrip_net_pct`）≥ +0.60% が 2エピソード/日**、
  期間 **48時間**。すなわち48時間で `is_episode` 合計 **4件以上**
  （異なるトークン。同一トークンの再光は数えない）。
- **error 率 < 5%**: NO_ROUTES を除く quote 失敗 / quote 試行総数。
  発見 API（GeckoTerminal）の error 数も併せて報告する。
- **pool_quote 必須**: 全レグ direct route・label 検証・ammKey 記録済み、
  かつ AMM レグが卒業プール一致の行だけを qualified とする。
- 合格しても実弾判断ではない。出口検証（実執行・約定可能性・
  checklist v2、特に素性と出口流動性）へ進む合図にすぎない。

## 終了条件（Fail Fast）

- **24時間時点で、CLMM ルートが成立した distinct token（対象）が0件**、
  **または観測した往復net の最大値 < +0.15%** なら、その時点で終了する
  （コードが自動で打ち切り、理由を出力する）。
- 48時間完走して合格エピソード4件未満、または error 率5%以上なら不合格
  として終了。数字（対象件数・best net・error 率・素性除外件数）を残す。
- 発見 API の 403/429 等で測定不能が続く場合は error 率と発見 error 数を
  判定材料にする（取得失敗を「対象なし」と誤読しない）。

## コスト前提

- プール手数料・価格影響は quote の `outAmount` に含まれるため二重に引かない。
  控除するのは往復2 swap のガス＋priority 前提 `gas_pct`（既定 0.10%。
  卒業直後の混雑では priority fee が膨らむため exp-020 の 0.02% より厚く置く）。
- 開始額 1 SOL / $65 は資金1万円水準。金額を上げると薄い CLMM レンジでは
  価格影響で net が急速に悪化しうるため、合格しても同額前提の結果として扱う。
- 2 swap はアトミックではなく、レグ間の価格変動・MEV・着地失敗は含まない。

## API 実測（2026-12-20 14時台 JST、VM から）

| 項目 | 実測 |
|---|---|
| GeckoTerminal new_pools（solana、page1〜10、重複含む200件） | pump-fun 168 / pumpswap 12 / meteora-dbc 11 / meteora-damm-v2 8 / raydium 1。卒業先 AMM は全体の約1割で、ページは数分で流れる |
| 卒業直後の例 | NOSAAS / SOL、pumpswap プール `q7TU7mnp9X29oY5e52vZtTgj7tfqvguM66aaiV3ygQ6`、reserve 約$16,174。Jupiter AMM quote（0.1 SOL）は同プールが ammKey として返り一致確認。CLMM quote は `NO_ROUTES_FOUND`（卒業直後に CLMM が無い典型） |
| Jupiter dexes ラベル | `program-id-to-label` で Pump.fun Amm / Raydium / Raydium CP / Meteora DAMM v2 / Raydium CLMM / Orca V2 / Meteora DLMM を確認。SOL→USDC 1 SOL の direct quote が各 venue 群で成立（CLMM 約59.29 USDC） |
| GoPlus（卒業直後トークン） | mintable/freezable/non_transferable は判明（いずれも0）、dex（LPバーン）・holders は未収録で ⚠️不明2件。この形が「不明3件未満で通過」の基準になる |

## 正直な留保

- **CLMM がそもそも現れない可能性が高い**。卒業直後に CLMM プールを作る
  インセンティブは薄く、実測でも卒業直後は NO_ROUTES が普通だった。
  対象0で Fail Fast 終了になる確率を織り込んだ設計であり、それ自体が
  「この型は対象頻度が足りない」という判定材料になる。
- **quote ≠ 約定**。卒業直後は価格が秒単位で動き、2 swap のレグ間で
  乖離が消える／逆転する。`persist_30s_net_pct` は持続の目安であって
  約定保証ではない。薄いレンジでは表示 quote の裏に実流動性が
  ほとんど無いこともある（レンジ端で quote だけ通る）。
- 発見は GeckoTerminal のインデックス速度に依存する。new_pools は
  pump-fun の新規発行で数分で流れるため、60秒間隔×3ページでも
  卒業プールを取り逃がすことがある（取り逃がしは「対象なし」と区別
  できない。発見件数と併せて報告すること）。
- venue 群 quote であって単一プール固定ではない。CLMM 側は Jupiter が
  群内で最良プールを選ぶため、「初期レンジの歪み」はプール切替でぼやける。
  `*_pool` の切替と `amm_match_graduation` を判定時に必ず見ること。
- 素性フィルターは GoPlus の収録速度に依存する。卒業直後は LPバーン・
  保有分布が未収録で ⚠️不明2件が常態のため、不明3件ルールの余裕は
  実質1項目しかない。良い候補を落とす／悪い候補を通す両方向の誤りが残る。
- プロセス再起動で watchlist・集計はリセットされる。48時間は
  「連続稼働48時間」が前提で、PC の日中空白がある場合は暦日とずれる。
  経過時間と累積稼働を併記して判定すること。

## 結果

（未実施。2026-12-20 実装、push 承認待ち）
