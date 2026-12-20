#!/usr/bin/env python3
"""tools/alert.py のテスト。実行: python3 tools/test_alert.py
（bot-fleet ルートから）"""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import alert as A  # noqa: E402

NOW = 1_797_600_000.0  # 基準時刻（epoch 秒）


def make_exp(root: Path, name: str, csv_text: str | None) -> Path:
    exp = root / "experiments" / name
    (exp / "data").mkdir(parents=True)
    if csv_text is not None:
        (exp / "data" / "run-1.csv").write_text(csv_text, encoding="utf-8")
    return exp


def rows(*lines: str) -> str:
    return "timestamp,pair,raw_spread_pct,error\n" + "\n".join(lines) + "\n"


class TestAlert(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def check(self, name="011-lrt-lst-discount", csv_text=None, **kw):
        exp = make_exp(self.root, name, csv_text)
        return A.check_experiment(exp, NOW, **kw)

    # --- 更新なし -------------------------------------------------
    def test_stale_boundary_30min(self):
        # ちょうど30分前 = 更新なし。29分59秒前 = 正常
        a = self.check(csv_text=rows(f"{NOW - 1800:.0f},weETH/ETH,0.1,"))
        self.assertIsNotNone(a)
        self.assertIn("更新なし", a.reasons[0])
        self.assertIsNone(
            self.check("013-pendle-pt-yt-discount",
                       rows(f"{NOW - 1799:.0f},PT,0.1,")))

    def test_no_data_is_alert_not_silent(self):
        a = self.check(csv_text=None)
        self.assertIsNotNone(a)
        self.assertIn("データなし", a.reasons[0])

    def test_malformed_rows_do_not_crash_or_count(self):
        a = self.check(csv_text=rows("not-a-ts,weETH/ETH,9.9,HTTP 500",
                                     f"{NOW - 60:.0f},weETH/ETH,abc,"))
        self.assertIsNone(a)  # 有効行は直近の正常行だけ

    # --- エラー率 -------------------------------------------------
    def test_error_rate_boundary_10pct(self):
        # 直近60分で10行中1エラー = 10.0% → 検知（>=）
        lines = [f"{NOW - 600 + i * 60:.0f},weETH/ETH,0.1,"
                 f"{'HTTP 429' if i == 0 else ''}" for i in range(10)]
        a = self.check(csv_text=rows(*lines))
        self.assertIsNotNone(a)
        self.assertTrue(any("エラー率 10.0%（1/10行" in r
                            for r in a.reasons))
        # 11行中1エラー = 9.1% → 正常
        lines.append(f"{NOW - 30:.0f},weETH/ETH,0.1,")
        self.assertIsNone(self.check("013-pendle-pt-yt-discount",
                                     rows(*lines)))

    def test_skipped_excluded_from_error_rate(self):
        # 1エラー / (10行 - 1 skipped) = 11.1% → 検知（summary.py と同定義）
        lines = [f"{NOW - 600 + i * 60:.0f},weETH/ETH,0.1,"
                 for i in range(8)]
        lines.append(f"{NOW - 120:.0f},weETH/ETH,,skipped: circuit open")
        lines.append(f"{NOW - 60:.0f},weETH/ETH,,HTTP 500")
        a = self.check(csv_text=rows(*lines))
        self.assertTrue(any("エラー率 11.1%（1/9行" in r
                            for r in a.reasons))

    def test_old_errors_outside_window_not_realerted(self):
        # 2時間前のエラーだけ → 窓外なので再通知しない（更新なしは別途出る）
        lines = [f"{NOW - 7200 + i * 60:.0f},weETH/ETH,0.1,HTTP 500"
                 for i in range(5)]
        lines.append(f"{NOW - 60:.0f},weETH/ETH,0.1,")
        self.assertIsNone(self.check(csv_text=rows(*lines)))

    # --- raw_spread -----------------------------------------------
    def test_raw_spread_boundary_over_5pct(self):
        # ちょうど +5.0% は対象外（>5）、+5.0001% で検知
        self.assertIsNone(self.check(
            csv_text=rows(f"{NOW - 60:.0f},weETH/ETH,5.0,")))
        a = self.check("013-pendle-pt-yt-discount",
                       rows(f"{NOW - 60:.0f},PT,5.0001,"))
        self.assertIsNotNone(a)
        self.assertTrue(any("raw_spread最大 +5.000%" in r and "PT" in r
                            for r in a.reasons))

    def test_raw_spread_negative_and_old_not_alerted(self):
        # 負側 -6% は仕様どおり対象外。窓外の +9% も再通知しない
        self.assertIsNone(self.check(csv_text=rows(
            f"{NOW - 7200:.0f},weETH/ETH,9.0,",
            f"{NOW - 60:.0f},weETH/ETH,-6.0,")))

    # --- 対象機の絞り込み -----------------------------------------
    def test_fleet_sh_targets_only(self):
        # fleet 表の機だけ対象。017（ゲート未通過）・009（判定済み）は除外
        (self.root / "tools").mkdir()
        (self.root / "tools" / "fleet.sh").write_text(
            'FLEET=(\n  "011 011-lrt-lst-discount lrt-lst-discount"\n)\n',
            encoding="utf-8")
        make_exp(self.root, "011-lrt-lst-discount",
                 rows(f"{NOW - 60:.0f},weETH/ETH,0.1,"))
        make_exp(self.root, "017-3jane-usd3-redemption-discount", None)
        make_exp(self.root, "009-wrapped-peg-gap", None)
        alerts, n = A.collect(self.root, NOW)
        self.assertEqual((alerts, n), ([], 1))
        # --all なら全機が対象になり、データなし2機が出る
        alerts, n = A.collect(self.root, NOW, include_all=True)
        self.assertEqual(n, 3)
        self.assertEqual(len(alerts), 2)

    def test_fallback_without_fleet_sh_excludes_ended(self):
        make_exp(self.root, "011-lrt-lst-discount",
                 rows(f"{NOW - 60:.0f},weETH/ETH,0.1,"))
        make_exp(self.root, "009-wrapped-peg-gap", None)  # ended
        alerts, n = A.collect(self.root, NOW)
        self.assertEqual((alerts, n), ([], 1))

    # --- 出力・終了コード -----------------------------------------
    def test_format_exception_only_and_exit_code(self):
        make_exp(self.root, "011-lrt-lst-discount",
                 rows(f"{NOW - 60:.0f},weETH/ETH,0.1,"))
        make_exp(self.root, "013-pendle-pt-yt-discount",
                 rows(f"{NOW - 3600:.0f},PT,0.1,"))
        alerts, n = A.collect(self.root, NOW)
        out = A.format_alerts(alerts, n)
        self.assertIn("013-pendle-pt-yt-discount", out)
        self.assertNotIn("011-lrt-lst-discount", out)  # 正常機は省略
        self.assertIn("異常1機 / 対象2機", out)
        self.assertEqual(A.main(["--root", str(self.root),
                                 "--now", str(NOW)]), 1)

    def test_main_ok_exit_zero(self):
        make_exp(self.root, "011-lrt-lst-discount",
                 rows(f"{NOW - 60:.0f},weETH/ETH,0.1,"))
        self.assertEqual(A.main(["--root", str(self.root),
                                 "--now", str(NOW)]), 0)
        self.assertIn("異常なし（対象1機）", A.format_alerts([], 1))


if __name__ == "__main__":
    unittest.main()
