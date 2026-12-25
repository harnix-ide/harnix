//! 进程外 `ripgrep` 全文检索服务（FR-C13 / FR-C15 / D47 / NFR-P11）。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

use harnix_protocol::{SearchMatch, SearchReq, SearchResp};
use serde_json::Value;
use tokio::process::Command;

/// 解析可用的 `rg` 可执行文件路径。
fn resolve_rg_bin() -> PathBuf {
    for candidate in ["/opt/homebrew/bin/rg", "/usr/local/bin/rg", "/usr/bin/rg"] {
        let p = Path::new(candidate);
        if p.is_file() {
            return p.to_path_buf();
        }
    }
    PathBuf::from("rg")
}

/// 将 UTF-8 行文本中指定字节偏移换算为 UTF-16 列号。
fn byte_col_to_utf16(line: &str, byte_col: usize) -> u32 {
    let mut clamped = byte_col.min(line.len());
    while clamped > 0 && !line.is_char_boundary(clamped) {
        clamped -= 1;
    }
    line[..clamped].encode_utf16().count() as u32
}

/// 执行进程外 `ripgrep` 检索，返回 0-based 行号与 UTF-16 列号命中列表。
pub async fn run_ripgrep_search(req: &SearchReq) -> Result<SearchResp, String> {
    if req.query.is_empty() {
        return Ok(SearchResp {
            matches: Vec::new(),
            truncated: false,
            elapsed_ms: 0,
        });
    }
    let root = Path::new(&req.workspace_root);
    if !root.is_dir() {
        return Err(format!("工作区目录不存在: {}", req.workspace_root));
    }

    let max_results = if req.max_results == 0 {
        500
    } else {
        req.max_results.min(20_000) as usize
    };

    let t0 = Instant::now();
    let mut cmd = Command::new(resolve_rg_bin());
    cmd.current_dir(root)
        .arg("--json")
        .arg("--line-number")
        .arg("--column")
        .arg("--color=never");

    if !req.regex {
        cmd.arg("--fixed-strings");
    }
    if req.case_sensitive {
        cmd.arg("--case-sensitive");
    } else {
        cmd.arg("--ignore-case");
    }
    if req.respect_gitignore {
        cmd.arg("--no-require-git");
    } else {
        cmd.arg("--no-ignore");
    }
    for glob in req
        .file_glob
        .split([',', ';'])
        .map(str::trim)
        .filter(|g| !g.is_empty())
    {
        cmd.arg("-g").arg(glob);
    }
    cmd.arg("--").arg(&req.query).arg(".");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = cmd.output().await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            format!("未找到 ripgrep (rg)，全局检索需要先安装 ripgrep 并让 rg 在 PATH 中可用: {err}")
        } else {
            format!("启动 ripgrep 失败: {err}")
        }
    })?;

    // rg 退出码：0=有命中，1=无命中，2=错误
    if let Some(code) = output.status.code()
        && code > 1
    {
        let err_msg = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ripgrep 执行失败(code={code}): {}", err_msg.trim()));
    }

    let mut matches = Vec::new();
    let mut truncated = false;
    let stdout = String::from_utf8_lossy(&output.stdout);
    for raw_line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<Value>(raw_line) else {
            continue;
        };
        if val.get("type").and_then(|v| v.as_str()) != Some("match") {
            continue;
        }
        let Some(data) = val.get("data") else {
            continue;
        };
        let file = data
            .pointer("/path/text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_string();
        let line_1based = data
            .get("line_number")
            .and_then(|v| v.as_u64())
            .unwrap_or(1);
        let line_0based = line_1based.saturating_sub(1) as u32;
        let line_text = data
            .pointer("/lines/text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim_end_matches(['\r', '\n'])
            .to_string();
        let byte_start = data
            .pointer("/submatches/0/start")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let col_utf16 = byte_col_to_utf16(&line_text, byte_start);

        matches.push(SearchMatch {
            file,
            line: line_0based,
            col_utf16,
            text: line_text,
        });
        if matches.len() >= max_results {
            truncated = true;
            break;
        }
    }

    Ok(SearchResp {
        matches,
        truncated,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    })
}
