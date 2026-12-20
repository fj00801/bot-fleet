#!/usr/bin/env python3
"""bot-fleet 自動サマリ生成（2026-12-19 panel 提案）。

各実験の data/*.csv を集計して summary.csv を作る。
列: 合格候補数・最大net・同値率・エラー率・Fail Fast残日数 ほか。

使い方:
    python3 tools/summary.py            # summary.csv 生成 + 例外だけ表示
    python3 tools/summary.py --all      # 全機表示
    python3 tools/summary.py --out /path/to/summary.csv

方針:
- summary.csv には全実験を1行ずつ残す（記録が資産）。
- 標準出力は「例外のみ表示」: 候補0件・エラー率5%未満・期限に余裕のある
  正常機は省略し、省略台数だけ1行で示す（panel 提案）。
- 「候補なし（取得成功で0件）」と「データなし／取得失敗」を区別する。
  データが無い機は ⚠️ として例外表示に残す（ゼロ偽装禁止）。
- 同値率: exp-007 は persist_60s が初回 net と完全一致した割合
  （従来の集計定義）。persist 列が無い実験は、同一対象の連続行で
  net 値が完全一致した割合（stale 疑いの代理指標）。定義は
  same_value_basis 列に明記する。
- エラー率: skipped（サーキットブレーカーの意図的停止）行を除いた
  実APIエラー率。skipped 率は別列。
- Fail Fast 残日数: 設定の開始日（JST）+ 観測日数 - 今日（JST）。
  開始日未設定の実験は CSV 最古 timestamp の日付から数える。
  あわせて累積稼働時間の近似（runtime_h、ラウンド間隔の3倍で
  ギャップを頭打ちした合計）を併記する（panel: 日中空白の補正）。
- 判定はしない。集計だけ。合格ラインは各 DESIGN.md が正。
- 候補・合格は「行数」。エピソード数・銘柄数・1日あたり回数とは別物で、
  行数をそのまま合格回数と読まない（exp-008 の合格499行のような水増し防止）。
  日別内訳は qualified_by_jst_day、exp-007 の両レグ実測分は
  qualified_with_roundtrip_exec に分けて出す（旧版 qualified と混ぜない）。
"""

from __future__ import annotations

import argparse
import csv
import sys
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta, timezone
from pathlib import Path

JST = timezone(timedelta(hours=9))

# 実験ごとの集計設定。net_cols は優先順（行ごとに最初に値がある列を使う。
# 旧CSVに新列が無い場合のフォールバック）。
# candidate: ("col", 列名) = その列が1の行数 / ("net>=", 閾値) / ("abs>=", 閾値)
# qualified: 同上、無ければ candidate と同じ扱いで空欄
# start: Fail Fast 起算日（JST）。days: 観測日数。ended: 判定済み
CONFIG: dict[str, dict] = {
    "001": dict(net_cols=["spread_pct"], candidate=("net>=", 0.05),
                key_cols=["best_venue"], interval_sec=30, ended=True),
    "002": dict(net_cols=["net_gap_pct_10k"], candidate=("net>", 0.0),
                qualified=("col>", "persist_10s_net_pct", 0.0),
                key_cols=["direction"], interval_sec=5,
                start="2026-12-16", days=14),
    "003": dict(net_cols=["relay_advantage_pct"], candidate=("net>", 0.05),
                key_cols=[], interval_sec=30, ended=True),
    "004": dict(net_cols=["nvdax_rt65_net_pct", "bp_rt65_net_pct"],
                candidate=("abscol>", "issuer_gap_pct", 0.5),
                key_cols=[], interval_sec=3600,
                start="2026-12-19", days=14),
    "005": dict(net_cols=["a_pnl_pct", "b_pnl_pct"], candidate=("net>", 0.0),
                key_cols=[], interval_sec=30, ended=True),
    "006": dict(net_cols=["gap_pct"], candidate=("net>", 0.10),
                key_cols=["higher_chain"], interval_sec=30, ended=True),
    "007": dict(net_cols=["roundtrip_exec_net_pct", "exec_net_pct", "net_pct"],
                candidate=("col>=", "net_pct", 0.30),
                qualified=("col", "qualified"),
                key_cols=["target"], interval_sec=60,
                start="2026-12-19", days=2),
    "008": dict(net_cols=["price_spread_net_pct"],
                candidate=("col", "above_threshold"),
                qualified=("col", "above_threshold"),
                key_cols=["symbol"], interval_sec=300,
                start="2026-12-19", days=3),
    "009": dict(net_cols=["net_exec_pct"], candidate=("col", "above_threshold"),
                key_cols=["target"], interval_sec=300, ended=True),
    "010": dict(net_cols=["roundtrip_best_net_pct"],
                candidate=("col", "above_candidate"),
                qualified=("col", "qualified_persist"),
                key_cols=["provider", "from_chain", "to_chain"],
                interval_sec=60, start="2026-12-18", days=14),
    "011": dict(net_cols=["net_discount_pct"], candidate=("col", "qualified"),
                qualified=("col", "qualified"),
                key_cols=["pair"], interval_sec=300,
                start="2026-12-19", days=7),
    "012": dict(net_cols=["roundtrip_best_net_pct"],
                candidate=("col", "above_candidate"),
                qualified=("col", "qualified_persist"),
                key_cols=["provider", "from_chain", "to_chain"],
                interval_sec=60, start="2026-12-19", days=14),
    "013": dict(net_cols=["net_pct"], candidate=("col", "qualified"),
                qualified=("col", "qualified"),
                key_cols=["target"], interval_sec=300,
                start="2026-12-19", days=7),
    "014": dict(net_cols=["roundtrip_best_net_pct"],
                candidate=("col", "above_candidate"),
                qualified=("col", "qualified_persist"),
                key_cols=["provider", "from_chain", "to_chain"],
                interval_sec=60, start="2026-12-19", days=14),
    "015": dict(net_cols=["roundtrip_net_pct"],
                candidate=("col", "candidate_net"),
                qualified=("col", "qualified"),
                key_cols=["symbol"], interval_sec=600,
                start="2026-12-19", days=14),
    "016": dict(net_cols=["roundtrip_net_pct"],
                candidate=("col", "candidate"),
                qualified=("col", "qualified"),
                key_cols=["symbol", "direction"], interval_sec=60,
                start="2026-12-20", days=7),
    "017": dict(net_cols=["net_exit_pct"],
                candidate=("net>=", 0.20),
                qualified=("col", "qualified"),
                key_cols=["pair"], interval_sec=300, days=14),
    # 018: days=7 は Fail Fast 期限（7日で qualified エピソード0件なら終了）。
    # start 未設定のため CSV 最古 timestamp から数える
    "018": dict(net_cols=["roundtrip_net_pct"],
                candidate=("col", "candidate"),
                qualified=("col", "qualified"),
                key_cols=["target"], interval_sec=300, days=7),
    "019": dict(net_cols=["net_pct"],
                candidate=("col", "above_candidate"),
                qualified=("col", "qualified"),
                key_cols=["exchange", "symbol"], interval_sec=60, days=14),
    "020": dict(net_cols=["roundtrip_net_pct"],
                candidate=("col", "candidate"),
                qualified=("col", "qualified"),
                key_cols=["best_direction"], interval_sec=15,
                days=14),
    "021": dict(net_cols=["roundtrip_net_pct"],
                candidate=("col", "candidate"),
                qualified=("col", "qualified"),
                key_cols=["symbol"], interval_sec=180, days=1),
    "022": dict(net_cols=["roundtrip_best_net_pct"],
                candidate=("col", "above_candidate"),
                qualified=("col", "above_threshold"),
                key_cols=["from_chain", "to_chain"], interval_sec=60, days=7),
    "023": dict(net_cols=["roundtrip_net_pct"],
                candidate=("col", "candidate"),
                qualified=("col", "qualified"),
                key_cols=["token_mint"], interval_sec=60, days=2),
    "024": dict(net_cols=["net_pct"],
                candidate=("col", "above_threshold"),
                qualified=("col", "qualified"),
                key_cols=["pair"], interval_sec=300, days=14),
    # 025: days=3 は観測期間72h（Fail Fast は48hで候補0件 or 最大net<+0.10%）
    "025": dict(net_cols=["roundtrip_net_pct"],
                candidate=("col", "candidate"),
                qualified=("col", "qualified"),
                key_cols=["network", "pool_address", "direction"],
                interval_sec=300, days=3),
}

SUMMARY_FIELDS = [
    "experiment", "status", "files", "rows", "first_ts_jst", "last_ts_jst",
    "runtime_h", "candidate_count", "qualified_count", "episode_count",
    "qualified_by_jst_day", "qualified_with_roundtrip_exec",
    "max_net_pct", "max_net_at_jst", "max_net_key",
    "same_value_rate_pct", "same_value_basis",
    "error_rate_pct", "skipped_rate_pct", "malformed_rows",
    "fail_fast_deadline", "fail_fast_remaining_days", "note",
]


def parse_float(value: str | None) -> float | None:
    if value is None:
        return None
    value = value.strip()
    if not value:
        return None
    try:
        return float(value)
    except ValueError:
        return None


def is_one(value: str | None) -> bool:
    return (value or "").strip() in ("1", "1.0", "true", "True")


def match_rule(rule: tuple | None, row: dict, net: float | None) -> bool | None:
    """ルールに合致するか。判定材料が無ければ None。"""
    if rule is None:
        return None
    kind = rule[0]
    if kind == "col":
        if rule[1] not in row:
            return None
        return is_one(row.get(rule[1]))
    if kind in ("col>", "col>=", "abscol>"):
        v = parse_float(row.get(rule[1]))
        if v is None:
            return None
        if kind == "abscol>":
            return abs(v) > rule[2]
        return v > rule[2] if kind == "col>" else v >= rule[2]
    if net is None:
        return None
    if kind == "net>":
        return net > rule[1]
    if kind == "net>=":
        return net >= rule[1]
    if kind == "abs>=":
        return abs(net) >= rule[1]
    return None


@dataclass
class ExpSummary:
    experiment: str
    status: str = "active"
    files: int = 0
    rows: int = 0
    first_ts: float | None = None
    last_ts: float | None = None
    runtime_h: float | None = None
    candidate_count: int | None = None
    qualified_count: int | None = None
    episode_count: int | None = None
    qualified_by_jst_day: dict[str, int] = field(default_factory=dict)
    qualified_with_roundtrip_exec: int | None = None
    max_net_pct: float | None = None
    max_net_ts: float | None = None
    max_net_key: str = ""
    same_value_rate_pct: float | None = None
    same_value_basis: str = ""
    error_rate_pct: float | None = None
    skipped_rate_pct: float | None = None
    malformed_rows: int = 0
    fail_fast_deadline: str = ""
    fail_fast_remaining_days: int | None = None
    note: str = ""

    def is_exception(self) -> bool:
        """例外表示に残すか（候補あり／異常／期限接近／データなし）。"""
        if self.status == "ended":
            return False
        if self.rows == 0:
            return True  # データなしは ⚠️ として残す
        if (self.candidate_count or 0) > 0 or (self.qualified_count or 0) > 0:
            return True
        if self.error_rate_pct is not None and self.error_rate_pct >= 5.0:
            return True
        if (self.fail_fast_remaining_days is not None
                and self.fail_fast_remaining_days <= 1):
            return True
        return False

    def to_row(self) -> dict:
        def ts_str(ts: float | None) -> str:
            if ts is None:
                return ""
            return datetime.fromtimestamp(ts, JST).strftime("%Y-%m-%d %H:%M")

        def num(v: float | None, digits: int = 4) -> str:
            return "" if v is None else f"{v:.{digits}f}"

        return {
            "experiment": self.experiment,
            "status": self.status,
            "files": self.files,
            "rows": self.rows,
            "first_ts_jst": ts_str(self.first_ts),
            "last_ts_jst": ts_str(self.last_ts),
            "runtime_h": num(self.runtime_h, 1),
            "candidate_count": "" if self.candidate_count is None
                               else self.candidate_count,
            "qualified_count": "" if self.qualified_count is None
                               else self.qualified_count,
            "episode_count": "" if self.episode_count is None
                             else self.episode_count,
            "qualified_by_jst_day": ";".join(
                f"{d}:{n}" for d, n in sorted(self.qualified_by_jst_day.items())),
            "qualified_with_roundtrip_exec":
                "" if self.qualified_with_roundtrip_exec is None
                else self.qualified_with_roundtrip_exec,
            "max_net_pct": num(self.max_net_pct),
            "max_net_at_jst": ts_str(self.max_net_ts),
            "max_net_key": self.max_net_key,
            "same_value_rate_pct": num(self.same_value_rate_pct, 1),
            "same_value_basis": self.same_value_basis,
            "error_rate_pct": num(self.error_rate_pct, 1),
            "skipped_rate_pct": num(self.skipped_rate_pct, 1),
            "malformed_rows": self.malformed_rows,
            "fail_fast_deadline": self.fail_fast_deadline,
            "fail_fast_remaining_days": ""
                if self.fail_fast_remaining_days is None
                else self.fail_fast_remaining_days,
            "note": self.note,
        }


def summarize_experiment(exp_dir: Path, today: date) -> ExpSummary:
    prefix = exp_dir.name[:3]
    cfg = CONFIG.get(prefix, {})
    summary = ExpSummary(experiment=exp_dir.name)
    if cfg.get("ended"):
        summary.status = "ended"

    data_dir = exp_dir / "data"
    csv_files = sorted(data_dir.glob("*.csv")) if data_dir.is_dir() else []
    # 自分が書いた summary.csv は集計対象にしない
    csv_files = [p for p in csv_files if p.name != "summary.csv"]
    summary.files = len(csv_files)

    net_cols: list[str] = cfg.get("net_cols", [])
    key_cols: list[str] = cfg.get("key_cols", [])
    timestamps: list[float] = []
    errors = skipped = 0
    candidate = qualified = episodes = 0
    candidate_seen = qualified_seen = episode_seen = False
    # 同値率（persist 定義）
    persist_total = persist_same = 0
    # 同値率（連続行定義）: key -> 直前の net
    prev_net_by_key: dict[str, float] = {}
    consec_total = consec_same = 0

    for path in csv_files:
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            summary.malformed_rows += 1
            continue
        reader = csv.DictReader(text.splitlines())
        if reader.fieldnames is None:
            continue
        # 設定に無い実験は *_net*_pct 列を自動検出
        cols = net_cols or [c for c in reader.fieldnames
                            if "net" in c and c.endswith("_pct")]
        for row in reader:
            if row is None or None in row.values() and row.get(None):
                summary.malformed_rows += 1
            ts = parse_float(row.get("timestamp"))
            if ts is None:
                summary.malformed_rows += 1
                continue
            summary.rows += 1
            timestamps.append(ts)

            err = (row.get("error") or "").strip()
            if err.startswith("skipped:"):
                skipped += 1
            elif err:
                errors += 1

            net = None
            for col in cols:
                net = parse_float(row.get(col))
                if net is not None:
                    break
            key = "/".join((row.get(c) or "").strip() for c in key_cols)

            if net is not None and (summary.max_net_pct is None
                                    or net > summary.max_net_pct):
                summary.max_net_pct = net
                summary.max_net_ts = ts
                summary.max_net_key = key

            hit = match_rule(cfg.get("candidate"), row, net)
            if hit is not None:
                candidate_seen = True
                candidate += int(hit)
            hit = match_rule(cfg.get("qualified"), row, net)
            if hit is not None:
                qualified_seen = True
                qualified += int(hit)
                if hit:
                    day = datetime.fromtimestamp(ts, JST).date().isoformat()
                    summary.qualified_by_jst_day[day] = \
                        summary.qualified_by_jst_day.get(day, 0) + 1
                    if "roundtrip_exec_net_pct" in row:
                        if summary.qualified_with_roundtrip_exec is None:
                            summary.qualified_with_roundtrip_exec = 0
                        if parse_float(row.get("roundtrip_exec_net_pct")) is not None:
                            summary.qualified_with_roundtrip_exec += 1
            if "is_episode" in row:
                episode_seen = True
                episodes += int(is_one(row.get("is_episode")))

            # persist 同値（exp-007 定義）
            persist = parse_float(row.get("persist_60s_net_pct"))
            initial = parse_float(row.get("net_pct"))
            if persist is not None and initial is not None:
                persist_total += 1
                if round(persist, 4) == round(initial, 4):
                    persist_same += 1

            # 連続行同値（persist 列が無い実験の代理指標）
            if net is not None and key:
                prev = prev_net_by_key.get(key)
                if prev is not None:
                    consec_total += 1
                    if round(net, 4) == round(prev, 4):
                        consec_same += 1
                prev_net_by_key[key] = net

    if timestamps:
        summary.first_ts = min(timestamps)
        summary.last_ts = max(timestamps)
        # 累積稼働時間の近似: ユニーク timestamp の間隔を
        # ラウンド間隔×3 で頭打ちして合計（PC停止の空白を数えすぎない）
        interval = cfg.get("interval_sec", 60)
        cap = interval * 3
        uniq = sorted(set(timestamps))
        runtime_sec = sum(min(b - a, cap) for a, b in zip(uniq, uniq[1:]))
        summary.runtime_h = runtime_sec / 3600.0

    if candidate_seen:
        summary.candidate_count = candidate
    if qualified_seen:
        summary.qualified_count = qualified
    if episode_seen:
        summary.episode_count = episodes

    if persist_total > 0:
        summary.same_value_rate_pct = persist_same / persist_total * 100
        summary.same_value_basis = f"persist_60s==net ({persist_same}/{persist_total})"
    elif consec_total > 0:
        summary.same_value_rate_pct = consec_same / consec_total * 100
        summary.same_value_basis = f"consecutive_same_key ({consec_same}/{consec_total})"

    if summary.rows > 0:
        denom = summary.rows - skipped
        summary.error_rate_pct = (errors / denom * 100) if denom > 0 else None
        summary.skipped_rate_pct = skipped / summary.rows * 100

    # Fail Fast 残日数
    days = cfg.get("days")
    if days is not None and summary.status != "ended":
        start_s = cfg.get("start")
        if start_s:
            start = date.fromisoformat(start_s)
        elif summary.first_ts is not None:
            start = datetime.fromtimestamp(summary.first_ts, JST).date()
        else:
            start = None
        if start is not None:
            deadline = start + timedelta(days=days)
            summary.fail_fast_deadline = deadline.isoformat()
            summary.fail_fast_remaining_days = (deadline - today).days

    if summary.rows == 0 and summary.status != "ended":
        summary.note = "⚠️データなし（未測定かCSV未push）"
    return summary


def collect(root: Path, today: date) -> list[ExpSummary]:
    exp_root = root / "experiments"
    dirs = sorted(p for p in exp_root.iterdir() if p.is_dir()) \
        if exp_root.is_dir() else []
    return [summarize_experiment(d, today) for d in dirs]


def format_digest(summaries: list[ExpSummary], show_all: bool) -> str:
    lines = []
    omitted = 0
    for s in summaries:
        if not show_all and not s.is_exception():
            omitted += 1
            continue
        cand = "-" if s.candidate_count is None else str(s.candidate_count)
        qual = "-" if s.qualified_count is None else str(s.qualified_count)
        max_net = "-" if s.max_net_pct is None else f"{s.max_net_pct:+.3f}%"
        same = "-" if s.same_value_rate_pct is None \
            else f"{s.same_value_rate_pct:.1f}%"
        err = "-" if s.error_rate_pct is None else f"{s.error_rate_pct:.1f}%"
        remain = "-" if s.fail_fast_remaining_days is None \
            else f"{s.fail_fast_remaining_days}日"
        warn = " ⚠️" if s.rows == 0 and s.status != "ended" else ""
        extra = ""
        if s.episode_count is not None:
            extra += f" エピソード{s.episode_count}"
        if s.qualified_with_roundtrip_exec is not None:
            extra += f" 両レグ実測合格{s.qualified_with_roundtrip_exec}行"
        lines.append(
            f"{s.experiment}: 候補{cand}行 合格{qual}行{extra} 最大net {max_net} "
            f"同値率{same} エラー率{err} FailFast残{remain} "
            f"({s.rows}行){warn}"
        )
    if omitted:
        lines.append(f"（候補0件・正常 {omitted}機は省略。--all で全表示）")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="bot-fleet 自動サマリ生成")
    parser.add_argument("--root", type=Path,
                        default=Path(__file__).resolve().parent.parent,
                        help="bot-fleet ルート（既定: このスクリプトの親の親）")
    parser.add_argument("--out", type=Path, default=None,
                        help="出力先（既定: <root>/summary.csv）")
    parser.add_argument("--all", action="store_true", help="正常機も表示")
    parser.add_argument("--today", type=str, default=None,
                        help="基準日 YYYY-MM-DD（既定: 今日 JST、テスト用）")
    args = parser.parse_args(argv)

    today = date.fromisoformat(args.today) if args.today \
        else datetime.now(JST).date()
    summaries = collect(args.root, today)

    out = args.out or (args.root / "summary.csv")
    with out.open("w", encoding="utf-8", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=SUMMARY_FIELDS)
        writer.writeheader()
        for s in summaries:
            writer.writerow(s.to_row())

    print(format_digest(summaries, args.all))
    print(f"-> {out}（{len(summaries)}機）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
