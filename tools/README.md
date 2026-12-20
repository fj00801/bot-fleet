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
| max_net_pct / max_net_at_jst / max_net_key | 最大 net とその時刻・対象 |
| same_value_rate_pct / same_value_basis | 同値率とその定義（下記） |
| error_rate_pct | skipped 行を除いた実APIエラー率 |
| skipped_rate_pct | サーキットブレーカー停止行の割合 |
| runtime_h | 累積稼働時間の近似（間隔×3でギャップ頭打ち。日中空白の補正用） |
| fail_fast_deadline / fail_fast_remaining_days | Fail Fast 期限（JST）と残日数 |
| note | データなし等は ⚠️ 明示（0件と偽装しない） |

標準出力は例外のみ: 候補・合格あり、エラー率5%以上、
Fail Fast 残1日以下、データなしの機だけ表示し、
候補0件・正常機は「省略 N機」の1行にまとめる。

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
