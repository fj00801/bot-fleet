#!/usr/bin/env python3
"""bot-fleet 異常通知（最小構成）。

各実験の data/*.csv を見て、異常のある機だけを1行ずつ出す。
正常機は表示しない（例外のみ表示。summary.py と同じ方針）。

検知条件（既定値）:
- 更新なし: 最終 timestamp から30分以上経過（データなしも含む）
- エラー率: 直近60分の実APIエラー率が10%以上
  （skipped: 行はサーキットブレーカーの意図的停止として分母から除く。
   summary.py の error_rate_pct と同じ定義）
- raw_spread: 直近60分に raw_spread_pct（または raw_spread）が
  +5%を超えた行がある（符号付きで >5。負側の大きな乖離は対象外）

エラー率・raw_spread を直近60分窓で見るのは、古い異常が
毎回再通知され続けないようにするため。窓は --window-min で変えられる。

対象機: tools/fleet.sh の FLEET 表にある機（=測定中19機。
exp-017 のようなゲート未通過機・判定済み機は出さない）。
fleet.sh が無い環境では summary.py の CONFIG で ended でない全実験。
--all で fleet 外・判定済みも含める。

使い方:
    python3 tools/alert.py            # 異常機だけ表示
    python3 tools/alert.py --window-min 180
    tools/fleet.sh status && python3 tools/alert.py

終了コード: 異常あり=1 / 異常なし=0（cron 等の通知連携用）。
判定はしない。異常の可視化だけ（合格ラインは各 DESIGN.md が正）。
"""

from __future__ import annotations

import argparse
import csv
import re
import sys
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import summary as S  # noqa: E402  (CONFIG / parse_float / JST を共用)

RAW_COLS = ("raw_spread_pct", "raw_spread")
# raw_spread 最大行の対象を特定するためのキー列候補（先頭から拾う）
KEY_COLS = ("symbol", "target", "pair", "provider", "from_chain",
            "to_chain", "exchange", "network", "direction", "token_mint")


@dataclass
class Alert:
    experiment: str
    reasons: list[str] = field(default_factory=list)


def _fmt_age(age_sec: float) -> str:
    if age_sec < 7200:
        return f"{age_sec / 60:.0f}分"
    if age_sec < 172800:
        return f"{age_sec / 3600:.1f}時間"
    return f"{age_sec / 86400:.1f}日"


def _fmt_ts(ts: float) -> str:
    return datetime.fromtimestamp(ts, S.JST).strftime("%m-%d %H:%M")


def check_experiment(exp_dir: Path, now: float, stale_min: float = 30,
                     error_rate_pct: float = 10.0, raw_spread_pct: float = 5.0,
                     window_min: float = 60) -> Alert | None:
    """1機分の異常チェック。異常が無ければ None。"""
    data_dir = exp_dir / "data"
    csv_files = sorted(data_dir.glob("*.csv")) if data_dir.is_dir() else []
    csv_files = [p for p in csv_files if p.name != "summary.csv"]

    window_start = now - window_min * 60
    last_ts: float | None = None
    win_rows = win_errors = win_skipped = 0
    raw_max: float | None = None
    raw_max_ts: float | None = None
    raw_max_key = ""

    for path in csv_files:
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        reader = csv.DictReader(text.splitlines())
        if reader.fieldnames is None:
            continue
        raw_cols = [c for c in RAW_COLS if c in reader.fieldnames]
        for row in reader:
            ts = S.parse_float(row.get("timestamp"))
            if ts is None:
                continue  # 壊れた行は数えない（落とさない）
            if last_ts is None or ts > last_ts:
                last_ts = ts
            if not (window_start <= ts <= now):
                continue
            win_rows += 1
            err = (row.get("error") or "").strip()
            if err.startswith("skipped:"):
                win_skipped += 1
            elif err:
                win_errors += 1
            for col in raw_cols:
                v = S.parse_float(row.get(col))
                if v is not None and (raw_max is None or v > raw_max):
                    raw_max, raw_max_ts = v, ts
                    raw_max_key = "/".join(
                        (row.get(c) or "").strip()
                        for c in KEY_COLS if (row.get(c) or "").strip())

    reasons: list[str] = []
    if last_ts is None:
        reasons.append("データなし（CSVなし／有効な timestamp なし）")
    elif now - last_ts >= stale_min * 60:
        reasons.append(
            f"更新なし {_fmt_age(now - last_ts)}"
            f"（最終 {_fmt_ts(last_ts)} JST）")

    denom = win_rows - win_skipped
    if denom > 0:
        rate = win_errors / denom * 100
        if rate >= error_rate_pct:
            reasons.append(
                f"エラー率 {rate:.1f}%（{win_errors}/{denom}行、"
                f"直近{window_min:.0f}分）")

    if raw_max is not None and raw_max > raw_spread_pct:
        key = f" {raw_max_key}" if raw_max_key else ""
        reasons.append(
            f"raw_spread最大 {raw_max:+.3f}%（{_fmt_ts(raw_max_ts)} JST{key}、"
            f"直近{window_min:.0f}分）")

    return Alert(exp_dir.name, reasons) if reasons else None


def target_dirs(root: Path, include_all: bool = False) -> list[Path]:
    """対象実験ディレクトリ。既定は fleet.sh の FLEET 表。"""
    exp_root = root / "experiments"
    dirs = sorted(p for p in exp_root.iterdir() if p.is_dir()) \
        if exp_root.is_dir() else []
    if include_all:
        return dirs
    fleet_sh = root / "tools" / "fleet.sh"
    if fleet_sh.is_file():
        names = re.findall(r'^\s*"\d{3}\s+([^\s"]+)',
                           fleet_sh.read_text(encoding="utf-8",
                                              errors="replace"),
                           flags=re.MULTILINE)
        if names:
            by_name = {p.name: p for p in dirs}
            # fleet 表にあるがディレクトリが無い機も対象に残す
            # （データなしとして ⚠️ に出す。黙って消さない）
            return [by_name.get(n, exp_root / n) for n in names]
    return [p for p in dirs
            if not S.CONFIG.get(p.name[:3], {}).get("ended")]


def collect(root: Path, now: float, include_all: bool = False,
            **kwargs) -> tuple[list[Alert], int]:
    dirs = target_dirs(root, include_all)
    alerts = [a for a in (check_experiment(d, now, **kwargs) for d in dirs)
              if a is not None]
    return alerts, len(dirs)


def format_alerts(alerts: list[Alert], target_count: int) -> str:
    if not alerts:
        return f"異常なし（対象{target_count}機）"
    lines = [f"⚠️ {a.experiment}: {' / '.join(a.reasons)}" for a in alerts]
    lines.append(f"（異常{len(alerts)}機 / 対象{target_count}機。"
                 f"正常機は省略）")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="bot-fleet 異常通知")
    parser.add_argument("--root", type=Path,
                        default=Path(__file__).resolve().parent.parent,
                        help="bot-fleet ルート（既定: このスクリプトの親の親）")
    parser.add_argument("--stale-min", type=float, default=30,
                        help="更新なしとみなす分数（既定30）")
    parser.add_argument("--error-rate-pct", type=float, default=10.0,
                        help="エラー率の閾値%%（既定10）")
    parser.add_argument("--raw-spread-pct", type=float, default=5.0,
                        help="raw_spread の閾値%%（既定5、超過で検知）")
    parser.add_argument("--window-min", type=float, default=60,
                        help="エラー率・raw_spread の集計窓・分（既定60）")
    parser.add_argument("--all", action="store_true",
                        help="fleet 外・判定済み機も対象にする")
    parser.add_argument("--now", type=float, default=None,
                        help="基準時刻 epoch 秒（既定: 現在、テスト用）")
    args = parser.parse_args(argv)

    now = args.now if args.now is not None \
        else datetime.now(S.JST).timestamp()
    alerts, target_count = collect(
        args.root, now, include_all=args.all,
        stale_min=args.stale_min, error_rate_pct=args.error_rate_pct,
        raw_spread_pct=args.raw_spread_pct, window_min=args.window_min)
    print(format_alerts(alerts, target_count))
    return 1 if alerts else 0


if __name__ == "__main__":
    sys.exit(main())
