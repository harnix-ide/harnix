"""验证单次就绪时间和多次采样的 P95。"""

import unittest

from measure import summary


class StartupSummaryTests(unittest.TestCase):
    def test_one_run_shows_ready_time(self):
        self.assertEqual(summary("lite", [859.44]), "lite n 1 ready(ms) 859.44")

    def test_multiple_runs_use_nearest_rank_p95(self):
        values = list(range(20, 0, -1))
        self.assertEqual(summary("full", values), "full n 20 P95(ms) 19")


if __name__ == "__main__":
    unittest.main()
