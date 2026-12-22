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
                expected_stage = "compile" if case == "type" else ("scope" if case == "feature" else "test")
                self.assertEqual(result["stage"], expected_stage)
                if case == "workspace":
                    (root / "crates/core/src/lib.rs").write_text(
                        bench._build_workspace_core_source(bench.FEATURE_LINEMAP_METHODS),
                        encoding="utf-8",
                    )
                    (root / "crates/edit/src/lib.rs").write_text(bench.WS_EDIT_GOOD, encoding="utf-8")
                    (root / "crates/lsp/src/lib.rs").write_text(bench.WS_LSP_GOOD, encoding="utf-8")
                elif case == "multifile":
                    (root / "src/cursor.rs").write_text(bench.MULTIFILE_CURSOR_GOOD, encoding="utf-8")
                    lines = bench.original().replace(
                        "u32::try_from(ch.len_utf16()).unwrap_or(u32::MAX)",
                        "cursor::char_utf16_width(ch)",
                    ).splitlines(True)
                    insert_at = 0
                    while insert_at < len(lines) and (lines[insert_at].startswith("//!") or not lines[insert_at].strip()):
                        insert_at += 1
                    lines.insert(insert_at, "mod cursor;\n\n")
                    (root / "src/lib.rs").write_text("".join(lines), encoding="utf-8")
                elif case == "feature":
                    (root / "src/range.rs").write_text(bench.FEATURE_RANGE_GOOD, encoding="utf-8")
                    src = bench.original()
                    lines = src.splitlines(True)
                    insert_at = 0
                    while insert_at < len(lines) and (lines[insert_at].startswith("//!") or not lines[insert_at].strip()):
                        insert_at += 1
                    lines.insert(insert_at, "mod range;\npub use range::TextRange;\n\n")
                    patched = "".join(lines).replace(
                        "#[cfg(test)]\nmod tests",
                        "impl LineMap {\n" + bench.FEATURE_LINEMAP_METHODS + "}\n\n#[cfg(test)]\nmod tests",
                        1,
                    )
                    (root / "src/lib.rs").write_text(patched, encoding="utf-8")
                else:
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
