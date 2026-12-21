"""先检查每份任务确实会失败，再用原始实现校验判分结果。"""

import tempfile
import unittest
from pathlib import Path

import bench


class BenchTests(unittest.TestCase):
    def test_bad_and_original_sources(self):
        for case in bench.CASES:
            with self.subTest(case=case), tempfile.TemporaryDirectory() as temp:
                root = Path(temp) / case
                bench.prepare(case, root)
                result = bench.check(case, root)
                self.assertFalse(result["passed"])
                self.assertEqual(result["stage"], "compile" if case == "type" else "test")
                (root / "src/lib.rs").write_text(bench.original(), encoding="utf-8")
                self.assertTrue(bench.check(case, root)["passed"])

    def test_reject_reused_directory_and_tampered_tests(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "new"
            bench.prepare("utf16", root)
            with self.assertRaises(FileExistsError):
                bench.prepare("utf16", root)
            path = root / "src/lib.rs"
            path.write_text(bench.original().replace("#[test]", "#[ignore]"), encoding="utf-8")
            self.assertEqual(bench.check("utf16", root)["stage"], "scope")
