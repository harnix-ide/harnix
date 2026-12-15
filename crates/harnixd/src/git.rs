//! Git 状态、提交、分支/Stash 操作与结构化 Diff/冲突引擎（FR-D1 / FR-D2 / FR-D3）。

use std::path::Path;
use std::process::Stdio;

use harnix_protocol::{
    GitActionReq, GitActionResp, GitCommitSummary, GitDiffHunk, GitDiffLine, GitDiffReq,
    GitDiffResp, GitFileDiff, GitStatusEntry, GitStatusReq, GitStatusResp,
};
use tokio::process::Command;

async fn run_git(workspace_root: &Path, args: &[&str]) -> Result<(bool, String, String), String> {
    let output = Command::new("git")
        .current_dir(workspace_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|err| format!("执行 git 失败: {err}"))?;

    let ok = output.status.success();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Ok((ok, stdout, stderr))
}

/// 查询仓库分支、ahead/behind 计数与工作树条目列表。
pub async fn handle_git_status(req: &GitStatusReq) -> Result<GitStatusResp, String> {
    let root = Path::new(&req.workspace_root);
    if !root.is_dir() {
        return Err(format!("工作区目录不存在: {}", req.workspace_root));
    }

    let (is_repo_ok, is_repo_out, _) =
        run_git(root, &["rev-parse", "--is-inside-work-tree"]).await?;
    if !is_repo_ok || is_repo_out.trim() != "true" {
        return Ok(GitStatusResp {
            branch: String::new(),
            ahead: 0,
            behind: 0,
            entries: Vec::new(),
            is_repo: false,
        });
    }

    let (ok, stdout, stderr) =
        run_git(root, &["status", "--porcelain=v2", "--branch", "-z"]).await?;
    if !ok {
        return Err(format!("git status 失败: {}", stderr.trim()));
    }

    Ok(parse_porcelain_v2_z(&stdout))
}

fn parse_porcelain_v2_z(raw: &str) -> GitStatusResp {
    let mut branch = String::from("HEAD");
    let mut ahead = 0u32;
    let mut behind = 0u32;
    let mut entries = Vec::new();

    let records: Vec<&str> = raw.split('\0').collect();
    let mut idx = 0usize;
    while idx < records.len() {
        let rec = records[idx];
        idx += 1;
        if rec.is_empty() {
            continue;
        }

        if let Some(head) = rec.strip_prefix("# branch.head ") {
            branch = head.to_string();
        } else if let Some(ab) = rec.strip_prefix("# branch.ab ") {
            for part in ab.split_whitespace() {
                if let Some(n) = part.strip_prefix('+') {
                    ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    behind = n.parse().unwrap_or(0);
                }
            }
        } else if rec.starts_with("1 ") {
            // 1 XY sub mH mI mW hH hI path
            let parts: Vec<&str> = rec.splitn(9, ' ').collect();
            if parts.len() == 9 {
                let xy = parts[1];
                let mut chars = xy.chars();
                let x = chars.next().unwrap_or('.');
                let y = chars.next().unwrap_or('.');
                entries.push(GitStatusEntry {
                    path: parts[8].to_string(),
                    staged: if x == '.' {
                        String::new()
                    } else {
                        x.to_string()
                    },
                    unstaged: if y == '.' {
                        String::new()
                    } else {
                        y.to_string()
                    },
                    conflicted: false,
                });
            }
        } else if rec.starts_with("2 ") {
            // 2 XY sub mH mI mW hH hI Xscore path\0origPath
            let parts: Vec<&str> = rec.splitn(10, ' ').collect();
            if parts.len() == 10 {
                let xy = parts[1];
                let mut chars = xy.chars();
                let x = chars.next().unwrap_or('.');
                let y = chars.next().unwrap_or('.');
                entries.push(GitStatusEntry {
                    path: parts[9].to_string(),
                    staged: if x == '.' {
                        String::new()
                    } else {
                        x.to_string()
                    },
                    unstaged: if y == '.' {
                        String::new()
                    } else {
                        y.to_string()
                    },
                    conflicted: false,
                });
            }
            // 跳过 NUL 分隔的原路径记录
            if idx < records.len() {
                idx += 1;
            }
        } else if rec.starts_with("u ") {
            // u XY sub m1 m2 m3 mW h1 h2 h3 path
            let parts: Vec<&str> = rec.splitn(11, ' ').collect();
            if parts.len() == 11 {
                let xy = parts[1];
                let mut chars = xy.chars();
                let x = chars.next().unwrap_or('U');
                let y = chars.next().unwrap_or('U');
                entries.push(GitStatusEntry {
                    path: parts[10].to_string(),
                    staged: x.to_string(),
                    unstaged: y.to_string(),
                    conflicted: true,
                });
            }
        } else if let Some(untracked) = rec.strip_prefix("? ") {
            entries.push(GitStatusEntry {
                path: untracked.to_string(),
                staged: String::new(),
                unstaged: "?".to_string(),
                conflicted: false,
            });
        }
    }

    GitStatusResp {
        branch,
        ahead,
        behind,
        entries,
        is_repo: true,
    }
}

/// 获取指定文件或整个工作区的结构化 Diff（含冲突标记检测）。
pub async fn handle_git_diff(req: &GitDiffReq) -> Result<GitDiffResp, String> {
    let root = Path::new(&req.workspace_root);
    if !root.is_dir() {
        return Err(format!("工作区目录不存在: {}", req.workspace_root));
    }

    let mut args = vec!["diff", "--no-color", "-U3"];
    if req.staged {
        args.push("--cached");
    }
    if !req.path.is_empty() {
        args.push("--");
        args.push(&req.path);
    }

    let (ok, mut raw_diff, stderr) = run_git(root, &args).await?;
    if !ok {
        return Err(format!("git diff 失败: {}", stderr.trim()));
    }

    // 若工作区文件尚未加入索引（untracked）且指定了单文件，合成对比预览，方便面板展示
    if raw_diff.trim().is_empty() && !req.path.is_empty() && !req.staged {
        let candidate = root.join(&req.path);
        if candidate.is_file()
            && let Ok(text) = std::fs::read_to_string(&candidate)
        {
            let mut synth = format!(
                "diff --git a/{0} b/{0}\n@@ -0,0 +1,{1} @@\n",
                req.path,
                text.lines().count().max(1)
            );
            for line in text.lines() {
                synth.push('+');
                synth.push_str(line);
                synth.push('\n');
            }
            raw_diff = synth;
        }
    }

    let files = parse_unified_diff(&raw_diff);
    Ok(GitDiffResp { files, raw_diff })
}

/// 解析 Unified Diff 文本为结构化 hunk/行序列，并标注三向合并冲突标记（FR-D3）。
pub fn parse_unified_diff(raw: &str) -> Vec<GitFileDiff> {
    let mut files: Vec<GitFileDiff> = Vec::new();
    let mut cur_file: Option<GitFileDiff> = None;
    let mut cur_hunk: Option<GitDiffHunk> = None;
    let mut old_ln = 0u32;
    let mut new_ln = 0u32;

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(h) = cur_hunk.take()
                && let Some(f) = cur_file.as_mut()
            {
                f.hunks.push(h);
            }
            if let Some(f) = cur_file.take() {
                files.push(f);
            }
            let path = rest.split(" b/").nth(1).unwrap_or(rest).trim().to_string();
            cur_file = Some(GitFileDiff {
                path,
                has_conflicts: false,
                hunks: Vec::new(),
            });
            continue;
        }

        if line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("index ") {
            continue;
        }

        if line.starts_with("@@ ") {
            if let Some(h) = cur_hunk.take()
                && let Some(f) = cur_file.as_mut()
            {
                f.hunks.push(h);
            }
            let (o, n) = parse_hunk_starts(line);
            old_ln = o;
            new_ln = n;
            cur_hunk = Some(GitDiffHunk {
                header: line.to_string(),
                lines: Vec::new(),
            });
            continue;
        }

        let Some(hunk) = cur_hunk.as_mut() else {
            continue;
        };

        let content = line.get(1..).unwrap_or("");
        let is_conflict_marker = content.starts_with("<<<<<<<")
            || content.starts_with("=======")
            || content.starts_with(">>>>>>>");
        if is_conflict_marker && let Some(f) = cur_file.as_mut() {
            f.has_conflicts = true;
        }

        if line.starts_with('+') {
            hunk.lines.push(GitDiffLine {
                kind: if is_conflict_marker {
                    "conflict".to_string()
                } else {
                    "add".to_string()
                },
                text: content.to_string(),
                old_line: 0,
                new_line: new_ln,
            });
            new_ln += 1;
        } else if line.starts_with('-') {
            hunk.lines.push(GitDiffLine {
                kind: if is_conflict_marker {
                    "conflict".to_string()
                } else {
                    "del".to_string()
                },
                text: content.to_string(),
                old_line: old_ln,
                new_line: 0,
            });
            old_ln += 1;
        } else if line.starts_with(' ') {
            hunk.lines.push(GitDiffLine {
                kind: if is_conflict_marker {
                    "conflict".to_string()
                } else {
                    "ctx".to_string()
                },
                text: content.to_string(),
                old_line: old_ln,
                new_line: new_ln,
            });
            old_ln += 1;
            new_ln += 1;
        }
    }

    if let Some(h) = cur_hunk.take()
        && let Some(f) = cur_file.as_mut()
    {
        f.hunks.push(h);
    }
    if let Some(f) = cur_file.take() {
        files.push(f);
    }
    files
}

fn parse_hunk_starts(header: &str) -> (u32, u32) {
    // 形如 `@@ -12,4 +15,7 @@`
    let mut old_start = 1u32;
    let mut new_start = 1u32;
    for tok in header.split_whitespace() {
        if let Some(rest) = tok.strip_prefix('-') {
            old_start = rest
                .split(',')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
        } else if let Some(rest) = tok.strip_prefix('+') {
            new_start = rest
                .split(',')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
        }
    }
    (old_start, new_start)
}

/// 执行 Git 操作（暂存、取消暂存、提交、分支、Stash、提交历史）。
pub async fn handle_git_action(req: &GitActionReq) -> Result<GitActionResp, String> {
    let root = Path::new(&req.workspace_root);
    if !root.is_dir() {
        return Err(format!("工作区目录不存在: {}", req.workspace_root));
    }

    match req.action.as_str() {
        "stage" => {
            let mut args: Vec<&str> = vec!["add", "--"];
            if req.paths.is_empty() {
                args.push(".");
            } else {
                for p in &req.paths {
                    args.push(p.as_str());
                }
            }
            let (ok, stdout, stderr) = run_git(root, &args).await?;
            Ok(action_result(ok, stdout, stderr, "已暂存选中文件"))
        }
        "unstage" => {
            let mut args: Vec<&str> = vec!["restore", "--staged", "--"];
            if req.paths.is_empty() {
                args.push(".");
            } else {
                for p in &req.paths {
                    args.push(p.as_str());
                }
            }
            let (ok, stdout, stderr) = run_git(root, &args).await?;
            Ok(action_result(ok, stdout, stderr, "已取消暂存"))
        }
        "commit" | "commit_signed" => {
            let msg = req.arg.trim();
            if msg.is_empty() {
                return Ok(GitActionResp {
                    ok: false,
                    message: "提交说明不能为空".to_string(),
                    commits: Vec::new(),
                    branches: Vec::new(),
                });
            }
            let args: Vec<&str> = if req.action == "commit_signed" {
                vec!["commit", "-s", "-m", msg]
            } else {
                vec!["commit", "-m", msg]
            };
            let (ok, stdout, stderr) = run_git(root, &args).await?;
            Ok(action_result(ok, stdout, stderr, "提交成功"))
        }
        "branch_create" => {
            let name = req.arg.trim();
            if name.is_empty() {
                return Ok(GitActionResp {
                    ok: false,
                    message: "分支名不能为空".to_string(),
                    commits: Vec::new(),
                    branches: Vec::new(),
                });
            }
            let (ok, stdout, stderr) = run_git(root, &["checkout", "-b", name]).await?;
            Ok(action_result(ok, stdout, stderr, "已创建并切换分支"))
        }
        "checkout" => {
            let target = req.arg.trim();
            let (ok, stdout, stderr) = run_git(root, &["checkout", target]).await?;
            Ok(action_result(ok, stdout, stderr, "已切换分支"))
        }
        "stash_push" => {
            let msg = req.arg.trim();
            let (ok, stdout, stderr) = if msg.is_empty() {
                run_git(root, &["stash", "push"]).await?
            } else {
                run_git(root, &["stash", "push", "-m", msg]).await?
            };
            Ok(action_result(ok, stdout, stderr, "已暂存工作区变更"))
        }
        "stash_pop" => {
            let (ok, stdout, stderr) = run_git(root, &["stash", "pop"]).await?;
            Ok(action_result(ok, stdout, stderr, "已弹出 stash"))
        }
        "log" => {
            let (ok, stdout, stderr) = run_git(
                root,
                &["log", "-n", "25", "--format=%h%x1f%an%x1f%s%x1f%cr"],
            )
            .await?;
            let commits = if ok {
                stdout
                    .lines()
                    .filter_map(|line| {
                        let mut parts = line.split('\x1f');
                        Some(GitCommitSummary {
                            hash: parts.next()?.to_string(),
                            author: parts.next()?.to_string(),
                            summary: parts.next()?.to_string(),
                            time: parts.next().unwrap_or_default().to_string(),
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Ok(GitActionResp {
                ok,
                message: if ok {
                    "已刷新提交记录".to_string()
                } else {
                    stderr.trim().to_string()
                },
                commits,
                branches: Vec::new(),
            })
        }
        "branches" => {
            let (ok, stdout, stderr) = run_git(
                root,
                &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
            )
            .await?;
            let branches = if ok {
                stdout
                    .lines()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            } else {
                Vec::new()
            };
            Ok(GitActionResp {
                ok,
                message: if ok {
                    "已获取本地分支列表".to_string()
                } else {
                    stderr.trim().to_string()
                },
                commits: Vec::new(),
                branches,
            })
        }
        other => Ok(GitActionResp {
            ok: false,
            message: format!("不支持的 Git 操作: {other}"),
            commits: Vec::new(),
            branches: Vec::new(),
        }),
    }
}

fn action_result(ok: bool, stdout: String, stderr: String, fallback: &str) -> GitActionResp {
    let text = if ok {
        let trimmed = stdout.trim();
        if trimmed.is_empty() {
            fallback.to_string()
        } else {
            trimmed.to_string()
        }
    } else {
        let trimmed = stderr.trim();
        if trimmed.is_empty() {
            stdout.trim().to_string()
        } else {
            trimmed.to_string()
        }
    };
    GitActionResp {
        ok,
        message: text,
        commits: Vec::new(),
        branches: Vec::new(),
    }
}
