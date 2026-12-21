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
}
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


def prepare(case, root):
    good, bad, prompt = CASES[case]
    source = original()
    if source.count(good) != 1:
        raise ValueError("当前版本无法唯一定位要改的代码")
    root.mkdir()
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
    else:
        (root / "src/lib.rs").write_text(source.replace(good, bad), encoding="utf-8")
    (root / "Cargo.toml").write_text(MANIFEST, encoding="utf-8")
    (root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.1"\n', encoding="utf-8")
    allowed = "src/lib.rs 和 src/cursor.rs" if case == "multifile" else "src/lib.rs"
    return prompt + f"只修改 {allowed} 的实现，保留现有测试和公开接口，报告实际运行的命令和结果。"


def check(case, root):
    result = {"case": case, "passed": False, "stage": "scope"}
    path = root / "src/lib.rs"
    cursor_path = root / "src/cursor.rs"
    checks = (root, root / "src", path, cursor_path) if case == "multifile" else (root, root / "src", path)
    if any(p.is_symlink() for p in checks) or not path.is_file():
        return result
    if case == "multifile" and not cursor_path.is_file():
        return result
    source = path.read_text(encoding="utf-8")
    reference = original()
    tests = reference[reference.index("#[cfg(test)]\nmod tests"):]
    if not source.endswith(tests) or (root / "Cargo.toml").read_text(encoding="utf-8") != MANIFEST:
        return result

    # 另建目录，只带走审阅过的源码。重新放入原版测试和一道组合用例。
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        (work / "lib.rs").write_text(source[:-len(tests)] + tests + EXTRA, encoding="utf-8")
        if case == "multifile":
            (work / "cursor.rs").write_text(cursor_path.read_text(encoding="utf-8"), encoding="utf-8")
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
