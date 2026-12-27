//! 文件修改后自动回灌 LSP 诊断（参考 OpenCode / Claude Code 实时诊断闭环）。
//!
//! 关键约束：
//! - 仅在文件真正落盘后（`allows_direct_write`）且挂载了 `LspBridge` 时触发，绝不阻断写盘成功状态；
//! - 只抓取源码文件（Rust / Go / TS / JS / Python），单次最多检查 3 个改动文件，总限时 2.5s；
//! - 与同一任务内该文件的上一次诊断基线做差分，优先突出**本次改动新引入的 Error 级报错**，不刷屏已有 Warning。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use super::AgentLspBridge;

const MAX_FILES_PER_EDIT: usize = 3;
const MAX_DIAGNOSTICS_REPORTED: usize = 15;
const PER_FILE_TIMEOUT_MS: u64 = 1_500;
const TOTAL_BUDGET_MS: u64 = 2_500;

/// 单条标准化诊断键，用于编辑前后差分判断新增错误。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiagnosticEntry {
    pub severity: String,
    pub location: String,
    pub message: String,
    pub raw_line: String,
}

/// 每任务/每文件的编辑后诊断基线追踪器。
#[derive(Debug, Default)]
pub struct EditDiagnosticsTracker {
    /// `rel_path -> 上一次已知诊断集合（仅存 error 级键值，避免告警噪声）`
    baseline_errors: HashMap<String, HashSet<String>>,
}

impl EditDiagnosticsTracker {
    fn normalize_rel_path(rel_path: &str) -> String {
        let mut norm = rel_path.trim().replace('\\', "/");
        while let Some(stripped) = norm.strip_prefix("./") {
            norm = stripped.to_string();
        }
        norm
    }

    /// 判断相对路径是否属于本机 LSP 支持的源码文件。
    pub fn is_lsp_supported_path(rel_path: &str) -> bool {
        let lower = rel_path.trim().to_ascii_lowercase();
        lower.ends_with(".rs")
            || lower.ends_with(".go")
            || lower.ends_with(".ts")
            || lower.ends_with(".tsx")
            || lower.ends_with(".mts")
            || lower.ends_with(".cts")
            || lower.ends_with(".js")
            || lower.ends_with(".jsx")
            || lower.ends_with(".mjs")
            || lower.ends_with(".cjs")
            || lower.ends_with(".py")
            || lower.ends_with(".pyi")
    }

    /// 在文件写盘前可选预热基线（仅在尚未记录过该文件基线时触发，限时 400ms，不拖慢写盘）。
    pub async fn prime_baseline_if_missing(
        &mut self,
        bridge: &dyn AgentLspBridge,
        workspace_root: &Path,
        rel_paths: &[String],
    ) {
        for raw_rel in rel_paths.iter().take(MAX_FILES_PER_EDIT * 2) {
            let rel = Self::normalize_rel_path(raw_rel);
            if !Self::is_lsp_supported_path(&rel) || self.baseline_errors.contains_key(&rel) {
                continue;
            }
            if !workspace_root.join(&rel).is_file() {
                continue;
            }
            if let Ok(Ok(raw)) = tokio::time::timeout(
                Duration::from_millis(400),
                bridge.query_diagnostics(workspace_root, &rel),
            )
            .await
            {
                let entries = parse_diagnostic_lines(&raw);
                let keys: HashSet<String> = entries
                    .into_iter()
                    .filter(|e| e.severity == "error")
                    .map(|e| format!("{}::{}", e.location, e.message))
                    .collect();
                self.baseline_errors.insert(rel, keys);
            }
        }
    }

    /// 写盘后采集受影响文件的 LSP Error 诊断并计算新增项；无报错或超时则返回 `None`。
    pub async fn collect_after_edit(
        &mut self,
        bridge: &dyn AgentLspBridge,
        workspace_root: &Path,
        written_paths: &[String],
    ) -> Option<String> {
        let mut unique_paths: Vec<String> = Vec::new();
        for p in written_paths {
            let norm = Self::normalize_rel_path(p);
            if !Self::is_lsp_supported_path(&norm) {
                continue;
            }
            if !workspace_root.join(&norm).is_file() {
                // 文件已被删除时清理其历史基线，不再向 LSP 查询不存在的路径
                self.baseline_errors.remove(&norm);
                continue;
            }
            if !unique_paths.contains(&norm) {
                unique_paths.push(norm);
            }
        }
        if unique_paths.is_empty() {
            return None;
        }
        unique_paths.truncate(MAX_FILES_PER_EDIT);

        let deadline = tokio::time::Instant::now() + Duration::from_millis(TOTAL_BUDGET_MS);
        let mut new_errors: Vec<String> = Vec::new();
        let mut existing_errors: Vec<String> = Vec::new();

        for rel in unique_paths {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = (deadline - now).min(Duration::from_millis(PER_FILE_TIMEOUT_MS));
            let Ok(Ok(raw)) =
                tokio::time::timeout(remaining, bridge.query_diagnostics(workspace_root, &rel))
                    .await
            else {
                continue;
            };
            let parsed = parse_diagnostic_lines(&raw);
            let error_entries: Vec<DiagnosticEntry> = parsed
                .into_iter()
                .filter(|e| e.severity == "error")
                .collect();
            let prev = self.baseline_errors.get(&rel);
            let mut next_keys = HashSet::with_capacity(error_entries.len());
            for entry in error_entries {
                let key = format!("{}::{}", entry.location, entry.message);
                let is_new = prev.is_none_or(|p| !p.contains(&key));
                if is_new {
                    new_errors.push(entry.raw_line);
                } else {
                    existing_errors.push(entry.raw_line);
                }
                next_keys.insert(key);
            }
            self.baseline_errors.insert(rel, next_keys);
        }

        if new_errors.is_empty() && existing_errors.is_empty() {
            return None;
        }

        let mut lines = Vec::new();
        if !new_errors.is_empty() {
            let total_new = new_errors.len();
            lines.push(format!(
                "检测到 {total_new} 条新增 Error 级诊断（请立即修正再继续）："
            ));
            for row in new_errors.into_iter().take(MAX_DIAGNOSTICS_REPORTED) {
                lines.push(format!("- {row}"));
            }
        }
        let room = MAX_DIAGNOSTICS_REPORTED.saturating_sub(lines.len());
        if !existing_errors.is_empty() && room > 0 {
            lines.push(format!(
                "另有 {} 条文件内原有 Error 级诊断：",
                existing_errors.len()
            ));
            for row in existing_errors.into_iter().take(room.min(5)) {
                lines.push(format!("- {row}"));
            }
        }
        let mut body = lines.join("\n");
        if body.len() > 4096 {
            body.truncate(body.floor_char_boundary(4096));
            body.push_str("\n…（诊断过长已截断）");
        }
        Some(format!(
            "\n\n<lsp_diagnostics_after_edit>\n{body}\n</lsp_diagnostics_after_edit>"
        ))
    }
}

/// 解析 `DaemonLspBridge::query_diagnostics` 输出行，格式如：`[error] src/lib.rs:12:5 mismatched types (rustc)`。
pub fn parse_diagnostic_lines(raw: &str) -> Vec<DiagnosticEntry> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('[') {
            continue;
        }
        let Some(close_bracket) = trimmed.find(']') else {
            continue;
        };
        let sev = trimmed[1..close_bracket].trim().to_ascii_lowercase();
        let norm_sev = if sev.contains("error") || sev == "1" {
            "error"
        } else if sev.contains("warn") || sev == "2" {
            "warning"
        } else {
            continue;
        };
        let rest = trimmed[close_bracket + 1..].trim();
        let mut parts = rest.splitn(2, char::is_whitespace);
        let location = parts.next().unwrap_or("").trim().to_string();
        let message = parts.next().unwrap_or("").trim().to_string();
        if location.is_empty() && message.is_empty() {
            continue;
        }
        out.push(DiagnosticEntry {
            severity: norm_sev.to_string(),
            location,
            message,
            raw_line: trimmed.to_string(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoxFuture;
    use std::sync::Mutex;

    struct MockDiagBridge {
        replies: Mutex<Vec<String>>,
    }

    impl AgentLspBridge for MockDiagBridge {
        fn query_diagnostics<'a>(
            &'a self,
            _workspace_root: &'a Path,
            _rel_path: &'a str,
        ) -> BoxFuture<'a, Result<String, String>> {
            let next = self.replies.lock().unwrap().remove(0);
            Box::pin(async move { Ok(next) })
        }

        fn navigate<'a>(
            &'a self,
            _workspace_root: &'a Path,
            _rel_path: &'a str,
            _kind: &'a str,
            _line: u32,
            _col_utf16: u32,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async { Ok(String::new()) })
        }

        fn query_symbols<'a>(
            &'a self,
            _workspace_root: &'a Path,
            _query: &'a str,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async { Ok(String::new()) })
        }
    }

    #[tokio::test]
    async fn edit_diagnostics_diffs_new_errors_against_baseline_and_ignores_warnings() {
        let tmp = std::env::temp_dir().join(format!(
            "hx-edit-diag-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src/lib.rs"), "pub fn x() {}\n").unwrap();
        let bridge = MockDiagBridge {
            replies: Mutex::new(vec![
                "[error] src/lib.rs:3:1 old error (rustc)\n[warning] src/lib.rs:5:1 unused (rustc)"
                    .to_string(),
                "[error] src/lib.rs:3:1 old error (rustc)\n[error] src/lib.rs:10:4 mismatched types (rustc)\n[warning] src/lib.rs:5:1 unused (rustc)"
                    .to_string(),
            ]),
        };
        let mut tracker = EditDiagnosticsTracker::default();
        // 故意用 ./src/lib.rs 预热基线，再用 src/lib.rs 采集，验证路径归一一致
        tracker
            .prime_baseline_if_missing(
                &bridge,
                &tmp,
                &["./src/lib.rs".to_string(), "README.md".to_string()],
            )
            .await;

        let report = tracker
            .collect_after_edit(
                &bridge,
                &tmp,
                &["src/lib.rs".to_string(), "src/deleted.rs".to_string()],
            )
            .await
            .expect("should report new error");
        assert!(
            report.contains("检测到 1 条新增 Error 级诊断"),
            "report={report}"
        );
        assert!(report.contains("mismatched types"), "report={report}");
        assert!(
            report.contains("另有 1 条文件内原有 Error"),
            "report={report}"
        );
        assert!(
            !report.contains("unused"),
            "should not spam warnings: {report}"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
