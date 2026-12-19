#!/usr/bin/env python3
"""tools/summary.py のテスト。実行: python3 -m unittest tools.test_summary
または python3 tools/test_summary.py（bot-fleet ルートから）"""

import sys
import tempfile
import unittest
from datetime import date
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import summary as S  # noqa: E402


def make_exp(root: Path, name: str, csv_text: str | None) -> Path:
    exp = root / "experiments" / name
    (exp / "data").mkdir(parents=True)
    if csv_text is not None:
        (exp / "data" / "run-1.csv").write_text(csv_text, encoding="utf-8")
    return exp


class TestSummary(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.today = date(2026, 12, 20)

    def tearDown(self):
        self.tmp.cleanup()

    def test_007_qualified_persist_same_value_and_error_rate(self):
        # 候補2行（net>=0.30）、qualified1行、persist同値1/2、エラー1/4行
        csv_text = (
            "timestamp,target,net_pct,persist_60s_net_pct,"
            "roundtrip_exec_net_pct,qualified,error\n"
            "1797600000,unichain-hype-usdc-v4,0.4000,0.4000,0.3500,0,\n"
            "1797600060,unichain-hype-usdc-v4,0.5000,0.4500,0.4600,1,\n"
            "1797600120,unichain-usdc-weth-v3,-0.1000,,,0,\n"
            "1797600180,unichain-usdc-weth-v3,,,,0,HTTP 429\n"
        )
        exp = make_exp(self.root, "007-sonic-unichain-pool-gap", csv_text)
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.rows, 4)
        self.assertEqual(s.candidate_count, 2)
        self.assertEqual(s.qualified_count, 1)
        self.assertAlmostEqual(s.max_net_pct, 0.46)  # roundtrip 優先
        self.assertAlmostEqual(s.same_value_rate_pct, 50.0)
        self.assertIn("persist_60s==net (1/2)", s.same_value_basis)
        self.assertAlmostEqual(s.error_rate_pct, 25.0)
        # 起算 2026-12-19 + 2日 = 12-21、今日12-20 → 残1日
        self.assertEqual(s.fail_fast_deadline, "2026-12-21")
        self.assertEqual(s.fail_fast_remaining_days, 1)
        self.assertTrue(s.is_exception())

    def test_qualified_rows_split_by_day_and_both_legs(self):
        # 旧版 qualified（roundtrip列なし）と最終版（両レグ実測あり）を混ぜない。
        # 行数は合格回数ではないので、日別内訳と両レグ実測分を分けて出す。
        exp = make_exp(self.root, "007-sonic-unichain-pool-gap",
            "timestamp,target,net_pct,persist_60s_net_pct,qualified,error\n"
            "1797600060,unichain-hype-usdc-v4,0.5000,0.4500,1,\n")
        (exp / "data" / "run-2.csv").write_text(
            "timestamp,target,net_pct,persist_60s_net_pct,"
            "roundtrip_exec_net_pct,qualified,error\n"
            "1797686460,unichain-hype-usdc-v4,0.5000,0.4500,0.4600,1,\n"
            "1797686520,unichain-hype-usdc-v4,0.5000,0.4500,,1,\n",
            encoding="utf-8")
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.qualified_count, 3)  # 合計は行数
        self.assertEqual(sum(s.qualified_by_jst_day.values()), 3)
        self.assertEqual(len(s.qualified_by_jst_day), 2)  # 日をまたぐ
        self.assertEqual(s.qualified_with_roundtrip_exec, 1)  # 両レグ実測は1行だけ
        digest = S.format_digest([s], show_all=True)
        self.assertIn("合格3行", digest)
        self.assertIn("両レグ実測合格1行", digest)

    def test_010_skipped_excluded_from_error_rate(self):
        csv_text = (
            "timestamp,provider,from_chain,to_chain,roundtrip_best_net_pct,"
            "above_candidate,qualified_persist,error\n"
            "1797600000,across,base,arbitrum,-0.0600,0,0,\n"
            "1797600060,relay,base,arbitrum,,,,skipped: relay circuit open\n"
            "1797600120,relay,base,optimism,,,,HTTP 429\n"
            "1797600180,across,base,optimism,-0.0500,0,0,\n"
        )
        exp = make_exp(self.root, "010-bridge-delay", csv_text)
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.candidate_count, 0)
        self.assertAlmostEqual(s.max_net_pct, -0.05)
        # 実APIエラー率 = 1 / (4-1 skipped) = 33.3%
        self.assertAlmostEqual(s.error_rate_pct, 100 / 3, places=3)
        self.assertAlmostEqual(s.skipped_rate_pct, 25.0)
        self.assertTrue(s.is_exception())  # エラー率5%以上

    def test_normal_machine_is_omitted_from_digest(self):
        csv_text = (
            "timestamp,pair,net_discount_pct,qualified,error\n"
            "1797600000,weETH/ETH,-0.0500,0,\n"
            "1797600300,weETH/ETH,-0.0400,0,\n"
            "1797600600,weETH/ETH,-0.0300,0,\n"
        )
        exp = make_exp(self.root, "011-lrt-lst-discount", csv_text)
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.candidate_count, 0)
        self.assertFalse(s.is_exception())
        digest = S.format_digest([s], show_all=False)
        self.assertIn("省略", digest)
        self.assertNotIn("011", digest)
        self.assertIn("011", S.format_digest([s], show_all=True))

    def test_no_data_is_warning_not_zero(self):
        exp = make_exp(self.root, "013-pendle-pt-yt-discount", None)
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.rows, 0)
        self.assertIsNone(s.candidate_count)  # 0件と偽装しない
        self.assertIn("⚠️", s.note)
        self.assertTrue(s.is_exception())

    def test_consecutive_same_value_rate(self):
        csv_text = (
            "timestamp,symbol,price_spread_net_pct,above_threshold,error\n"
            "1797600000,PURR,0.1000,0,\n"
            "1797600300,PURR,0.1000,0,\n"
            "1797600600,PURR,0.2000,0,\n"
            "1797600900,XTEN,0.1000,0,\n"
        )
        exp = make_exp(self.root, "008-perp-spot-basis", csv_text)
        s = S.summarize_experiment(exp, self.today)
        # PURR 連続2組中1組同値、XTEN は初出で数えない → 50%
        self.assertAlmostEqual(s.same_value_rate_pct, 50.0)
        self.assertIn("consecutive_same_key (1/2)", s.same_value_basis)

    def test_002_candidate_and_qualified_by_persist(self):
        csv_text = (
            "timestamp,direction,net_gap_pct_10k,persist_10s_net_pct,error\n"
            "1797600000,buy_gmo_sell_bitbank,-0.1400,,\n"
            "1797600005,buy_gmo_sell_bitbank,0.0500,0.0200,\n"
            "1797600010,buy_gmo_sell_bitbank,0.0300,-0.0100,\n"
        )
        exp = make_exp(self.root, "002-cex-gap", csv_text)
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.candidate_count, 2)   # net>0
        self.assertEqual(s.qualified_count, 1)   # persist_10s>0
        self.assertEqual(s.fail_fast_deadline, "2026-12-30")

    def test_malformed_rows_counted_not_crashing(self):
        csv_text = (
            "timestamp,pair,net_discount_pct,qualified,error\n"
            "not-a-ts,weETH/ETH,0.1000,0,\n"
            "1797600000,weETH/ETH,abc,0,\n"
        )
        exp = make_exp(self.root, "011-lrt-lst-discount", csv_text)
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.rows, 1)
        self.assertEqual(s.malformed_rows, 1)
        self.assertIsNone(s.max_net_pct)

    def test_ended_experiment_not_exception(self):
        csv_text = (
            "timestamp,target,net_exec_pct,above_threshold,error\n"
            "1797600000,unichain-usdc-usdt,0.6560,1,\n"
        )
        exp = make_exp(self.root, "009-wrapped-peg-gap", csv_text)
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.status, "ended")
        self.assertFalse(s.is_exception())
        self.assertEqual(s.fail_fast_remaining_days, None)

    def test_main_writes_summary_csv(self):
        make_exp(self.root, "011-lrt-lst-discount",
                 "timestamp,pair,net_discount_pct,qualified,error\n"
                 "1797600000,weETH/ETH,0.5000,1,\n")
        out = self.root / "summary.csv"
        rc = S.main(["--root", str(self.root), "--out", str(out),
                     "--today", "2026-12-20"])
        self.assertEqual(rc, 0)
        text = out.read_text(encoding="utf-8")
        self.assertIn("experiment,status,files,rows", text)
        self.assertIn("011-lrt-lst-discount,active,1,1", text)


if __name__ == "__main__":
    unittest.main()
