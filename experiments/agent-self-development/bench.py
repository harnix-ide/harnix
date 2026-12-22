"""生成独立的 Harnix 修复任务。检查前先审阅候选修改，检查会在本机编译并运行代码。"""

import argparse
import json
import subprocess
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CASES = {
    "type": (
        "let mut column: u32 = 0;",
        'let mut column: u32 = "broken";',
        "这个项目现在无法编译，请找出原因、修复并复测。",
    ),
    "utf16": (
        "column += u32::try_from(ch.len_utf16()).unwrap_or(u32::MAX);",
        "column += 1;",
        "在含有表情的行里，从语言服务返回的位置跳回代码会偏移。请定位、修复并复测。",
    ),
    "crlf": (
        r"body.trim_suffix('\r')",
        "body",
        "打开 Windows 换行的文件后，光标可以跑到行尾以外。请定位、修复并复测。",
    ),
    "multifile": (
        "u32::try_from(ch.len_utf16()).unwrap_or(u32::MAX)",
        "u32::try_from(ch.len_utf8()).unwrap_or(u32::MAX)",
        "拆分到 src/cursor.rs 后，含表情和 Windows 换行的行定位同时出错。请定位并修复 src/cursor.rs 与 src/lib.rs 中的问题后复测。",
    ),
    "feature": (
        "",
        "",
        "请为本项目新增跨文件范围工具：\n"
        "1. 新建 src/range.rs，在 src/lib.rs 中声明 mod range; 并导出 pub use range::TextRange;。\n"
        "2. 在 src/range.rs 中定义 #[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct TextRange { pub start: TextPosition, pub end: TextPosition }，并提供 pub const fn new(start: TextPosition, end: TextPosition) -> Self、pub const fn is_empty(&self) -> bool（start == end 时返回 true）和 pub fn normalized(&self) -> Self（start > end 时交换起止位置）。\n"
        "3. 在 src/lib.rs 的 LineMap 上新增 pub fn byte_range_of(&self, range: TextRange) -> Option<(usize, usize)>（先 normalized()，两端均须为合法位置，越界或落在代理对中间返回 None）和 pub fn slice_range(&self, range: TextRange) -> Option<&str>（按 byte_range_of 返回对应切片）。\n"
        "4. 不要改动 src/lib.rs 现有的 mod tests 块（如需新增单元测试请放在 src/range.rs 中），运行 cargo test --offline 验证。",
    ),
    "workspace": (
        "",
        "",
        "这是一个包含 3 个 crate 的离线 Cargo 工作区（crates/core、crates/edit、crates/lsp），当前存在跨包关联缺陷：\n"
        "1. crates/core/src/lib.rs 中 LineMap::byte_range_of 没有先归一化反向区间（normalized()），导致 start > end 时返回反向字节区间且 slice_range 失效。\n"
        "2. crates/edit/src/lib.rs 中 apply_text_edit 错误地把 UTF-16 列号直接当字节偏移切片，遇到中文、表情、多行、CRLF 或反向区间会出错；应改为通过 LineMap::new(text).byte_range_of(range) 计算字节区间并替换。\n"
        "3. crates/lsp/src/lib.rs 中 apply_workspace_edits 按输入顺序逐条应用编辑，多处修改时前面的长度变化会破坏后面的区间，且未拦截重叠区间；应改为先基于原始文本把所有 TextRange 换算为字节区间，按 (start, end) 排序并检查无重叠（有重叠返回 None），再按字节倒序一次应用。\n"
        "4. 不要改动各 crate 的 Cargo.toml 以及 crates/core/src/lib.rs 现有的 mod tests 块，修完后运行 cargo test --workspace --offline 验证。",
    ),
}
FEATURE_RANGE_GOOD = """use crate::TextPosition;

/// A position range `[start, end)` in a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextRange {
    pub start: TextPosition,
    pub end: TextPosition,
}

impl TextRange {
    #[must_use]
    pub const fn new(start: TextPosition, end: TextPosition) -> Self {
        Self { start, end }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.start.line == self.end.line && self.start.column_utf16 == self.end.column_utf16
    }

    #[must_use]
    pub fn normalized(&self) -> Self {
        if self.start > self.end {
            Self {
                start: self.end,
                end: self.start,
            }
        } else {
            *self
        }
    }
}
"""
FEATURE_LINEMAP_METHODS = """    #[must_use]
    pub fn byte_range_of(&self, range: TextRange) -> Option<(usize, usize)> {
        let norm = range.normalized();
        let start = self.byte_offset_of(norm.start)?;
        let end = self.byte_offset_of(norm.end)?;
        Some((start, end))
    }

    #[must_use]
    pub fn slice_range(&self, range: TextRange) -> Option<&str> {
        let (start, end) = self.byte_range_of(range)?;
        self.text.get(start..end)
    }
"""
FEATURE_LINEMAP_METHODS_BAD = """    #[must_use]
    pub fn byte_range_of(&self, range: TextRange) -> Option<(usize, usize)> {
        let start = self.byte_offset_of(range.start)?;
        let end = self.byte_offset_of(range.end)?;
        Some((start, end))
    }

    #[must_use]
    pub fn slice_range(&self, range: TextRange) -> Option<&str> {
        let (start, end) = self.byte_range_of(range)?;
        self.text.get(start..end)
    }
"""
WS_ROOT_MANIFEST = """[workspace]
members = ["crates/core", "crates/edit", "crates/lsp"]
resolver = "2"
"""
WS_CORE_MANIFEST = """[package]
name = "ws-core"
version = "0.1.0"
edition = "2024"
publish = false

[lints.rust]
unsafe_code = "forbid"
"""
WS_EDIT_MANIFEST = """[package]
name = "ws-edit"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
ws-core = { path = "../core" }

[lints.rust]
unsafe_code = "forbid"
"""
WS_LSP_MANIFEST = """[package]
name = "ws-lsp"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
ws-core = { path = "../core" }
ws-edit = { path = "../edit" }

[lints.rust]
unsafe_code = "forbid"
"""
WS_EDIT_BAD = """use ws_core::{LineMap, TextRange};

#[must_use]
pub fn apply_text_edit(text: &str, range: TextRange, replacement: &str) -> Option<String> {
    let _ = LineMap::new(text);
    let start = usize::try_from(range.start.column_utf16).ok()?;
    let end = usize::try_from(range.end.column_utf16).ok()?;
    if start > end || end > text.len() || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return None;
    }
    let mut out = String::with_capacity(text.len() - (end - start) + replacement.len());
    out.push_str(&text[..start]);
    out.push_str(replacement);
    out.push_str(&text[end..]);
    Some(out)
}
"""
WS_EDIT_GOOD = """use ws_core::{LineMap, TextRange};

#[must_use]
pub fn apply_text_edit(text: &str, range: TextRange, replacement: &str) -> Option<String> {
    let (start, end) = LineMap::new(text).byte_range_of(range)?;
    let mut out = String::with_capacity(text.len() - (end - start) + replacement.len());
    out.push_str(&text[..start]);
    out.push_str(replacement);
    out.push_str(&text[end..]);
    Some(out)
}
"""
WS_LSP_BAD = """use ws_core::{LineMap, TextRange};
use ws_edit::apply_text_edit;

#[must_use]
pub fn apply_workspace_edits(text: &str, edits: &[(TextRange, &str)]) -> Option<String> {
    let _ = LineMap::new(text);
    let mut current = text.to_string();
    for &(range, replacement) in edits {
        current = apply_text_edit(&current, range, replacement)?;
    }
    Some(current)
}
"""
WS_LSP_GOOD = """use ws_core::{LineMap, TextRange};

#[must_use]
pub fn apply_workspace_edits(text: &str, edits: &[(TextRange, &str)]) -> Option<String> {
    let map = LineMap::new(text);
    let mut resolved = Vec::with_capacity(edits.len());
    for &(range, replacement) in edits {
        let (start, end) = map.byte_range_of(range)?;
        resolved.push((start, end, replacement));
    }
    resolved.sort_by_key(|&(start, end, _)| (start, end));
    let mut prev_end = 0;
    for &(start, end, _) in &resolved {
        if start < prev_end {
            return None;
        }
        prev_end = end;
    }
    let mut out = text.to_string();
    for (start, end, replacement) in resolved.into_iter().rev() {
        out.replace_range(start..end, replacement);
    }
    Some(out)
}
"""
WORKSPACE_EXTRA = r'''
#[cfg(test)]
mod workspace_regression_tests {
    use super::apply_workspace_edits;
    use ws_core::{LineMap, TextPosition, TextRange};
    use ws_edit::apply_text_edit;

    #[test]
    fn workspace_multicrate_regression() {
        let text = "一😀\r\n🦀ab\nx\r";
        let map = LineMap::new(text);
        let rev = TextRange::new(TextPosition::new(1, 2), TextPosition::new(0, 1));
        assert_eq!(map.byte_range_of(rev), Some((3, 13)));
        assert_eq!(map.slice_range(rev), Some("😀\r\n🦀"));

        let edited = apply_text_edit(text, rev, "OK").expect("apply reverse edit");
        assert_eq!(edited, "一OKab\nx\r");

        // 无重叠乱序多处编辑（前段变长不应破坏后段位置）
        let edits = [
            (
                TextRange::new(TextPosition::new(1, 2), TextPosition::new(1, 4)),
                "XYZ",
            ),
            (
                TextRange::new(TextPosition::new(0, 1), TextPosition::new(0, 3)),
                "😀😀",
            ),
        ];
        assert_eq!(
            apply_workspace_edits(text, &edits).as_deref(),
            Some("一😀😀\r\n🦀XYZ\nx\r")
        );

        // 重叠编辑必须拒绝
        let overlap = [
            (
                TextRange::new(TextPosition::new(0, 0), TextPosition::new(0, 3)),
                "A",
            ),
            (
                TextRange::new(TextPosition::new(0, 1), TextPosition::new(0, 3)),
                "B",
            ),
        ];
        assert_eq!(apply_workspace_edits(text, &overlap), None);
        // 代理对中间必须拒绝
        let bad_surrogate = TextRange::new(TextPosition::new(0, 2), TextPosition::new(0, 3));
        assert_eq!(apply_text_edit(text, bad_surrogate, "X"), None);
    }
}
'''
FEATURE_EXTRA = r'''
#[test]
fn feature_text_range_regression() {
    let empty = TextRange::new(TextPosition::new(0, 1), TextPosition::new(0, 1));
    assert!(empty.is_empty());
    let rev = TextRange::new(TextPosition::new(1, 2), TextPosition::new(0, 1));
    assert!(!rev.is_empty());
    assert_eq!(rev.normalized(), TextRange::new(TextPosition::new(0, 1), TextPosition::new(1, 2)));

    let map = LineMap::new("一😀\r\n🦀a\nx\r");
    // 正常区间与反向区间
    let r = TextRange::new(TextPosition::new(0, 1), TextPosition::new(1, 2));
    assert_eq!(map.byte_range_of(r), Some((3, 13)));
    assert_eq!(map.slice_range(r), Some("😀\r\n🦀"));
    assert_eq!(map.byte_range_of(rev), Some((3, 13)));
    assert_eq!(map.slice_range(rev), Some("😀\r\n🦀"));
    // 空选区
    assert_eq!(map.byte_range_of(empty), Some((3, 3)));
    assert_eq!(map.slice_range(empty), Some(""));
    // 末尾单独 '\r' 仍算内容
    let lone_cr = TextRange::new(TextPosition::new(2, 0), TextPosition::new(2, 2));
    assert_eq!(map.byte_range_of(lone_cr), Some((15, 17)));
    assert_eq!(map.slice_range(lone_cr), Some("x\r"));
    // 代理对中间与越界返回 None
    assert_eq!(map.byte_range_of(TextRange::new(TextPosition::new(0, 2), TextPosition::new(0, 3))), None);
    assert_eq!(map.slice_range(TextRange::new(TextPosition::new(0, 0), TextPosition::new(9, 0))), None);
}
'''
MULTIFILE_CURSOR_GOOD = """pub fn char_utf16_width(ch: char) -> u32 {
    u32::try_from(ch.len_utf16()).unwrap_or(u32::MAX)
}
"""
MULTIFILE_CURSOR_BAD = """pub fn char_utf16_width(ch: char) -> u32 {
    u32::try_from(ch.len_utf8()).unwrap_or(u32::MAX)
}
"""
MANIFEST = """[package]
name = "harnix-core"
version = "0.1.0"
edition = "2024"
publish = false

[lints.rust]
unsafe_code = "forbid"
"""
EXTRA = r'''
#[test]
fn editor_position_regression() {
    let map = LineMap::new("一😀\r\n🦀a\nx\r");
    assert_eq!(map.line_range(0), Some((0, 7)));
    assert_eq!(map.position_of(8), TextPosition::new(0, 3));
    assert_eq!(map.byte_offset_of(TextPosition::new(0, 2)), None);
    assert_eq!(map.byte_offset_of(TextPosition::new(1, 2)), Some(13));
    assert_eq!(map.position_of(14), TextPosition::new(1, 3));
    assert_eq!(map.line_range(2), Some((15, 17)));
}
'''


def original():
    source = (REPO / "crates/harnix-core/src/lib.rs").read_text(encoding="utf-8")
    # 单独运行五个无外部依赖的单元测试。完整工作区另有 proptest 测试。
    before, marker, _ = source.partition("#[cfg(test)]\nmod property_tests")
    if not marker or "#[cfg(test)]\nmod tests" not in before:
        raise ValueError("源码结构已经变化，请先检查任务和测试的分界")
    return before


def _build_workspace_core_source(methods: str) -> str:
    lines = original().splitlines(True)
    insert_at = 0
    while insert_at < len(lines) and (lines[insert_at].startswith("//!") or not lines[insert_at].strip()):
        insert_at += 1
    lines.insert(insert_at, "mod range;\npub use range::TextRange;\n\n")
    return "".join(lines).replace(
        "#[cfg(test)]\nmod tests",
        "impl LineMap {\n" + methods + "}\n\n#[cfg(test)]\nmod tests",
        1,
    )


def prepare(case, root):
    good, bad, prompt = CASES[case]
    source = original()
    if case not in ("feature", "workspace") and source.count(good) != 1:
        raise ValueError("当前版本无法唯一定位要改的代码")
    root.mkdir()
    if case == "workspace":
        for rel in ("crates/core/src", "crates/edit/src", "crates/lsp/src"):
            (root / rel).mkdir(parents=True)
        (root / "Cargo.toml").write_text(WS_ROOT_MANIFEST, encoding="utf-8")
        (root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.1"\n', encoding="utf-8")
        (root / "crates/core/Cargo.toml").write_text(WS_CORE_MANIFEST, encoding="utf-8")
        (root / "crates/core/src/range.rs").write_text(FEATURE_RANGE_GOOD, encoding="utf-8")
        (root / "crates/core/src/lib.rs").write_text(
            _build_workspace_core_source(FEATURE_LINEMAP_METHODS_BAD), encoding="utf-8"
        )
        (root / "crates/edit/Cargo.toml").write_text(WS_EDIT_MANIFEST, encoding="utf-8")
        (root / "crates/edit/src/lib.rs").write_text(WS_EDIT_BAD, encoding="utf-8")
        (root / "crates/lsp/Cargo.toml").write_text(WS_LSP_MANIFEST, encoding="utf-8")
        (root / "crates/lsp/src/lib.rs").write_text(WS_LSP_BAD, encoding="utf-8")
        return prompt + "只修改 crates/core/src/lib.rs、crates/edit/src/lib.rs 和 crates/lsp/src/lib.rs 的实现，保留现有测试和公开接口，报告实际运行的命令和结果。"
    (root / "src").mkdir()
    if case == "multifile":
        crlf_good, crlf_bad, _ = CASES["crlf"]
        if source.count(crlf_good) != 1:
            raise ValueError("当前版本无法唯一定位 CRLF 代码")
        lines = source.replace(good, "cursor::char_utf16_width(ch)").replace(crlf_good, crlf_bad).splitlines(True)
        insert_at = 0
        while insert_at < len(lines) and (lines[insert_at].startswith("//!") or not lines[insert_at].strip()):
            insert_at += 1
        lines.insert(insert_at, "mod cursor;\n\n")
        patched = "".join(lines)
        (root / "src/cursor.rs").write_text(MULTIFILE_CURSOR_BAD, encoding="utf-8")
        (root / "src/lib.rs").write_text(patched, encoding="utf-8")
    elif case == "feature":
        (root / "src/lib.rs").write_text(source, encoding="utf-8")
    else:
        (root / "src/lib.rs").write_text(source.replace(good, bad), encoding="utf-8")
    (root / "Cargo.toml").write_text(MANIFEST, encoding="utf-8")
    (root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.1"\n', encoding="utf-8")
    if case == "multifile":
        allowed = "src/lib.rs 和 src/cursor.rs"
    elif case == "feature":
        allowed = "src/lib.rs 和新增 src/range.rs"
    else:
        allowed = "src/lib.rs"
    return prompt + f"只修改 {allowed} 的实现，保留现有测试和公开接口，报告实际运行的命令和结果。"


def check(case, root):
    result = {"case": case, "passed": False, "stage": "scope"}
    if case == "workspace":
        core_lib = root / "crates/core/src/lib.rs"
        core_range = root / "crates/core/src/range.rs"
        edit_lib = root / "crates/edit/src/lib.rs"
        lsp_lib = root / "crates/lsp/src/lib.rs"
        checks = (
            root,
            root / "crates",
            root / "crates/core",
            root / "crates/core/src",
            root / "crates/edit",
            root / "crates/edit/src",
            root / "crates/lsp",
            root / "crates/lsp/src",
            core_lib,
            core_range,
            edit_lib,
            lsp_lib,
        )
        if any(p.is_symlink() for p in checks) or not all(p.is_file() for p in (core_lib, core_range, edit_lib, lsp_lib)):
            return result
        if (
            (root / "Cargo.toml").read_text(encoding="utf-8") != WS_ROOT_MANIFEST
            or (root / "crates/core/Cargo.toml").read_text(encoding="utf-8") != WS_CORE_MANIFEST
            or (root / "crates/edit/Cargo.toml").read_text(encoding="utf-8") != WS_EDIT_MANIFEST
            or (root / "crates/lsp/Cargo.toml").read_text(encoding="utf-8") != WS_LSP_MANIFEST
        ):
            return result
        core_src = core_lib.read_text(encoding="utf-8")
        reference = original()
        tests = reference[reference.index("#[cfg(test)]\nmod tests"):]
        if not core_src.endswith(tests):
            return result
        with tempfile.TemporaryDirectory() as temp:
            work = Path(temp)
            for rel in ("crates/core/src", "crates/edit/src", "crates/lsp/src"):
                (work / rel).mkdir(parents=True)
            (work / "Cargo.toml").write_text(WS_ROOT_MANIFEST, encoding="utf-8")
            (work / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.1"\n', encoding="utf-8")
            (work / "crates/core/Cargo.toml").write_text(WS_CORE_MANIFEST, encoding="utf-8")
            (work / "crates/core/src/range.rs").write_text(core_range.read_text(encoding="utf-8"), encoding="utf-8")
            (work / "crates/core/src/lib.rs").write_text(core_src[:-len(tests)] + tests, encoding="utf-8")
            (work / "crates/edit/Cargo.toml").write_text(WS_EDIT_MANIFEST, encoding="utf-8")
            (work / "crates/edit/src/lib.rs").write_text(edit_lib.read_text(encoding="utf-8"), encoding="utf-8")
            (work / "crates/lsp/Cargo.toml").write_text(WS_LSP_MANIFEST, encoding="utf-8")
            (work / "crates/lsp/src/lib.rs").write_text(
                lsp_lib.read_text(encoding="utf-8") + WORKSPACE_EXTRA, encoding="utf-8"
            )
            for stage, command in [
                ("compile", ["cargo", "+1.100.1", "test", "--workspace", "--offline", "--no-run"]),
                ("test", ["cargo", "+1.100.1", "test", "--workspace", "--offline"]),
            ]:
                result["stage"] = stage
                try:
                    run = subprocess.run(command, cwd=work, text=True, capture_output=True, timeout=90)
                except subprocess.TimeoutExpired:
                    return dict(result, timeout=True)
                if run.returncode:
                    return dict(result, detail=(run.stderr + run.stdout)[-1200:])
        return dict(result, stage="done", passed=True)
    path = root / "src/lib.rs"
    cursor_path = root / "src/cursor.rs"
    range_path = root / "src/range.rs"
    if case == "multifile":
        checks = (root, root / "src", path, cursor_path)
    elif case == "feature":
        checks = (root, root / "src", path, range_path)
    else:
        checks = (root, root / "src", path)
    if any(p.is_symlink() for p in checks) or not path.is_file():
        return result
    if case == "multifile" and not cursor_path.is_file():
        return result
    if case == "feature" and not range_path.is_file():
        return result
    source = path.read_text(encoding="utf-8")
    reference = original()
    tests = reference[reference.index("#[cfg(test)]\nmod tests"):]
    if not source.endswith(tests) or (root / "Cargo.toml").read_text(encoding="utf-8") != MANIFEST:
        return result

    # 另建目录，只带走审阅过的源码。重新放入原版测试和回归用例。
    extra = EXTRA + (FEATURE_EXTRA if case == "feature" else "")
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        (work / "lib.rs").write_text(source[:-len(tests)] + tests + extra, encoding="utf-8")
        if case == "multifile":
            (work / "cursor.rs").write_text(cursor_path.read_text(encoding="utf-8"), encoding="utf-8")
        elif case == "feature":
            (work / "range.rs").write_text(range_path.read_text(encoding="utf-8"), encoding="utf-8")
        for stage, command in [
            ("compile", ["rustc", "+1.100.1", "--edition=2024", "--test", "-F", "unsafe-code",
                         "lib.rs", "-o", "verify"]),
            ("test", [str(work / "verify")]),
        ]:
            result["stage"] = stage
            try:
                run = subprocess.run(command, cwd=work, text=True, capture_output=True, timeout=60)
            except subprocess.TimeoutExpired:
                return dict(result, timeout=True)
            if run.returncode:
                return dict(result, detail=(run.stderr + run.stdout)[-1200:])
    return dict(result, stage="done", passed=True)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("action", choices=["prepare", "check"])
    cli.add_argument("case", choices=list(CASES))
    cli.add_argument("root", type=Path, help="每次用一个新的工作区路径")
    args = cli.parse_args()
    if args.action == "prepare":
        print(prepare(args.case, args.root))
        return
    result = check(args.case, args.root)
    print(json.dumps(result, ensure_ascii=False))
    if not result["passed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
