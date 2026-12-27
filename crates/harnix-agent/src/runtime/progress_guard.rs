//! 复杂长任务执行护栏：多语言错误摘要提取、编辑-报错振荡（Thrashing）检测、
//! 未完成计划收尾防提前放弃，以及跨压缩防失忆失败记录。

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};

use super::PlanStep;

const MAX_FAILURE_NOTES: usize = 6;
const MAX_DIGEST_LINES: usize = 8;

/// 去除终端 ANSI CSI 转义序列（如 `\x1b[1;31m`），严格按 CSI 参数字节范围（0x20..=0x3F）
/// 与终结字节（0x40..=0x7E）扫描，遇到残缺序列紧跟 UTF-8 中文时既不 panic 也不误吞正文；无转义字符时零分配借用原串。
fn strip_ansi_csi(s: &str) -> Cow<'_, str> {
    if !s.contains('\x1b') {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let mut last = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            out.push_str(&s[last..i]);
            i += 2;
            while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            last = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&s[last..]);
    Cow::Owned(out)
}

/// 清洗单行终端输出：剥离 ANSI 转义序列，并处理 PTY 进度条残留的裸 `\r` 覆盖段。
fn clean_terminal_line(raw: &str) -> String {
    let stripped = strip_ansi_csi(raw);
    let visible = if stripped.contains('\r') {
        stripped
            .rsplit('\r')
            .find(|seg| !seg.trim().is_empty())
            .unwrap_or("")
    } else {
        stripped.as_ref()
    };
    visible.trim().to_string()
}

/// 从编译/测试失败输出中提取的结构化错误摘要与去噪指纹。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FailureDigest {
    /// 标准化错误指纹（用于跨轮识别“改完仍是同一个根因错误”）。
    pub fingerprint: String,
    /// 提取出的核心报错与失败用例行（最多 8 行）。
    pub key_lines: Vec<String>,
}

impl FailureDigest {
    pub fn format_block(&self) -> String {
        format!(
            "<failure_digest>\n核心报错摘要（优先定位以下首因，勿被后续连带报错带偏）：\n{}\n</failure_digest>",
            self.key_lines
                .iter()
                .map(|l| format!("- {l}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }

    pub fn one_line_summary(&self) -> String {
        self.key_lines
            .first()
            .cloned()
            .unwrap_or_else(|| self.fingerprint.clone())
    }
}

/// 从 Rust / Go / TS / JS / Python 等构建或测试输出中抽取高信噪比首因错误与指纹。
pub(super) fn extract_failure_digest(raw_output: &str) -> Option<FailureDigest> {
    let mut key_lines: Vec<String> = Vec::new();
    let mut fp_parts: Vec<String> = Vec::new();

    let lines: Vec<String> = raw_output.lines().map(clean_terminal_line).collect();
    for (idx, trimmed) in lines.iter().enumerate() {
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        let is_high_signal =
            // Rust compiler & test runner
            trimmed.starts_with("error[E")
                || trimmed.starts_with("error:")
                || trimmed.starts_with("panicked at ")
                || trimmed.contains("panicked at ")
                || (trimmed.starts_with("test ") && trimmed.ends_with("... FAILED"))
                || trimmed.starts_with("assertion ")
                // Go compiler, panic & test runner
                || trimmed.starts_with("--- FAIL:")
                || trimmed.starts_with("FAIL\t")
                || trimmed.starts_with("panic:")
                || (trimmed.contains(".go:") && (low.contains("undefined:") || low.contains("cannot use") || low.contains("syntax error")))
                // C / C++ / Swift / Kotlin / general compiler error
                || low.contains(": error:")
                // TypeScript / JavaScript / Vitest / Jest / npm
                || trimmed.contains("error TS")
                || trimmed.starts_with("FAIL ")
                || trimmed.starts_with("npm ERR!")
                || trimmed.starts_with("npm error")
                || low.starts_with("fatal:")
                || low.starts_with("typeerror:")
                || low.starts_with("referenceerror:")
                || low.starts_with("syntaxerror:")
                || low.starts_with("assertionerror")
                // Python / pytest
                || trimmed.starts_with("FAILED ")
                || trimmed.starts_with("E   ")
                || low.starts_with("importerror:")
                || low.starts_with("modulenotfounderror:")
                || low.starts_with("attributeerror:")
                || low.starts_with("valueerror:")
                || low.starts_with("keyerror:")
                || low.starts_with("runtimeerror:")
                || low.starts_with("indexerror:")
                || low.starts_with("nameerror:");

        if !is_high_signal {
            continue;
        }
        // 过滤 Rust 汇总行（如 "error: could not compile ..."），保留真正具体错误
        if trimmed.starts_with("error: could not compile")
            || trimmed.starts_with("error: aborting due to")
            || trimmed.starts_with("error: test failed, to rerun pass")
        {
            continue;
        }
        let clipped: String = trimmed.chars().take(200).collect();
        if !key_lines.contains(&clipped) {
            key_lines.push(clipped.clone());
            // 若下一行是 Rust 源码位置 `--> src/foo.rs:12:5`，一并带上方便直接定位
            if key_lines.len() < MAX_DIGEST_LINES
                && let Some(next) = lines.get(idx + 1).map(|l| l.trim())
                && next.starts_with("--> ")
            {
                let loc: String = next.chars().take(160).collect();
                if !key_lines.contains(&loc) {
                    key_lines.push(loc);
                }
            }
            if fp_parts.len() < 3 {
                fp_parts.push(normalize_error_fingerprint(&clipped));
            }
            if key_lines.len() >= MAX_DIGEST_LINES {
                break;
            }
        }
    }

    if key_lines.is_empty() {
        return None;
    }
    let fingerprint = fp_parts.join(" | ");
    Some(FailureDigest {
        fingerprint,
        key_lines,
    })
}

/// 去除易变行号/列号与多余空白，使同类错误在修改其他行后仍映射到同一指纹。
fn normalize_error_fingerprint(line: &str) -> String {
    let mut out = String::with_capacity(line.len().min(120));
    let mut in_digits = false;
    for ch in line.chars().take(140) {
        if ch.is_ascii_digit() {
            if !in_digits {
                out.push('#');
                in_digits = true;
            }
        } else {
            in_digits = false;
            out.push(ch.to_ascii_lowercase());
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 检查 `task_plan` 是否仍有未完成步骤；若全部完成或计划为空则返回 `None`。
pub(super) fn check_unfinished_plan_steps(plan: &[PlanStep]) -> Option<String> {
    if plan.is_empty() {
        return None;
    }
    let remaining: Vec<String> = plan
        .iter()
        .filter(|s| matches!(s.status.as_str(), "pending" | "in_progress"))
        .map(|s| format!("- [{}] {} ({})", s.id, s.title, s.status))
        .collect();
    if remaining.is_empty() {
        return None;
    }
    Some(format!(
        "[任务计划未收尾提醒] 当前 `task_plan` 中仍有 {} 项未完成步骤：\n{}\n\
        请继续推进剩余步骤；如果步骤实际已完成，请用 `task_plan` 更新状态；若遇到客观阻塞无法继续，请明确说明阻塞原因与已完成进度。",
        remaining.len(),
        remaining.join("\n")
    ))
}

/// 单轮复杂长任务的停滞/振荡检测与失败记忆追踪器。
#[derive(Debug, Default)]
pub(super) struct ProgressWatchdog {
    last_error_fp: Option<String>,
    same_error_streak: u32,
    last_failed_tool: Option<String>,
    same_tool_fail_streak: u32,
    file_edit_counts: HashMap<String, u32>,
    recent_failure_notes: VecDeque<String>,
}

impl ProgressWatchdog {
    /// 用户运行中插话纠偏时重置连续失败与编辑振荡计数，但保留 `recent_failure_notes` 供后续压缩参考。
    pub fn reset_streaks(&mut self) {
        self.last_error_fp = None;
        self.same_error_streak = 0;
        self.last_failed_tool = None;
        self.same_tool_fail_streak = 0;
        self.file_edit_counts.clear();
    }

    /// 记录工具成功或失败，返回可选的结构化纠偏提示（附加到工具输出末尾）。
    pub fn observe_tool_outcome(
        &mut self,
        tool_name: &str,
        is_error: bool,
        exit_code: Option<i32>,
        output: &str,
        written_paths: &[String],
        verification_failing: bool,
    ) -> Option<String> {
        let effective_failed = is_error || exit_code.is_some_and(|c| c != 0);
        let proc_succeeded = !is_error && exit_code == Some(0);
        let mut hints: Vec<String> = Vec::new();

        // 1. 追踪单文件高频反复修改（编辑抖动）
        if !effective_failed && !written_paths.is_empty() {
            let mut churned = Vec::new();
            for path in written_paths {
                let c = self.file_edit_counts.entry(path.clone()).or_insert(0);
                *c = c.saturating_add(1);
                if *c >= 4 && verification_failing {
                    churned.push(format!("{path}（已连续修改 {c} 次）"));
                }
            }
            if !churned.is_empty() {
                hints.push(format!(
                    "[防振荡提示] {} 且验证仍未通过。建议先调用 `git_diff` 审视当前全部改动，确认修改层级与整体思路无误，避免局部叠补丁。",
                    churned.join("、")
                ));
            }
        }

        // 2. 追踪同一类工具连续失败（即使参数有微调，弥补精确签名 loop_guard 的盲区）
        if effective_failed {
            if self.last_failed_tool.as_deref() == Some(tool_name) {
                self.same_tool_fail_streak = self.same_tool_fail_streak.saturating_add(1);
            } else {
                self.last_failed_tool = Some(tool_name.to_string());
                self.same_tool_fail_streak = 1;
            }
            if self.same_tool_fail_streak >= 3 {
                let advice = match tool_name {
                    "fs_edit" | "fs_multi_edit" | "apply_patch" => {
                        "请先用 `fs_read` 重新核对目标行上下文，再采用精确替换或改用 `apply_patch` / `fs_write`。"
                    }
                    "proc_exec" | "proc_start" | "proc_wait" | "proc_poll" => {
                        "请先定位首条编译/测试报错根因，改跑单个受影响包或单条测试复现，不要盲目重复全量构建。"
                    }
                    _ => "请换一种工具或先读取现场上下文后再尝试，不要重复同类失败调用。",
                };
                hints.push(format!(
                    "[连续失败纠偏] 工具 `{tool_name}` 已连续失败 {} 次。{advice}",
                    self.same_tool_fail_streak
                ));
            }
        } else if !matches!(tool_name, "proc_exec" | "proc_wait" | "proc_poll") || proc_succeeded {
            self.last_failed_tool = None;
            self.same_tool_fail_streak = 0;
        }

        // 3. 针对构建/测试命令失败提取 `<failure_digest>` 并检测“改完仍是同一根因错误”
        if effective_failed && matches!(tool_name, "proc_exec" | "proc_wait" | "proc_poll") {
            let structured = extract_failure_digest(output);
            let (fp, summary_line) = if let Some(ref digest) = structured {
                if output.len() > 1_500 && !output.contains("<failure_digest>") {
                    hints.insert(0, digest.format_block());
                }
                (digest.fingerprint.clone(), digest.one_line_summary())
            } else {
                // 非编译/测试类 shell 错误（如 command not found / 权限拒绝）也纳入失败记忆与同类错误去重
                let fallback_line = output
                    .lines()
                    .map(clean_terminal_line)
                    .find(|l| {
                        !l.is_empty()
                            && !l.starts_with("bg_id=")
                            && !l.starts_with("command=")
                            && !l.starts_with("running=")
                            && !l.starts_with("exit_code=")
                            && !l.starts_with("timed_out=")
                            && !l.starts_with("matched_pattern=")
                            && !l.starts_with("elapsed_ms=")
                            && !l.starts_with("total_bytes=")
                            && !l.starts_with("---")
                    })
                    .unwrap_or_else(|| "命令非零退出".to_string())
                    .chars()
                    .take(180)
                    .collect::<String>();
                (normalize_error_fingerprint(&fallback_line), fallback_line)
            };
            self.push_failure_note(format!("{tool_name} 失败: {summary_line}"));
            if self.last_error_fp.as_deref() == Some(fp.as_str()) {
                self.same_error_streak = self.same_error_streak.saturating_add(1);
            } else {
                self.last_error_fp = Some(fp);
                self.same_error_streak = 1;
            }
            if self.same_error_streak >= 2 {
                hints.push(format!(
                    "<stagnation_warning>\n同一根因报错已连续出现 {} 次。请停止继续微调同一处代码：\n\
                    1. 用 `fs_read` 或 `lsp_navigate` 核对上下游调用方与真实类型签名；\n\
                    2. 检查是否改错了抽象层级（例如改了调用端而非被调端）；\n\
                    3. 必要时先用 `git_diff` 审视已做修改，确定新方案后再改。\n</stagnation_warning>",
                    self.same_error_streak
                ));
            }
        } else if proc_succeeded && matches!(tool_name, "proc_exec" | "proc_wait" | "proc_poll") {
            // 一次构建/测试明确退出码为 0 后，清空同类错误计数与单文件编辑振荡计数
            self.last_error_fp = None;
            self.same_error_streak = 0;
            self.file_edit_counts.clear();
        }

        if hints.is_empty() {
            None
        } else {
            Some(format!("\n\n{}", hints.join("\n\n")))
        }
    }

    fn push_failure_note(&mut self, note: String) {
        if self.recent_failure_notes.back().map(String::as_str) == Some(note.as_str()) {
            return;
        }
        if self.recent_failure_notes.len() >= MAX_FAILURE_NOTES {
            self.recent_failure_notes.pop_front();
        }
        self.recent_failure_notes.push_back(note);
    }

    /// 供上下文压缩注入的近期失败根因列表，防止长任务压缩后重踩旧坑。
    pub fn recent_failure_notes(&self) -> Vec<String> {
        self.recent_failure_notes.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_digest_extracts_rust_and_pytest_root_errors() {
        let rust_log = "\
   Compiling harnix-agent v0.3.1
warning: unused variable: `x`
error[E0308]: mismatched types
  --> crates/harnix-agent/src/index.rs:142:21
   |
142 |     let x: u32 = \"oops\";
   |                  ^^^^^^ expected `u32`, found `&str`
error: could not compile `harnix-agent` (lib) due to 1 previous error
";
        let digest = extract_failure_digest(rust_log).expect("should extract rust error");
        assert!(digest.key_lines[0].contains("error[E0308]"));
        assert!(
            digest
                .key_lines
                .iter()
                .any(|l| l.contains("--> crates/harnix-agent/src/index.rs:142:21"))
        );
        assert!(
            !digest
                .key_lines
                .iter()
                .any(|l| l.contains("could not compile"))
        );

        let py_log = "FAILED tests/test_auth.py::test_token_expiry - AssertionError: expected 401\nE   AssertionError: expected 401\n";
        let py_digest = extract_failure_digest(py_log).expect("should extract pytest error");
        assert!(py_digest.key_lines[0].contains("FAILED tests/test_auth.py"));
    }

    #[test]
    fn watchdog_detects_repeated_root_error_and_unfinished_plan() {
        let mut wd = ProgressWatchdog::default();
        let long_err = format!(
            "{}\nerror[E0308]: mismatched types\n  --> src/lib.rs:12:5\n",
            "warning: noise line\n".repeat(120)
        );
        let h1 = wd
            .observe_tool_outcome("proc_exec", true, Some(101), &long_err, &[], true)
            .expect("first long failure emits digest");
        assert!(h1.contains("<failure_digest>"));
        assert!(!h1.contains("<stagnation_warning>"));

        // 后台进程仍在运行（exit_code=None）不应误清错误连续计数
        assert!(
            wd.observe_tool_outcome("proc_wait", false, None, "running=true", &[], true)
                .is_none()
        );

        // 后台等待完成但非零退出码（is_error=false, exit_code=Some(101)）仍应识别为同一根因失败
        let long_err2 = format!(
            "{}\nerror[E0308]: mismatched types\n  --> src/lib.rs:18:5\n",
            "warning: noise line\n".repeat(120)
        );
        let h2 = wd
            .observe_tool_outcome("proc_wait", false, Some(101), &long_err2, &[], true)
            .expect("second same root error via proc_wait exit_code!=0 emits stagnation warning");
        assert!(h2.contains("<stagnation_warning>"));
        assert!(!wd.recent_failure_notes().is_empty());

        // Rust 测试标准 panic 行 `thread '...' panicked at ...` 也能提取
        let panic_log = "running 1 test\nthread 'auth::tests::token_check' panicked at src/auth.rs:42:9:\nassertion `left == right` failed\n";
        let panic_digest = extract_failure_digest(panic_log).expect("should extract rust panic");
        assert!(panic_digest.key_lines[0].contains("panicked at src/auth.rs:42:9"));

        // 明确退出码为 0 的构建/测试通过后应清空连续报错和编辑抖动计数
        for _ in 0..4 {
            let _ = wd.observe_tool_outcome(
                "fs_edit",
                false,
                None,
                "ok",
                &["src/lib.rs".to_string()],
                true,
            );
        }
        assert!(
            wd.observe_tool_outcome("proc_exec", false, Some(0), "ok", &[], false)
                .is_none()
        );
        assert!(
            wd.observe_tool_outcome(
                "fs_edit",
                false,
                None,
                "ok",
                &["src/lib.rs".to_string()],
                true,
            )
            .is_none(),
            "passing verification should reset per-file edit churn counter"
        );
        wd.reset_streaks();
        assert!(
            !wd.recent_failure_notes().is_empty(),
            "reset_streaks preserves historical failure notes for compaction"
        );

        // 非编译类 shell 错误连续 2 次也应触发停滞警告并记入失败记忆
        let shell_err = "bash: custom_tool: command not found";
        assert!(
            wd.observe_tool_outcome("proc_exec", true, Some(127), shell_err, &[], false)
                .is_none()
        );
        let h_shell = wd
            .observe_tool_outcome("proc_exec", true, Some(127), shell_err, &[], false)
            .expect("repeated shell failure should trigger stagnation warning");
        assert!(h_shell.contains("<stagnation_warning>"));
        assert!(
            wd.recent_failure_notes()
                .iter()
                .any(|n| n.contains("command not found"))
        );

        // Go panic 与 C/C++ 编译错误均能抽取
        let go_panic = extract_failure_digest("panic: runtime error: index out of range [3]")
            .expect("go panic");
        assert!(go_panic.key_lines[0].contains("panic: runtime error"));
        let clang_err =
            extract_failure_digest("src/main.c:12:5: error: use of undeclared identifier 'x'")
                .expect("clang error");
        assert!(clang_err.key_lines[0].contains("src/main.c:12:5: error:"));

        // 带 ANSI 颜色转义码的编译输出同样能准确抽取首因报错和源码位置
        let ansi_rust = "\x1b[1;31merror[E0308]\x1b[0m: mismatched types\n  \x1b[1;34m--> \x1b[0msrc/main.rs:9:12\n";
        let ansi_digest = extract_failure_digest(ansi_rust).expect("ansi rust error");
        assert_eq!(ansi_digest.key_lines[0], "error[E0308]: mismatched types");
        assert!(
            ansi_digest
                .key_lines
                .iter()
                .any(|l| l == "--> src/main.rs:9:12"),
            "ansi_digest={ansi_digest:?}"
        );

        // 残缺 CSI 序列紧跟 UTF-8 中文不 panic、不误吞中文，且 PTY 裸 \r 进度条不遮挡真实报错
        assert_eq!(strip_ansi_csi("\x1b[1;31中文提示"), "中文提示");
        let cr_line = "   Compiling foo v0.1.0\r\x1b[31merror[E0425]\x1b[0m: cannot find value `x`";
        let cr_digest = extract_failure_digest(cr_line).expect("cr progress bar error");
        assert_eq!(
            cr_digest.key_lines[0],
            "error[E0425]: cannot find value `x`"
        );

        let plan = vec![
            PlanStep {
                id: "1".into(),
                title: "排查根因".into(),
                status: "completed".into(),
                note: String::new(),
            },
            PlanStep {
                id: "2".into(),
                title: "修复核心逻辑并补测试".into(),
                status: "in_progress".into(),
                note: String::new(),
            },
        ];
        let reminder = check_unfinished_plan_steps(&plan).expect("should detect unfinished step");
        assert!(reminder.contains("修复核心逻辑并补测试"));
    }
}
