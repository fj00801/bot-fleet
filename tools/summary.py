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
- 約定条件付け分離（2026-12-20）: 候補・合格・最大netを「約定条件付け」
  （source_type が exec_book / pool_quote、または出口quote・両レグ実測・
  持続再測の列に値がある行）と「条件なし」（aggregator_best / market_ref /
  混在 / 根拠列なし）に分ける。条件なし合格は仮昇格（要再測）であり
  昇格候補に数えない。根拠は qualified_exec_basis に内訳を残す。
- 板合計 vs 取得可能分（2026-12-20）: apparent_edge_sum = 候補行の
  max(net,0)% × 想定金額の合計（板で見えた利益の上限。異常値行・行重複を含む）。
  capturable_edge_sum = うち約定条件付け合格行だけの合計。
  比率 capturable_ratio_pct が「見えた分のうち取れる分」。
  想定金額は amount_in_usd / start_usdc / trade_usd 列、無ければ
  CONFIG の notional_usd（DESIGN に $65 明記のある実験のみ）。
  どちらも無い実験は空欄（推計しない）。exp-002 は net_jpy_10k（円）。
  あわせて最大net行の流動性（reserve/liquidity/tvl 等）と
  想定金額の流動性比を出す。真の板深度合計・取得可能額の列は
  現CSVに無いため、追加提案は tools/README.md の DESIGN 注記参照。
- 異常値（2026-12-20）: |raw_spread_pct| > 5%（raw_spread 列が無い
  実験は raw_gap_pct）の行は EXIT_CHECK_REQUIRED。出口未確認の異常値が
  昇格・取得可能分を水増ししないよう、capturable と昇格候補から除外し、
  件数・最大値・対象を別列と例外表示に出す。
- 例外条件（2026-12-20 見直し）: 理由タグ制。FAILFAST_REACHED（期限到達）
  / FAILFAST_NEAR（残1日）/ PROMOTION_CANDIDATE（約定条件付け合格あり）
  / PROVISIONAL_QUALIFIED（条件なし合格のみ＝仮昇格）/
  EXIT_CHECK_REQUIRED / SILENT_STOP（最終行が閾値より古い＝無言停止疑い。
  閾値は max(6時間, 間隔×20)、CONFIG silent_after_h で上書き可。
  now 未指定時は判定しない）/ ERROR_RATE_HIGH（5%以上）/ NO_DATA。
  候補のみ（合格なし）は原則省略するが、合格ルール未定義の実験
  （004 等）は CANDIDATE_NO_QUALIFIED_RULE として残す。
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
                key_cols=["direction"], interval_sec=5, edge_jpy_col="net_jpy_10k",
                start="2026-12-16", days=14),
    "003": dict(net_cols=["relay_advantage_pct"], candidate=("net>", 0.05),
                key_cols=[], interval_sec=30, ended=True),
    "004": dict(notional_usd=65, net_cols=["nvdax_rt65_net_pct", "bp_rt65_net_pct"],
                candidate=("abscol>", "issuer_gap_pct", 0.5),
                key_cols=[], interval_sec=3600, ended=True),  # 2026-12-21 FJ判定 Fail Fast終了
    "005": dict(net_cols=["a_pnl_pct", "b_pnl_pct"], candidate=("net>", 0.0),
                key_cols=[], interval_sec=30, ended=True),
    "006": dict(net_cols=["gap_pct"], candidate=("net>", 0.10),
                key_cols=["higher_chain"], interval_sec=30, ended=True),
    "007": dict(notional_usd=65, net_cols=["roundtrip_exec_net_pct", "exec_net_pct", "net_pct"],
                candidate=("col>=", "net_pct", 0.30),
                qualified=("col", "qualified"),
                key_cols=["target"], interval_sec=60, ended=True),  # 2026-12-21 FJ判定 終了（両レグ欠測・再測なし）
    "008": dict(notional_usd=65, net_cols=["price_spread_net_pct"],
                candidate=("col", "above_threshold"),
                qualified=("col", "above_threshold"),
                key_cols=["symbol"], interval_sec=300,
                start="2026-12-21", days=14),  # 2026-12-21 観測降格（キュー外・測定継続、14日後に再確認）
    "009": dict(notional_usd=65, net_cols=["net_exec_pct"], candidate=("col", "above_threshold"),
                key_cols=["target"], interval_sec=300, ended=True),
    "010": dict(net_cols=["roundtrip_best_net_pct"],
                candidate=("col", "above_candidate"),
                qualified=("col", "qualified_persist"),
                key_cols=["provider", "from_chain", "to_chain"],
                interval_sec=60, start="2026-12-18", days=14),
    "011": dict(notional_usd=65, net_cols=["net_discount_pct"], candidate=("col", "qualified"),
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
    "015": dict(notional_usd=65, net_cols=["roundtrip_net_pct"],
                candidate=("col", "candidate_net"),
                qualified=("col", "qualified"),
                key_cols=["symbol"], interval_sec=600,
                start="2026-12-19", days=14),
    "016": dict(notional_usd=65, net_cols=["roundtrip_net_pct"],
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
    "026": dict(net_cols=["roundtrip_net_pct"], candidate=("col","candidate"), qualified=("col","qualified"), key_cols=["target"], interval_sec=300, days=10),
    "027": dict(net_cols=["roundtrip_net_pct"], candidate=("col","candidate"), qualified=("col","qualified"), key_cols=["target"], interval_sec=300, days=14),
    "028": dict(net_cols=["roundtrip_net_pct"], candidate=("col","candidate"), qualified=("col","qualified"), key_cols=["symbol"], interval_sec=60, days=7),
    "029": dict(net_cols=["roundtrip_net_pct"], candidate=("col","candidate"), qualified=("col","qualified"), key_cols=["slug","outcome"], interval_sec=300, days=7),
    "030": dict(net_cols=["roundtrip_net_pct"], candidate=("col","candidate"), qualified=("col","qualified"), key_cols=["network","pool_address","direction"], interval_sec=60, days=7),
    "031": dict(net_cols=["roundtrip_net_pct"], candidate=("col","candidate"), qualified=("col","qualified"), key_cols=["target","direction"], interval_sec=60, days=7),
    "032": dict(net_cols=["roundtrip_net_pct"], candidate=("col","candidate"), qualified=("col","qualified"), key_cols=["target","event_label"], interval_sec=300, days=28),
    "033": dict(net_cols=["roundtrip_net_pct"], candidate=("col","candidate"), qualified=("col","qualified"), key_cols=["target","direction"], interval_sec=300, days=14),
    "034": dict(notional_usd=65, net_cols=["roundtrip_net_pct"], candidate=("col","candidate"), qualified=("col","qualified"), key_cols=["exchange","symbol"], interval_sec=60, days=30),
}

SUMMARY_FIELDS = [
    "experiment", "status", "files", "rows", "first_ts_jst", "last_ts_jst",
    "runtime_h", "candidate_count", "qualified_count", "episode_count",
    "qualified_by_jst_day", "qualified_with_roundtrip_exec",
    # 約定条件付け分離
    "candidate_exec_conditioned_count", "candidate_unconditioned_count",
    "qualified_exec_conditioned_count", "qualified_unconditioned_count",
    "qualified_exec_basis", "promotion_candidate_count",
    "max_net_exec_conditioned_pct", "max_net_unconditioned_pct",
    "max_net_pct", "max_net_at_jst", "max_net_key",
    # 板合計（見えた分）vs 取得可能分
    "apparent_edge_sum", "capturable_edge_sum", "capturable_ratio_pct",
    "edge_sum_unit", "edge_sum_basis",
    "board_liquidity_usd_at_max_net", "liquidity_basis",
    "notional_vs_liquidity_pct",
    # raw_spread 異常値
    "raw_spread_gt5_count", "raw_spread_max_abs_pct",
    "exit_check_required", "exit_check_detail",
    "qualified_exit_check_count",
    "same_value_rate_pct", "same_value_basis",
    "error_rate_pct", "skipped_rate_pct", "malformed_rows",
    "fail_fast_deadline", "fail_fast_remaining_days",
    "last_row_age_h", "exception_reasons", "note",
]

# 約定条件付けとみなす source_type（執行価格そのもの）。
# aggregator_best / market_ref は仮昇格（要再測）側。
EXEC_SOURCE_TYPES = {"exec_book", "pool_quote"}
# source_type が無い行で約定条件の根拠になる列（優先順）。
EXEC_EVIDENCE_COLS = [
    ("roundtrip_exec_net_pct", "roundtrip_exec"),
    ("exec_net_pct", "exec_quote"),
    ("exec_spread_pct", "exec_quote"),
    ("net_exec_pct", "exec_quote"),
    ("back_usdc", "exit_quote"),
    ("back_weth", "exit_quote"),
    ("back_sol", "exit_quote"),
]
PERSIST_COLS = ["persist_60s_net_pct", "persist_30s_net_pct",
                "persist_10s_net_pct", "persist_5s_net_pct",
                "persist_2s_net_pct"]
# 想定金額（USD）の列。無ければ CONFIG notional_usd。
NOTIONAL_COLS = ["amount_in_usd", "start_usdc", "trade_usd"]
# 板・プールの厚み代理列（最大net行で拾う、優先順）。
LIQUIDITY_COLS = ["reserve_usd", "liquidity_usd", "tvl_usd",
                  "target_reserve_usd", "dlmm_tvl_usd", "apy_tvl_usd",
                  "volume_h24_usd", "day_vol_usd"]
RAW_SPREAD_COLS = ["raw_spread_pct", "raw_gap_pct"]
RAW_SPREAD_ANOMALY_PCT = 5.0


def exec_condition(row: dict) -> tuple[bool, str]:
    """行が約定条件付けかと、その根拠。

    source_type があればそれが正（混在 "pool_quote+market_ref" は
    弱い側に倒して条件なし）。無ければ出口・両レグ・持続再測の
    列に値がある行だけ条件付けとする。
    """
    source = (row.get("source_type") or "").strip()
    if source:
        return source in EXEC_SOURCE_TYPES, source
    for col, basis in EXEC_EVIDENCE_COLS:
        if parse_float(row.get(col)) is not None:
            return True, basis
    for col in PERSIST_COLS:
        if parse_float(row.get(col)) is not None:
            return True, "persist_remeasure"
    return False, "unconditioned"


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
    candidate_exec_conditioned_count: int | None = None
    candidate_unconditioned_count: int | None = None
    qualified_exec_conditioned_count: int | None = None
    qualified_unconditioned_count: int | None = None
    qualified_exec_basis: dict[str, int] = field(default_factory=dict)
    # 昇格候補 = 約定条件付け合格のうち EXIT_CHECK_REQUIRED を除いた行数
    promotion_candidate_count: int | None = None
    max_net_exec_conditioned_pct: float | None = None
    max_net_unconditioned_pct: float | None = None
    apparent_edge_sum: float | None = None
    capturable_edge_sum: float | None = None
    capturable_ratio_pct: float | None = None
    edge_sum_unit: str = ""
    edge_sum_basis: str = ""
    board_liquidity_usd_at_max_net: float | None = None
    liquidity_basis: str = ""
    notional_vs_liquidity_pct: float | None = None
    raw_spread_gt5_count: int | None = None
    raw_spread_max_abs_pct: float | None = None
    exit_check_detail: str = ""
    qualified_exit_check_count: int | None = None
    last_row_age_h: float | None = None
    has_qualified_rule: bool = False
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

    def exception_reasons(self) -> list[str]:
        """例外表示に残す理由タグ（2026-12-20 見直し）。

        候補のみは原則省略。昇格候補（約定条件付け合格）・仮昇格・
        Fail Fast 到達/接近・無言停止・異常値・エラー・データなしを残す。
        """
        if self.status == "ended":
            return []
        reasons = []
        if self.rows == 0:
            reasons.append("NO_DATA")  # ⚠️ として残す（ゼロ偽装禁止）
        if self.fail_fast_remaining_days is not None:
            if self.fail_fast_remaining_days <= 0:
                reasons.append("FAILFAST_REACHED")
            elif self.fail_fast_remaining_days == 1:
                reasons.append("FAILFAST_NEAR")
        if (self.promotion_candidate_count or 0) > 0:
            reasons.append("PROMOTION_CANDIDATE")
        elif (self.qualified_count or 0) > 0:
            # 合格はあるが約定条件付けでない／異常値のみ = 仮昇格・要再測
            reasons.append("PROVISIONAL_QUALIFIED")
        elif (self.candidate_count or 0) > 0 and not self.has_qualified_rule:
            reasons.append("CANDIDATE_NO_QUALIFIED_RULE")
        if (self.raw_spread_gt5_count or 0) > 0:
            reasons.append("EXIT_CHECK_REQUIRED")
        if self.silent_stop:
            reasons.append("SILENT_STOP")
        if self.error_rate_pct is not None and self.error_rate_pct >= 5.0:
            reasons.append("ERROR_RATE_HIGH")
        return reasons

    silent_stop: bool = False

    def is_exception(self) -> bool:
        return bool(self.exception_reasons())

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
            "candidate_exec_conditioned_count":
                "" if self.candidate_exec_conditioned_count is None
                else self.candidate_exec_conditioned_count,
            "candidate_unconditioned_count":
                "" if self.candidate_unconditioned_count is None
                else self.candidate_unconditioned_count,
            "qualified_exec_conditioned_count":
                "" if self.qualified_exec_conditioned_count is None
                else self.qualified_exec_conditioned_count,
            "qualified_unconditioned_count":
                "" if self.qualified_unconditioned_count is None
                else self.qualified_unconditioned_count,
            "qualified_exec_basis": ";".join(
                f"{k}:{n}" for k, n in sorted(self.qualified_exec_basis.items())),
            "promotion_candidate_count":
                "" if self.promotion_candidate_count is None
                else self.promotion_candidate_count,
            "max_net_exec_conditioned_pct":
                num(self.max_net_exec_conditioned_pct),
            "max_net_unconditioned_pct": num(self.max_net_unconditioned_pct),
            "apparent_edge_sum": num(self.apparent_edge_sum),
            "capturable_edge_sum": num(self.capturable_edge_sum),
            "capturable_ratio_pct": num(self.capturable_ratio_pct, 1),
            "edge_sum_unit": self.edge_sum_unit,
            "edge_sum_basis": self.edge_sum_basis,
            "board_liquidity_usd_at_max_net":
                num(self.board_liquidity_usd_at_max_net, 0),
            "liquidity_basis": self.liquidity_basis,
            "notional_vs_liquidity_pct": num(self.notional_vs_liquidity_pct, 2),
            "raw_spread_gt5_count":
                "" if self.raw_spread_gt5_count is None
                else self.raw_spread_gt5_count,
            "raw_spread_max_abs_pct": num(self.raw_spread_max_abs_pct),
            "exit_check_required":
                "" if self.raw_spread_gt5_count is None
                else int(self.raw_spread_gt5_count > 0),
            "exit_check_detail": self.exit_check_detail,
            "qualified_exit_check_count":
                "" if self.qualified_exit_check_count is None
                else self.qualified_exit_check_count,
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
            "last_row_age_h": num(self.last_row_age_h, 1),
            "exception_reasons": ";".join(self.exception_reasons()),
            "note": self.note,
        }


def summarize_experiment(exp_dir: Path, today: date,
                         now_ts: float | None = None) -> ExpSummary:
    """now_ts（epoch秒）を渡したときだけ無言停止を判定する。

    日付だけでは「今何時か」を知らないため、未指定時は判定しない
    （古いCSVを勝手に停止扱いにしない）。
    """
    prefix = exp_dir.name[:3]
    cfg = CONFIG.get(prefix, {})
    summary = ExpSummary(experiment=exp_dir.name)
    summary.has_qualified_rule = cfg.get("qualified") is not None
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
    cand_cond = cand_uncond = qual_cond = qual_uncond = 0
    promotion = qual_exit_check = 0
    raw_seen = False
    raw_gt5 = 0
    raw_gt5_max_abs = 0.0
    raw_max_abs: float | None = None
    # 板合計 vs 取得可能分
    apparent = capturable = 0.0
    apparent_rows = capturable_rows = 0
    edge_unit = ""
    notional_basis = ""
    max_row_notional = None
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

            conditioned, cond_basis = exec_condition(row)

            # raw_spread 異常値（出口未確認フラグ）
            raw = None
            for col in RAW_SPREAD_COLS:
                raw = parse_float(row.get(col))
                if raw is not None:
                    break
            exit_check = raw is not None and abs(raw) > RAW_SPREAD_ANOMALY_PCT
            if raw is not None:
                raw_seen = True
                if raw_max_abs is None or abs(raw) > raw_max_abs:
                    raw_max_abs = abs(raw)
                if exit_check:
                    raw_gt5 += 1
                    if abs(raw) >= raw_gt5_max_abs:
                        raw_gt5_max_abs = abs(raw)
                        when = datetime.fromtimestamp(ts, JST) \
                            .strftime("%Y-%m-%d %H:%M")
                        summary.exit_check_detail = \
                            f"EXIT_CHECK_REQUIRED max {raw:+.3f}% {key} {when} JST"

            if net is not None:
                if summary.max_net_pct is None or net > summary.max_net_pct:
                    summary.max_net_pct = net
                    summary.max_net_ts = ts
                    summary.max_net_key = key
                    # 最大net行の板の厚み（代理列）と想定金額比
                    summary.board_liquidity_usd_at_max_net = None
                    summary.liquidity_basis = ""
                    summary.notional_vs_liquidity_pct = None
                    for col in LIQUIDITY_COLS:
                        liq = parse_float(row.get(col))
                        if liq is not None and liq > 0:
                            summary.board_liquidity_usd_at_max_net = liq
                            summary.liquidity_basis = col
                            break
                    max_row_notional = None
                    for col in NOTIONAL_COLS:
                        max_row_notional = parse_float(row.get(col))
                        if max_row_notional is not None:
                            break
                    if max_row_notional is None and cfg.get("notional_usd"):
                        max_row_notional = float(cfg["notional_usd"])
                if conditioned:
                    if summary.max_net_exec_conditioned_pct is None \
                            or net > summary.max_net_exec_conditioned_pct:
                        summary.max_net_exec_conditioned_pct = net
                else:
                    if summary.max_net_unconditioned_pct is None \
                            or net > summary.max_net_unconditioned_pct:
                        summary.max_net_unconditioned_pct = net

            cand_hit = match_rule(cfg.get("candidate"), row, net)
            if cand_hit is not None:
                candidate_seen = True
                candidate += int(cand_hit)
                if cand_hit:
                    if conditioned:
                        cand_cond += 1
                    else:
                        cand_uncond += 1
            qual_hit = match_rule(cfg.get("qualified"), row, net)
            if qual_hit is not None:
                qualified_seen = True
                qualified += int(qual_hit)
                if qual_hit:
                    if conditioned:
                        qual_cond += 1
                    else:
                        qual_uncond += 1
                    summary.qualified_exec_basis[cond_basis] = \
                        summary.qualified_exec_basis.get(cond_basis, 0) + 1
                    if exit_check:
                        qual_exit_check += 1
                    elif conditioned:
                        promotion += 1
                    day = datetime.fromtimestamp(ts, JST).date().isoformat()
                    summary.qualified_by_jst_day[day] = \
                        summary.qualified_by_jst_day.get(day, 0) + 1
                    if "roundtrip_exec_net_pct" in row:
                        if summary.qualified_with_roundtrip_exec is None:
                            summary.qualified_with_roundtrip_exec = 0
                        if parse_float(row.get("roundtrip_exec_net_pct")) is not None:
                            summary.qualified_with_roundtrip_exec += 1

            # 板合計（候補行で見えた利益）vs 取得可能分（条件付け合格のみ、
            # EXIT_CHECK_REQUIRED 除外）。金額根拠が無い行は数えない。
            edge_value = None
            jpy_col = cfg.get("edge_jpy_col")
            if jpy_col:
                edge_value = parse_float(row.get(jpy_col))
                if edge_value is not None:
                    edge_unit, notional_basis = "JPY", jpy_col
            elif net is not None and net > 0:
                notional = None
                for col in NOTIONAL_COLS:
                    notional = parse_float(row.get(col))
                    if notional is not None:
                        notional_basis = col
                        break
                if notional is None and cfg.get("notional_usd"):
                    notional = float(cfg["notional_usd"])
                    notional_basis = f"config_notional_usd={notional:g}"
                if notional is not None and notional > 0:
                    edge_value = net / 100.0 * notional
                    edge_unit = "USD"
            if edge_value is not None and edge_value > 0:
                if cand_hit:
                    apparent += edge_value
                    apparent_rows += 1
                if qual_hit and conditioned and not exit_check:
                    capturable += edge_value
                    capturable_rows += 1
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
        summary.candidate_exec_conditioned_count = cand_cond
        summary.candidate_unconditioned_count = cand_uncond
    if qualified_seen:
        summary.qualified_count = qualified
        summary.qualified_exec_conditioned_count = qual_cond
        summary.qualified_unconditioned_count = qual_uncond
        summary.promotion_candidate_count = promotion
        summary.qualified_exit_check_count = qual_exit_check
    if episode_seen:
        summary.episode_count = episodes
    if raw_seen:
        summary.raw_spread_gt5_count = raw_gt5
        summary.raw_spread_max_abs_pct = raw_max_abs
    if edge_unit:
        summary.apparent_edge_sum = apparent
        summary.capturable_edge_sum = capturable
        summary.edge_sum_unit = edge_unit
        summary.edge_sum_basis = (
            f"apparent=candidate_rows({apparent_rows});"
            f"capturable=qualified_exec_conditioned_excl_exit_check"
            f"({capturable_rows});notional={notional_basis}")
        if apparent > 0:
            summary.capturable_ratio_pct = capturable / apparent * 100
    elif summary.rows > 0:
        summary.edge_sum_basis = "notional_unknown（金額列・CONFIG前提なし）"
    if summary.board_liquidity_usd_at_max_net and max_row_notional:
        summary.notional_vs_liquidity_pct = \
            max_row_notional / summary.board_liquidity_usd_at_max_net * 100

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

    # 無言停止: 最終行が閾値より古い（正常終了と区別する列が無いため疑い扱い）
    if now_ts is not None and summary.last_ts is not None:
        summary.last_row_age_h = max(0.0, (now_ts - summary.last_ts) / 3600.0)
        threshold_h = cfg.get("silent_after_h") or max(
            6.0, cfg.get("interval_sec", 60) * 20 / 3600.0)
        summary.silent_stop = (
            summary.status != "ended"
            and summary.last_row_age_h > threshold_h)

    notes = []
    if summary.rows == 0 and summary.status != "ended":
        notes.append("⚠️データなし（未測定かCSV未push）")
    if summary.silent_stop:
        notes.append(f"⚠️無言停止疑い（最終行 {summary.last_row_age_h:.1f}h前）")
    if (summary.raw_spread_gt5_count or 0) > 0:
        notes.append(summary.exit_check_detail)
    summary.note = " / ".join(notes)
    return summary


def collect(root: Path, today: date,
            now_ts: float | None = None) -> list[ExpSummary]:
    exp_root = root / "experiments"
    dirs = sorted(p for p in exp_root.iterdir() if p.is_dir()) \
        if exp_root.is_dir() else []
    return [summarize_experiment(d, today, now_ts) for d in dirs]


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
        if s.qualified_exec_conditioned_count is not None:
            extra += (f" 合格内訳[条件付け{s.qualified_exec_conditioned_count}"
                      f"/条件なし{s.qualified_unconditioned_count}"
                      f"/昇格候補{s.promotion_candidate_count}]")
        if s.capturable_ratio_pct is not None:
            extra += (f" 板合計{s.apparent_edge_sum:.2f}{s.edge_sum_unit}"
                      f"→取得可能{s.capturable_edge_sum:.2f}"
                      f"({s.capturable_ratio_pct:.1f}%)")
        if (s.raw_spread_gt5_count or 0) > 0:
            extra += f" EXIT_CHECK_REQUIRED×{s.raw_spread_gt5_count}"
        if s.silent_stop:
            extra += f" 無言停止疑い(最終行{s.last_row_age_h:.1f}h前)"
        reasons = ",".join(s.exception_reasons())
        lines.append(
            f"{s.experiment}: 候補{cand}行 合格{qual}行{extra} 最大net {max_net} "
            f"同値率{same} エラー率{err} FailFast残{remain} "
            f"({s.rows}行){warn}" + (f" [{reasons}]" if reasons else "")
        )
    if omitted:
        lines.append(f"（例外なし {omitted}機は省略。--all で全表示）")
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
    parser.add_argument("--now-epoch", type=float, default=None,
                        help="現在時刻 epoch秒（無言停止判定用、テスト用。"
                             "既定: 実時刻。--today 指定時は判定しない）")
    args = parser.parse_args(argv)

    today = date.fromisoformat(args.today) if args.today \
        else datetime.now(JST).date()
    now_ts = args.now_epoch
    if now_ts is None and not args.today:
        now_ts = datetime.now(timezone.utc).timestamp()
    summaries = collect(args.root, today, now_ts)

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
