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


class TestExecConditioningAndExceptions(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.today = date(2026, 12, 20)

    def tearDown(self):
        self.tmp.cleanup()

    def test_exec_conditioned_split_and_capturable_ratio(self):
        # exec_book 合格（条件付け）と market_ref 合格（仮昇格）を分離。
        # 板合計 = 候補2行 (1%+2%)×$65 = $1.95、取得可能 = 条件付け合格のみ $0.65
        exp = make_exp(self.root, "016-lighter-hyperliquid-exec-cost",
            "timestamp,symbol,direction,raw_spread_pct,roundtrip_net_pct,"
            "candidate,qualified,source_type,error\n"
            "1797600000,PONS,long_lt,0.5000,1.0000,1,1,exec_book,\n"
            "1797600060,XYZ,long_lt,2.5000,2.0000,1,1,market_ref,\n"
            "1797600120,BTC,long_lt,0.0100,-0.1000,0,0,exec_book,\n")
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.candidate_exec_conditioned_count, 1)
        self.assertEqual(s.candidate_unconditioned_count, 1)
        self.assertEqual(s.qualified_exec_conditioned_count, 1)
        self.assertEqual(s.qualified_unconditioned_count, 1)
        self.assertEqual(s.promotion_candidate_count, 1)
        self.assertEqual(s.qualified_exec_basis,
                         {"exec_book": 1, "market_ref": 1})
        self.assertAlmostEqual(s.max_net_exec_conditioned_pct, 1.0)
        self.assertAlmostEqual(s.max_net_unconditioned_pct, 2.0)
        self.assertAlmostEqual(s.apparent_edge_sum, 1.95)
        self.assertAlmostEqual(s.capturable_edge_sum, 0.65)
        self.assertAlmostEqual(s.capturable_ratio_pct, 100 / 3, places=3)
        self.assertEqual(s.edge_sum_unit, "USD")
        self.assertIn("PROMOTION_CANDIDATE", s.exception_reasons())

    def test_raw_spread_gt5_exit_check_excluded_from_promotion(self):
        # pool_quote でも |raw|>5% は EXIT_CHECK_REQUIRED:
        # 昇格候補・取得可能分に入れない（出口確認が先）
        exp = make_exp(self.root, "020-solana-fixed-vs-dlmm-vol-fee",
            "timestamp,best_direction,raw_spread_pct,roundtrip_net_pct,"
            "start_usdc,candidate,qualified,source_type,error\n"
            "1797600000,a,6.0000,5.0000,65,1,1,pool_quote,\n"
            "1797600015,a,-7.0000,0.1000,65,1,0,pool_quote,\n"
            "1797600030,a,0.5000,0.2000,65,1,1,pool_quote,\n")
        s = S.summarize_experiment(exp, self.today)
        self.assertEqual(s.raw_spread_gt5_count, 2)
        self.assertAlmostEqual(s.raw_spread_max_abs_pct, 7.0)
        self.assertIn("EXIT_CHECK_REQUIRED", s.exit_check_detail)
        self.assertEqual(s.qualified_exit_check_count, 1)
        self.assertEqual(s.promotion_candidate_count, 1)  # 正常行のみ
        # 板合計は候補3行分、取得可能は正常な条件付け合格1行 (0.2%×$65)
        self.assertAlmostEqual(s.capturable_edge_sum, 0.13)
        self.assertIn("EXIT_CHECK_REQUIRED", s.exception_reasons())
        row = s.to_row()
        self.assertEqual(row["exit_check_required"], 1)

    def test_candidate_only_omitted_provisional_qualified_kept(self):
        # 候補のみは省略、market_ref 合格は仮昇格として例外表示に残す
        exp = make_exp(self.root, "015-weekend-perp-spot-fr",
            "timestamp,symbol,raw_spread_pct,roundtrip_net_pct,"
            "candidate_net,qualified,source_type,error\n"
            "1797600000,PURR,0.9000,0.3000,1,0,market_ref,\n")
        s = S.summarize_experiment(exp, self.today)
        self.assertFalse(s.is_exception())
        exp2 = make_exp(self.root, "013-pendle-pt-yt-discount",
            "timestamp,target,raw_spread_pct,net_pct,start_usdc,"
            "qualified,source_type,error\n"
            "1797600000,pt-a,0.9000,0.5000,65,1,aggregator_best,\n")
        s2 = S.summarize_experiment(exp2, self.today)
        self.assertEqual(s2.promotion_candidate_count, 0)
        self.assertIn("PROVISIONAL_QUALIFIED", s2.exception_reasons())

    def test_silent_stop_and_failfast_reached(self):
        exp = make_exp(self.root, "011-lrt-lst-discount",
            "timestamp,pair,net_discount_pct,qualified,error\n"
            "1797600000,weETH/ETH,-0.0500,0,\n")
        # now 未指定では無言停止を判定しない（古いCSVの誤判定防止）
        s = S.summarize_experiment(exp, self.today)
        self.assertFalse(s.silent_stop)
        self.assertIsNone(s.last_row_age_h)
        # 最終行から7時間後（閾値 max(6h, 300s×20=1.7h)=6h）→ 無言停止疑い
        s = S.summarize_experiment(exp, self.today,
                                   now_ts=1797600000 + 7 * 3600)
        self.assertTrue(s.silent_stop)
        self.assertAlmostEqual(s.last_row_age_h, 7.0)
        self.assertIn("SILENT_STOP", s.exception_reasons())
        # Fail Fast 到達（007: 起算12-19+2日=12-21、当日で残0）
        exp7 = make_exp(self.root, "007-sonic-unichain-pool-gap",
            "timestamp,target,net_pct,qualified,error\n"
            "1797600000,t,-0.1000,0,\n")
        s7 = S.summarize_experiment(exp7, date(2026, 12, 21))
        self.assertEqual(s7.fail_fast_remaining_days, 0)
        self.assertIn("FAILFAST_REACHED", s7.exception_reasons())

    def test_board_liquidity_at_max_net_and_jpy_edge(self):
        exp = make_exp(self.root, "007-sonic-unichain-pool-gap",
            "timestamp,target,net_pct,reserve_usd,qualified,error\n"
            "1797600000,t,0.1000,100000,0,\n"
            "1797600060,t,0.5000,6500,0,\n")
        s = S.summarize_experiment(exp, self.today)
        self.assertAlmostEqual(s.board_liquidity_usd_at_max_net, 6500)
        self.assertEqual(s.liquidity_basis, "reserve_usd")
        self.assertAlmostEqual(s.notional_vs_liquidity_pct, 1.0)  # $65/$6500
        # exp-002 は円建て: 板合計=候補行の net_jpy 合計、
        # 取得可能=persist再測（条件付け）合格行のみ
        exp2 = make_exp(self.root, "002-cex-gap",
            "timestamp,direction,net_gap_pct_10k,net_jpy_10k,"
            "persist_10s_net_pct,error\n"
            "1797600000,d,0.0500,5.0,0.0200,\n"
            "1797600005,d,0.0300,3.0,-0.0100,\n")
        s2 = S.summarize_experiment(exp2, self.today)
        self.assertEqual(s2.edge_sum_unit, "JPY")
        self.assertAlmostEqual(s2.apparent_edge_sum, 8.0)
        self.assertAlmostEqual(s2.capturable_edge_sum, 5.0)
        self.assertAlmostEqual(s2.capturable_ratio_pct, 62.5)

    def test_mixed_source_type_is_unconditioned(self):
        # pool_quote+market_ref は弱い側に倒す（片レグ未執行価格）
        conditioned, basis = S.exec_condition(
            {"source_type": "pool_quote+market_ref"})
        self.assertFalse(conditioned)
        self.assertEqual(basis, "pool_quote+market_ref")
        conditioned, _ = S.exec_condition({"back_weth": "0.04"})
        self.assertTrue(conditioned)  # 出口quote実測
        conditioned, basis = S.exec_condition({})
        self.assertFalse(conditioned)
        self.assertEqual(basis, "unconditioned")


if __name__ == "__main__":
    unittest.main()
