# tools — 自動サマリ

2026-12-19 panel 提案「自動サマリ＋例外のみ表示」の実装。
帰宅後・朝に1回回すと、全実験の集計 `summary.csv` と、
例外機だけのダイジェストが出る。判定はしない（集計だけ。
合格ラインは各実験の DESIGN.md が正）。

## 使い方

```bash
cd ~/programing/rust-workspace/bot-fleet
python3 tools/summary.py          # summary.csv 生成 + 例外だけ表示
python3 tools/summary.py --all    # 正常機も含め全表示
python3 tools/test_summary.py     # テスト
```

前提: 各実験の CSV が `experiments/*/data/*.csv` にあること
（PC で測定中ならそのまま、集計前に CSV を commit/push する運用でも可）。

## 出力

`summary.csv`（bot-fleet ルート、全実験1行ずつ）:

| 列 | 内容 |
|---|---|
| candidate_count / qualified_count | 合格候補数・合格数（定義は実験ごと、下表） |
| episode_count | `is_episode` 列がある実験（015）のエピソード数 |
| candidate/qualified_exec_conditioned_count・_unconditioned_count | 約定条件付け分離（下記） |
| qualified_exec_basis | 合格行の約定条件の根拠内訳（例 `exec_book:1;market_ref:1`） |
| promotion_candidate_count | 昇格候補行数＝約定条件付け合格 − EXIT_CHECK_REQUIRED |
| max_net_exec_conditioned_pct / max_net_unconditioned_pct | 最大netの条件付け／条件なし分離 |
| max_net_pct / max_net_at_jst / max_net_key | 最大 net とその時刻・対象 |
| apparent_edge_sum / capturable_edge_sum / capturable_ratio_pct | 板合計（見えた分）vs 取得可能分と比率（下記） |
| edge_sum_unit / edge_sum_basis | 金額の単位（USD/JPY）と計算根拠。根拠なしは空欄＋理由 |
| board_liquidity_usd_at_max_net / liquidity_basis / notional_vs_liquidity_pct | 最大net行の流動性代理値（reserve/liquidity/tvl等）と想定金額の比 |
| raw_spread_gt5_count / raw_spread_max_abs_pct / exit_check_required / exit_check_detail | \|raw_spread\|>5% の異常値件数・最大・フラグ・対象 |
| qualified_exit_check_count | 合格行のうち EXIT_CHECK_REQUIRED の行数 |
| same_value_rate_pct / same_value_basis | 同値率とその定義（下記） |
| error_rate_pct | skipped 行を除いた実APIエラー率 |
| skipped_rate_pct | サーキットブレーカー停止行の割合 |
| runtime_h | 累積稼働時間の近似（間隔×3でギャップ頭打ち。日中空白の補正用） |
| fail_fast_deadline / fail_fast_remaining_days | Fail Fast 期限（JST）と残日数 |
| last_row_age_h / exception_reasons | 最終行の経過時間と例外理由タグ（下記） |
| note | データなし等は ⚠️ 明示（0件と偽装しない） |

標準出力は例外のみ（2026-12-20 見直し、理由タグ制）:
`FAILFAST_REACHED`（期限到達）/ `FAILFAST_NEAR`（残1日）/
`PROMOTION_CANDIDATE`（約定条件付け合格あり）/
`PROVISIONAL_QUALIFIED`（条件なし合格のみ＝仮昇格・要再測）/
`EXIT_CHECK_REQUIRED`（|raw_spread|>5%）/
`SILENT_STOP`（最終行が閾値 max(6時間, 間隔×20) より古い＝無言停止疑い）/
`ERROR_RATE_HIGH`（エラー率5%以上）/ `NO_DATA`。
候補のみ（合格なし）は原則省略する。ただし合格ルール未定義の実験
（004 等）は `CANDIDATE_NO_QUALIFIED_RULE` として残す。
例外なしの機は「省略 N機」の1行にまとめる。

### 約定条件付け分離（2026-12-20）

行ごとに「約定条件付け」かを判定し、候補・合格・最大netを分ける:

- `source_type` が `exec_book` / `pool_quote` → 条件付け。
  `aggregator_best` / `market_ref` / 混在（`pool_quote+market_ref` 等、
  弱い側に倒す）→ 条件なし（仮昇格・要再測）。
- `source_type` が無い実験は、出口・両レグ・持続再測の列
  （`roundtrip_exec_net_pct` / `exec_*_pct` / `net_exec_pct` /
  `back_usdc`・`back_weth` / `persist_*_net_pct`）に値がある行だけ
  条件付け。根拠は `qualified_exec_basis` に残るので、
  persist 再測と出口実測を混ぜて読まないこと。

### 板合計 vs 取得可能分（2026-12-20）

- `apparent_edge_sum`（板合計＝見えた分）: 候補行の
  max(net,0)% × 想定金額の合計。異常値行も含む上限値で、
  同一エピソードの行重複を含む（エピソード列が全実験に無いため）。
- `capturable_edge_sum`（取得可能分）: うち約定条件付け合格行のみ、
  かつ EXIT_CHECK_REQUIRED を除いた合計。
- `capturable_ratio_pct`: 見えた分のうち取れる分の割合
  （aobathree の「板利益合計の約1/24しか取れない」の自前版）。
- 想定金額は `amount_in_usd` / `start_usdc` / `trade_usd` 列、
  無ければ CONFIG `notional_usd`（DESIGN に $65 明記のある
  004/007/008/009/011/015/016 のみ）。exp-002 は `net_jpy_10k`（円）。
  根拠が無い実験（018/019/023/024/025 等）は空欄で推計しない。

### raw_spread 異常値（2026-12-20）

`|raw_spread_pct| > 5%`（列が無い実験は `raw_gap_pct`）の行は
`EXIT_CHECK_REQUIRED`。出口未確認の異常値で昇格・取得可能分を
水増ししないよう、両者から除外し、件数と最大行を例外表示に出す。
出口確認が済むまでは判定材料にしない。

### DESIGN 注記: 列追加の提案（既存CSVで足りない分）

現CSV列では近似・代理にとどまるため、次に各実験へ列を足すときの提案。
集計側は列が増えたら優先して読む（未実装分は下記のとおり）:

| 提案列 | 目的 | 現状の代理 |
|---|---|---|
| `notional_usd`（全実験統一） | 板合計・取得可能分の金額根拠 | 金額列／CONFIG $65 前提。018/019/023/024/025 は空欄 |
| `book_depth_usd_1pct` / `fillable_usd` / `fill_ratio_pct` | 板合計（深度）と取得可能分の真値 | reserve/liquidity/tvl 代理＋想定金額比のみ |
| `exec_condition`（`depth_ok`/`persist_ok`/`exit_measured` の明示） | 約定条件付けの推定排除 | source_type＋出口/持続列からの推定 |
| `exit_checked` / `exit_net_pct` | EXIT_CHECK_REQUIRED の解消記録 | フラグのみ。解消しても集計に反映できない |
| `episode_id`（全実験） | 板合計・合格行数の二重計上防止 | 一部実験のみ（is_episode 等）。行数上限のまま |
| `heartbeat_ts` / 終了理由列 | 無言停止と正常終了の区別 | 最終行の古さからの疑い判定のみ |

## 定義（実験ごと）

| 実験 | net 列（優先順） | 候補 | 合格 | Fail Fast 起算 |
|---|---|---|---|---|
| 002 | net_gap_pct_10k | net>0 | persist_10s>0 | 2026-12-16 +14日 |
| 004 | nvdax/bp_rt65_net_pct | \|issuer_gap\|>0.5% | — | 2026-12-19 +14日（2週末） |
| 007 | roundtrip_exec → exec → net | net≥0.30% | qualified 列 | 2026-12-19 +2日（48h再測定） |
| 008 | price_spread_net_pct | above_threshold 列 | 同左 | 2026-12-19 +3日（72h） |
| 010 | roundtrip_best_net_pct | above_candidate 列 | qualified_persist 列 | 2026-12-18 +14日 |
| 011 | net_discount_pct | qualified 列 | 同左 | 2026-12-19 +7日（7日時点チェック） |
| 012 | roundtrip_best_net_pct | above_candidate 列 | qualified_persist 列 | 2026-12-19 +14日 |
| 013 | net_pct | qualified 列 | 同左 | 2026-12-19 +7日（7日時点チェック） |
| 014 | roundtrip_best_net_pct | above_candidate 列 | qualified_persist 列 | 2026-12-19 +14日 |
| 015 | roundtrip_net_pct | candidate_net 列 | qualified 列 | 2026-12-19 +14日（2週末） |

判定済み（001/003/005/006/009）は status=ended で記録だけ残し、
例外表示には出さない。

同値率の定義は2種類で、`same_value_basis` 列に明記する:

- persist 列がある実験（007）: `persist_60s_net_pct` が初回 `net_pct` と
  完全一致（小数4桁）した割合。従来の夜間集計と同じ定義。
- それ以外: 同一対象の連続行で net 値が完全一致した割合
  （stale quote 疑いの代理指標）。

## 留保・運用

- 新実験を追加したら `tools/summary.py` の `CONFIG` に1行足す
  （足し忘れても `*_net*_pct` 列を自動検出して最大net等は出るが、
  候補数・期限は空欄になる）。
- panel 判定で期限が変わったら `CONFIG` の start/days を更新する。
  合格ライン自体はこのスクリプトでは持たない（DESIGN.md が正）。
- 旧CSVに新列が無い行は、net 列のフォールバックで拾う。
  列ずれ等の壊れた行は malformed_rows に数えて落とさない。
- Python 3 標準ライブラリのみ。鍵・ネットワーク不要。

---

# tools — フリート一括起動（fleet.sh）

測定中10機（002/004/007/008/010/011/012/013/014/015）を
Cursor のターミナル10個ではなく、バックグラウンドプロセスとして回す。
Cursor を閉じても・アプデで再起動しても測定は止まらず、
復旧は1コマンドで済む。tmux 等の外部ツールは不要（bash のみ）。

## 使い方

```bash
cd ~/programing/rust-workspace/bot-fleet
tools/fleet.sh start            # 全10機をビルドして一括起動
tools/fleet.sh status           # 状態一覧（最終ログ行付き）
tools/fleet.sh logs 007         # exp-007 のログ末尾30行（-f で追尾）
tools/fleet.sh stop             # 全機停止（SIGINT→SIGTERM）
tools/fleet.sh restart 011      # 1機だけ再起動（コード更新時）
tools/fleet.sh start --no-build # ビルド省略で起動（速い）
```

番号は `7` のような短縮も可。未指定なら全機が対象。

## 仕組み・留保

- 各機は `experiments/<dir>/` で `target/release/<binary>` を
  `nohup` 起動する（`cargo run` 経由でないのでビルドロック競合なし）。
  CSV は従来どおり各実験の `data/` に出る。起動のたびに新しい CSV。
- ログは `.fleet/log/exp-XXX.log`、PID は `.fleet/pid/exp-XXX.pid`。
  `.fleet/` は git 管理外（自己除外の .gitignore を自動生成）。
  ログは追記され続けるので、たまに消してよい。
- 起動済みの機はスキップする（二重起動防止）。Cursor ターミナルで
  手動起動中の機も検出してスキップするので、移行時は先に
  ターミナル側を Ctrl+C で止めてから `start` すること。
- exp-004 の金曜終値は `.fleet/env` に書いておくと毎回読まれる
  （週ごとに更新）: `echo 'FRIDAY_CLOSE_USD=141.22' > .fleet/env`
- 停止は Ctrl+C 相当の SIGINT。CSV はラウンドごとに flush される
  ので安全。止まらない機は SIGTERM、それでも駄目なら `--force`。
- 既定ラウンド数で自然終了する機（002: 約5時間、004: 48時間、
  007: 24時間等）は、終わったら `status` で「停止」と出る。
  再開は `tools/fleet.sh start 002` のように個別に。
- 新実験を足したら `tools/fleet.sh` の `FLEET` 表に1行追加する。
- PC 自体の再起動・シャットダウンでは止まる（VPS 化までの割り切り）。

---

# tools — 異常通知（alert.py）

測定中の異常だけを出す最小構成。正常機は表示しない（例外のみ表示）。

## 使い方

```bash
cd ~/programing/rust-workspace/bot-fleet
python3 tools/alert.py              # 異常機だけ表示（異常ありで終了コード1）
python3 tools/alert.py --window-min 180   # エラー率/raw_spread の窓を広げる
python3 tools/test_alert.py         # テスト
tools/fleet.sh status && python3 tools/alert.py   # 状態一覧とセットで
```

## 検知条件（既定）

| 条件 | 定義 |
|---|---|
| 更新なし | 最終 timestamp から30分以上（`--stale-min`）。CSVなし・有効行なしも ⚠️ |
| エラー率 | 直近60分（`--window-min`）の実APIエラー率10%以上（`--error-rate-pct`）。`skipped:` 行は分母から除外（summary.py と同定義） |
| raw_spread | 直近60分に `raw_spread_pct`（または `raw_spread`）が +5%超（`--raw-spread-pct`、符号付き。負側は対象外） |

- 対象は `tools/fleet.sh` の FLEET 表の機（測定中19機）。
  exp-017 のようなゲート未通過機・判定済み機は出さない。
  `--all` で全実験が対象になる。
- エラー率・raw_spread を直近窓で見るのは、古い異常が毎回
  再通知され続けないようにするため。朝の集計で全期間を見たい場合は
  `summary.py` の error_rate_pct / 最大net を使う。
- 終了コードは異常あり=1・なし=0。cron 等から通知に連携できる。
  判定はしない（異常の可視化だけ。合格ラインは各 DESIGN.md が正）。
- Python 3 標準ライブラリのみ。鍵・ネットワーク不要。
