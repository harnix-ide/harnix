//! 内置 Agent 工具 Schema 定义、只读工具判定与路径提取。

use serde_json::{Value, json};

use super::ExecutionMode;
use crate::provider::ToolSpec;

pub(super) fn is_readonly_agent_tool(name: &str) -> bool {
    matches!(
        name,
        "fs_read"
            | "fs_search"
            | "fs_find"
            | "fs_list"
            | "lsp_diagnostics"
            | "lsp_navigate"
            | "lsp_symbols"
            | "code_index_query"
            | "project_context"
            | "mcp_list_resources"
            | "mcp_read_resource"
            | "mcp_list_prompts"
            | "mcp_get_prompt"
            | "git_prepare_commit"
            | "memory_read"
            | "web_fetch"
            | "web_search"
            | "web_browser_inspect"
            | "git_status"
            | "git_diff"
            | "git_log"
    )
}

pub(super) fn extract_write_tool_paths(tool_name: &str, args: &Value) -> Vec<String> {
    match tool_name {
        "fs_edit" | "fs_write" | "fs_propose_patch" | "fs_delete" => args
            .get("path")
            .and_then(Value::as_str)
            .map(|p| p.trim().replace('\\', "/"))
            .filter(|p| !p.is_empty())
            .into_iter()
            .collect(),
        "fs_multi_edit" => args
            .get("files")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.get("path").and_then(Value::as_str))
                    .map(|p| p.trim().replace('\\', "/"))
                    .filter(|p| !p.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
        "apply_patch" => args
            .get("patch")
            .and_then(Value::as_str)
            .map(extract_patch_paths)
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn extract_patch_paths(patch_text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in patch_text.lines() {
        let trimmed = line.trim();
        for prefix in [
            "*** Add File:",
            "*** Update File:",
            "*** Delete File:",
            "*** Move to:",
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                let p = rest.trim().replace('\\', "/");
                if !p.is_empty() && !paths.contains(&p) {
                    paths.push(p);
                }
            }
        }
    }
    paths
}

/// 从文件/LSP/代码索引工具参数中提取相对工作区路径，用于按需动态加载子目录 `AGENTS.md`。
pub(super) fn extract_tool_rel_paths(tool_name: &str, args: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    match tool_name {
        "fs_read" | "fs_edit" | "fs_write" | "fs_propose_patch" | "fs_delete" | "fs_list"
        | "fs_search" | "fs_find" | "lsp_symbols" | "lsp_diagnostics" | "lsp_navigate"
        | "lsp_rename" | "lsp_code_actions" => {
            if let Some(p) = args.get("path").and_then(Value::as_str)
                && !p.trim().is_empty()
            {
                paths.push(p.trim().to_string());
            }
        }
        "code_index_query" => {
            if let Some(p) = args
                .get("path")
                .or_else(|| args.get("path_prefix"))
                .and_then(Value::as_str)
                && !p.trim().is_empty()
            {
                paths.push(p.trim().to_string());
            }
        }
        "fs_multi_edit" => {
            if let Some(arr) = args.get("files").and_then(Value::as_array) {
                for item in arr {
                    if let Some(p) = item.get("path").and_then(Value::as_str)
                        && !p.trim().is_empty()
                    {
                        paths.push(p.trim().to_string());
                    }
                }
            }
        }
        "apply_patch" => {
            if let Some(patch) = args.get("patch").and_then(Value::as_str) {
                paths.extend(extract_patch_paths(patch));
            }
        }
        _ => {}
    }
    paths
}

pub(super) fn readonly_explore_tool_specs() -> Vec<ToolSpec> {
    agent_tool_specs(ExecutionMode::Advisor)
        .into_iter()
        .filter(|spec| is_readonly_agent_tool(&spec.name))
        .collect()
}

pub(super) fn agent_tool_specs(mode: ExecutionMode) -> Vec<ToolSpec> {
    let write_desc = match mode {
        ExecutionMode::Plan => "规划模式（只读，不提供写工具）",
        ExecutionMode::Advisor => "顾问模式：生成待审代码修改 Diff 队列，等待人工点击确认后再落盘",
        ExecutionMode::Execute => {
            "自动判断模式：对普通源码自动拍写前外部快照并落盘（触发器文件与脏缓冲区仍自动进待审队列）"
        }
        ExecutionMode::Full => {
            "完全放行模式：自动拍写前外部快照并直接执行命令与修改（仍拦截硬拒绝与脏缓冲区冲突）"
        }
    };
    let mut specs = vec![
        ToolSpec {
            name: "ask_user".to_string(),
            description: "需求存在关键歧义或需用户做设计取舍时，暂停当前步并给出简洁选项请用户确认；不要为琐碎细节打断用户。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string", "description": "需要用户确认的问题" },
                    "options": {
                        "type": "array",
                        "description": "可选的简洁候选答案（2..6 项）",
                        "items": { "type": "string" }
                    },
                    "allow_multiple": { "type": "boolean", "description": "是否允许多选，默认 false" },
                    "default_option": { "type": "string", "description": "非交互模式或用户跳过时的默认方案" }
                },
                "required": ["question"]
            }),
        },
        ToolSpec {
            name: "task_plan".to_string(),
            description: "维护当前任务的执行步骤计划，多步或跨文件任务先拆解并在推进时更新状态".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "步骤编号，可选" },
                                "title": { "type": "string", "description": "简短步骤说明" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "failed"] },
                                "note": { "type": "string", "description": "进度或结果备注，可选" }
                            },
                            "required": ["title", "status"]
                        }
                    }
                },
                "required": ["steps"]
            }),
        },
        ToolSpec {
            name: "skill_read".to_string(),
            description: "按需加载 `<available_skills>` 中匹配的技能完整 SKILL.md 规程，或读取该技能目录下的附带参考文档（resource）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "要激活的技能名称" },
                    "resource": { "type": "string", "description": "可选，技能目录下的相对参考文件路径（如 references/checklist.md）" }
                },
                "required": ["name"]
            }),
        },
        ToolSpec {
            name: "context_recall".to_string(),
            description: "从当前会话未压缩的完整历史记录中按关键词、工具名或消息下标回查原文，找回被压缩或折叠的早期报错、指令或工具输出。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "要检索的关键词（可选）" },
                    "tool_name": { "type": "string", "description": "按工具名过滤（可选，如 proc_exec / fs_read）" },
                    "message_index": { "type": "integer", "description": "直接查看指定消息下标附近原文（可选，0-based）" },
                    "limit": { "type": "integer", "description": "最多返回命中条数，默认 5，最大 12" }
                }
            }),
        },
        ToolSpec {
            name: "memory_read".to_string(),
            description: "读取或检索跨会话长期记忆：支持读根索引（scope=all/project/user）、按 topic 懒加载主题记忆正文，或按 query 在全部记忆与主题文件中做关键词召回。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["all", "project", "user"], "description": "记忆范围，默认 all" },
                    "topic": { "type": "string", "description": "可选，按需读取指定主题记忆文件（如 debugging / conventions）" },
                    "query": { "type": "string", "description": "可选，按关键词跨根记忆与全部主题文件检索相关记录" }
                }
            }),
        },
        ToolSpec {
            name: "memory_write".to_string(),
            description: "更新跨会话长期记忆（支持写入根记忆或按 topic 拆分主题记忆文件并自动维护索引；禁止写入密钥或私钥）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["project", "user"], "description": "project 存到 .harnix/memory，user 存到用户配置目录，默认 project" },
                    "action": { "type": "string", "enum": ["append", "replace", "clear", "delete_topic", "consolidate"], "description": "操作类型，默认 append；consolidate 用于去重整理记忆并清理空主题" },
                    "topic": { "type": "string", "description": "可选主题名（字母/数字/短横线，如 build_quirks），建议详细经验存到独立主题文件" },
                    "memory_type": { "type": "string", "enum": ["user", "feedback", "project", "reference"], "description": "主题记忆分类，默认 project" },
                    "description": { "type": "string", "description": "主题的一句话索引摘要（写入主题时强烈建议提供）" },
                    "content": { "type": "string", "description": "要保存的简洁 Markdown 内容（clear/delete_topic 可省略）" },
                    "note": { "type": "string", "description": "简短说明，可选" }
                }
            }),
        },
        ToolSpec {
            name: "web_fetch".to_string(),
            description: "受控抓取指定 http/https 网页或文档并转为可读纯文本（遵守 D60 出境策略并拦截内网/元数据地址）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "要读取的 http/https 地址" },
                    "max_bytes": { "type": "integer", "description": "最大返回字节数（1024..32768），默认 16384" }
                },
                "required": ["url"]
            }),
        },
        ToolSpec {
            name: "web_search".to_string(),
            description: "受控搜索外部技术文档或网页（支持 Tavily / Brave / Exa / SearXNG 结构化接口及 DuckDuckGo 降级，遵守 D60 出境策略）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "搜索关键词" },
                    "max_results": { "type": "integer", "description": "最大结果条数（1..8），默认 5" }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: "web_browser_inspect".to_string(),
            description: "使用本机无头浏览器（Chrome/Chromium/Edge）访问本地开发服务（如 http://127.0.0.1:3000）或受控网页，返回真实 JS 渲染后的可见文本、控制台/运行时报错以及视口截图（视觉模型可直接检查排版）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "目标 http/https 地址，如 http://127.0.0.1:5173/" },
                    "viewport_width": { "type": "integer", "description": "视口宽度（320..2560），默认 1280" },
                    "viewport_height": { "type": "integer", "description": "视口高度（240..2000），默认 800" },
                    "wait_ms": { "type": "integer", "description": "等待前端脚本渲染毫秒数（200..15000），默认 2500" },
                    "capture_screenshot": { "type": "boolean", "description": "是否截取视口 PNG 供视觉自检，默认 true" }
                },
                "required": ["url"]
            }),
        },
        ToolSpec {
            name: "fs_find".to_string(),
            description: "按文件名或相对路径通配符快速查找工作区文件（支持 * / ? / *.rs / **/*.rs，自动跳过 .git 和 target）".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "通配符或路径片段，如 *.rs 或 src/**/*.rs" },
                    "path": { "type": "string", "description": "起始相对目录，默认 ." },
                    "max_results": { "type": "integer", "description": "最大返回条数（1..300），默认 100" }
                },
                "required": ["pattern"]
            }),
        },
        ToolSpec {
            name: "fs_list".to_string(),
            description: "列出工作区内指定相对目录的文件与子目录结构".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "相对工作区目录，默认 ." },
                    "max_depth": { "type": "integer", "description": "递归深度，1..8，默认 3" }
                }
            }),
        },
        ToolSpec {
            name: "fs_read".to_string(),
            description: "读取工作区内指定文件：文本文件支持按行号分段读取；支持直接读取 PNG/JPEG/WebP/GIF 图片（视觉模型可直接查看画面）以及 PDF 文档（支持 start_page / end_page 分页抽取文本）".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "相对工作区的路径" },
                    "start_line": { "type": "integer", "description": "文本起始行号（1-based，可选）" },
                    "end_line": { "type": "integer", "description": "文本结束行号（1-based，单次最多 400 行，可选）" },
                    "start_page": { "type": "integer", "minimum": 1, "description": "PDF 起始页码（1-based，可选）" },
                    "end_page": { "type": "integer", "minimum": 1, "description": "PDF 结束页码（1-based，单次最多 20 页，可选）" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "fs_search".to_string(),
            description:
                "基于 ripgrep 在工作区内检索代码或文本，支持正则、glob、files_only（只列文件与命中数省 Token）与 context_lines"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "要搜索的文本或正则表达式" },
                    "path": { "type": "string", "description": "可选限定搜索的相对子目录或单个文件路径，默认 ." },
                    "regex": { "type": "boolean", "description": "是否按正则匹配，默认 false" },
                    "glob": { "type": "string", "description": "文件过滤 glob（如 *.rs），可选" },
                    "case_sensitive": { "type": "boolean", "description": "是否区分大小写，默认 false" },
                    "files_only": { "type": "boolean", "description": "只返回命中文件路径与次数，默认 false" },
                    "context_lines": { "type": "integer", "description": "每个命中前后保留的上下文行数（0..5），默认 0" },
                    "max_results": { "type": "integer", "description": "最大命中行数（1..300），默认 100" }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: "fs_edit".to_string(),
            description: format!("局部替换文件中的片段（内置精确+多级缩进/空白/锚点容错匹配，严格要求唯一命中）；同一文件多处修改请传 edits 数组原子应用（{write_desc}）"),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标文件相对路径" },
                    "old_text": { "type": "string", "description": "单处编辑：原文中需精确匹配的片段" },
                    "new_text": { "type": "string", "description": "单处编辑：替换后的新片段" },
                    "replace_all": { "type": "boolean", "description": "单处编辑：是否替换全部匹配，默认 false" },
                    "edits": {
                        "type": "array",
                        "description": "批量原子编辑：按顺序应用多处替换，任一失败整批取消",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_text": { "type": "string" },
                                "new_text": { "type": "string" },
                                "replace_all": { "type": "boolean" }
                            },
                            "required": ["old_text", "new_text"]
                        }
                    },
                    "summary": { "type": "string", "description": "本次修改说明" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "fs_multi_edit".to_string(),
            description: format!("跨多个文件一次性原子批量替换：全部在内存预检通过才生效（{write_desc}）"),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "files": {
                        "type": "array",
                        "description": "待修改的文件列表（1..20 个，不可重复 path）",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string", "description": "目标文件相对路径" },
                                "old_text": { "type": "string", "description": "单处编辑：精确匹配的原文片段" },
                                "new_text": { "type": "string", "description": "单处编辑：替换后的新片段" },
                                "replace_all": { "type": "boolean" },
                                "edits": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "old_text": { "type": "string" },
                                            "new_text": { "type": "string" },
                                            "replace_all": { "type": "boolean" }
                                        },
                                        "required": ["old_text", "new_text"]
                                    }
                                }
                            },
                            "required": ["path"]
                        }
                    },
                    "summary": { "type": "string", "description": "本次跨文件修改说明" }
                },
                "required": ["files"]
            }),
        },
        ToolSpec {
            name: "apply_patch".to_string(),
            description: format!("使用标准多文件统一补丁格式（*** Begin Patch / *** Add File / *** Update File / *** Move to / *** Delete File / *** End Patch）一次性原子新增、修改、重命名或删除多个文件（{write_desc}）"),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "patch": {
                        "type": "string",
                        "description": "完整补丁正文，需包含 *** Begin Patch 与 *** End Patch 边界标记"
                    },
                    "summary": { "type": "string", "description": "本次补丁说明，可选" }
                },
                "required": ["patch"]
            }),
        },
        ToolSpec {
            name: "fs_delete".to_string(),
            description: format!("删除工作区单个文件（{write_desc}）"),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标文件相对路径" },
                    "summary": { "type": "string", "description": "删除原因说明" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "git_status".to_string(),
            description: "只读查看当前工作区 Git 分支与变更状态".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolSpec {
            name: "git_diff".to_string(),
            description: "只读查看未暂存或已暂存的 Git 差异（支持指定单个相对路径）".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "可选目标文件相对路径" },
                    "staged": { "type": "boolean", "description": "是否查看已暂存区差异，默认 false" }
                }
            }),
        },
        ToolSpec {
            name: "git_prepare_commit".to_string(),
            description: "准备 Git 提交说明与 PR 草案（只读，绝不自动执行 git commit 或 git push；生成后请用户核对并手动提交）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "建议的提交说明" },
                    "signoff": { "type": "boolean", "description": "是否建议带上 -s Signed-off-by" },
                    "pr_title": { "type": "string", "description": "建议的 PR 标题，可选" },
                    "pr_body": { "type": "string", "description": "建议的 PR 变更说明，可选" }
                },
                "required": ["message"]
            }),
        },
        ToolSpec {
            name: "git_log".to_string(),
            description: "只读查看近期 Git 提交历史".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "返回提交条数（1..50），默认 15" },
                    "path": { "type": "string", "description": "可选限定文件相对路径" }
                }
            }),
        },
        ToolSpec {
            name: "lsp_diagnostics".to_string(),
            description:
                "按相对路径检查已保存文件的诊断。未指定文件仅返回缓存概览，不能用于确认修复成功。"
                    .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标源码文件相对路径，如 crates/harnix-core/src/lib.rs" }
                }
            }),
        },
        ToolSpec {
            name: "code_index_query".to_string(),
            description: "查询工作区持久化增量代码与符号索引（支持 Rust/Go Tree-sitter 与 TS/JS/Python；存于工作区外缓存，毫秒级复用）。支持 symbols / search（BM25+语义 RRF 混合检索）/ semantic（跨中英概念语义检索）/ repo_map（引用图 PageRank 骨架）/ stats / refresh 模式。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["symbols", "search", "semantic", "repo_map", "stats", "refresh"], "description": "查询模式，默认 symbols" },
                    "query": { "type": "string", "description": "符号名或检索关键词（symbols/search 使用）" },
                    "kind": { "type": "string", "description": "可选符号类型过滤，如 fn/method/struct/enum/trait/interface/class" },
                    "path": { "type": "string", "description": "可选工作区相对目录/文件前缀过滤" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "返回数量上限，默认 25" },
                    "force": { "type": "boolean", "description": "仅 refresh 模式生效，是否忽略缓存强制全量重建" }
                }
            }),
        },
        ToolSpec {
            name: "mcp_list_resources".to_string(),
            description: "列出已信任且启用中的 MCP 服务暴露的资源与资源模板".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "可选：只查看指定 MCP 服务" }
                }
            }),
        },
        ToolSpec {
            name: "mcp_read_resource".to_string(),
            description: "读取指定已信任 MCP 服务的资源内容（遵守能力门禁与 512 KiB 上限）".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "MCP 服务名称" },
                    "uri": { "type": "string", "description": "资源 URI" }
                },
                "required": ["server", "uri"]
            }),
        },
        ToolSpec {
            name: "mcp_list_prompts".to_string(),
            description: "列出已信任且启用中的 MCP 服务暴露的提示词模板".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "可选：只查看指定 MCP 服务" }
                }
            }),
        },
        ToolSpec {
            name: "mcp_get_prompt".to_string(),
            description: "获取并渲染指定已信任 MCP 服务的提示词模板内容".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "MCP 服务名称" },
                    "name": { "type": "string", "description": "提示词模板名" },
                    "arguments": { "type": "object", "description": "可选模板参数键值对" }
                },
                "required": ["server", "name"]
            }),
        },
        ToolSpec {
            name: "project_context".to_string(),
            description: "只读分析工作区项目结构、crate 内部依赖、反向影响面、集成测试清单和推荐验证命令".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "可选相对文件路径，用于查所属 crate、反向依赖和对应测试命令" }
                }
            }),
        },
        ToolSpec {
            name: "lsp_navigate".into(),
            description:
                "在已保存的源文件中查符号定义、引用（含声明）、悬停文档、接口实现或调用链。行、UTF-16 列均从 1 开始。"
                    .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "kind":{"type":"string","enum":["definition","references","hover","implementation","incoming_calls","outgoing_calls"]},
                    "path":{"type":"string","description":"工作区内的相对路径"},
                    "line":{"type":"integer","minimum":1},
                    "column":{"type":"integer","minimum":1}
                },
                "required":["path","kind","line","column"]
            }),
        },
        ToolSpec {
            name: "lsp_symbols".to_string(),
            description: "传 path 查询单文件符号大纲（函数/结构体及行号范围）；不传 path 时按 query 查工作区符号".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "工作区符号关键字（未传 path 时使用）" },
                    "path": { "type": "string", "description": "可选目标文件相对路径，用于查看单文件符号大纲" }
                }
            }),
        },
        ToolSpec {
            name: "lsp_rename".to_string(),
            description: "使用语言服务安全地跨文件重命名符号（行和 UTF-16 列均从 1 开始；可传 dry_run=true 先预览 diff；Advisor 模式自动转待审补丁，Execute 模式单次快照原子落盘）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "符号所在文件相对路径" },
                    "line": { "type": "integer", "minimum": 1, "description": "行号（1-based）" },
                    "column": { "type": "integer", "minimum": 1, "description": "UTF-16 列号（1-based）" },
                    "new_name": { "type": "string", "description": "新的符号名称" },
                    "dry_run": { "type": "boolean", "description": "为 true 时仅返回 diff 预览，不修改文件或生成补丁" }
                },
                "required": ["path", "line", "column", "new_name"]
            }),
        },
        ToolSpec {
            name: "lsp_code_actions".to_string(),
            description: "查询语言服务在指定位置提供的代码操作/快速修复；不传 apply_index 时列出候选项，传入 apply_index 时应用对应修复（遵循 Advisor/Execute 安全模式）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标文件相对路径" },
                    "line": { "type": "integer", "minimum": 1, "description": "行号（1-based）" },
                    "column": { "type": "integer", "minimum": 1, "description": "UTF-16 列号（1-based）" },
                    "apply_index": { "type": "integer", "minimum": 0, "description": "可选，要应用的候选操作下标" }
                },
                "required": ["path", "line", "column"]
            }),
        },
        ToolSpec {
            name: "subagent_explore".to_string(),
            description: "启动独立的只读探索子代理调研代码库（带自动压缩、循环保护和持久化续跑；支持 background=true 后台并行派发或 resume_id 续跑）".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "需要子代理调研清楚的具体问题" },
                    "scope": { "type": "string", "description": "优先探索的工作区相对子目录，默认 ." },
                    "background": { "type": "boolean", "description": "是否后台并行运行（立即返回 subagent_id，稍后用 subagent_wait 回收结果），默认 false" },
                    "resume_id": { "type": "string", "description": "可选，续跑已有子代理编号并沿用其完整上下文" }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: "subagent_review".to_string(),
            description: "启动独立的只读代码审查子代理（沿用 reviewer 角色模型，支持 background=true 后台并行或 resume_id 续跑），按阻塞/风险/建议输出 file:line 审查结论。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "description": "可选审查目录或文件，默认 ." },
                    "focus": { "type": "string", "description": "审查重点说明，可选" },
                    "background": { "type": "boolean", "description": "是否后台并行运行，默认 false" },
                    "resume_id": { "type": "string", "description": "可选，续跑已有审查子代理编号" }
                }
            }),
        },
        ToolSpec {
            name: "subagent_send".to_string(),
            description: "向运行中的后台子代理（探索/审查/Worktree）投递中途纠偏指令，或基于磁盘记录续跑已完成/失败/中断的只读子代理。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subagent_id": { "type": "string", "description": "目标子代理编号" },
                    "message": { "type": "string", "description": "要发送的纠偏指令或续跑追问" },
                    "background": { "type": "boolean", "description": "续跑已完成子代理时是否在后台运行，默认 false" }
                },
                "required": ["subagent_id", "message"]
            }),
        },
        ToolSpec {
            name: "subagent_wait".to_string(),
            description: "事件驱动等待一个或多个后台子代理完成（零空转轮询），自动汇总结果、回收 Token 统计并检测并行 Worktree 间的文件重叠冲突。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subagent_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "可选，指定等待的子代理编号列表；省略时等待所有活跃后台子代理"
                    },
                    "wait_all": { "type": "boolean", "description": "true 表示等全部完成，false 表示任意一个完成即返回，默认 false" },
                    "timeout_secs": { "type": "integer", "description": "最长等待秒数（1..300），默认 60" }
                }
            }),
        },
        ToolSpec {
            name: "subagent_status".to_string(),
            description: "非阻塞查看当前后台子代理并发槽位占用、运行中任务与近期已完成可续跑的子代理列表。".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolSpec {
            name: "subagent_run".to_string(),
            description: "按名称派发 `<available_custom_agents>` 中定义的自定义子代理（.harnix/agents/*.md 或用户级 agents/*.md），自动应用其专属提示词、模型、工具白名单、步数上限与可选 worktree 隔离；支持 background=true 后台并行运行。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "agent": { "type": "string", "description": "自定义子代理名称" },
                    "task": { "type": "string", "description": "交给该子代理完成的具体任务说明" },
                    "scope": { "type": "string", "description": "优先作用的工作区相对子目录，默认 ." },
                    "background": { "type": "boolean", "description": "是否后台并行运行，默认 false" }
                },
                "required": ["agent", "task"]
            }),
        },
        ToolSpec {
            name: "subagent_worktree".to_string(),
            description: "在独立临时 Git Worktree 中执行可写子任务（带循环保护、子目录 AGENTS.md 加载与自动压缩；支持 background=true 多分支并行改不同模块），结束后自动转为父工作区待审补丁队列并检测跨分支冲突。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "要交给隔离工作树完成的子任务描述" },
                    "scope": { "type": "string", "description": "范围提示，可选" },
                    "background": { "type": "boolean", "description": "是否后台并行运行（立即返回 subagent_id，稍后用 subagent_wait 统一回收并做跨分支冲突检测），默认 false" }
                },
                "required": ["task"]
            }),
        },
        ToolSpec {
            name: "proc_exec".to_string(),
            description: "在系统沙箱中运行验证命令（支持相对 cwd、timeout_secs 超时与超时自动转后台 background_on_timeout）。Rust 项目优先用 cargo test --offline -p 包名复用本机只读缓存。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "program": { "type": "string", "description": "可执行程序名" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string", "description": "可选相对工作区的执行子目录，默认工作区根目录" },
                    "timeout_secs": { "type": "integer", "description": "超时秒数（5..600），默认 120" },
                    "background_on_timeout": { "type": "boolean", "description": "为 true 时，前台超时不强杀进程，而是自动转入后台并返回 bg_id 供 proc_wait 继续等待，默认 false" }
                },
                "required": ["program"]
            }),
        },
        ToolSpec {
            name: "proc_start".to_string(),
            description: "在系统沙箱中启动后台长运行命令（最多同时 4 个），返回 bg_id 供 proc_wait / proc_input / proc_poll / proc_stop 使用；需要交互输入时设 interactive=true。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "program": { "type": "string", "description": "可执行程序名" },
                    "args": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string", "description": "可选相对工作区的执行子目录，默认工作区根目录" },
                    "timeout_secs": { "type": "integer", "description": "后台最长运行秒数（5..3600），默认 300" },
                    "interactive": { "type": "boolean", "description": "是否开启可写 stdin 管道以配合 proc_input 交互输入，默认 false" }
                },
                "required": ["program"]
            }),
        },
        ToolSpec {
            name: "proc_wait".to_string(),
            description: "事件驱动等待后台进程退出或输出命中指定关键字（单次最长等 120 秒，零空转刷屏；替代反复短间隔调用 proc_poll）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "bg_id": { "type": "string", "description": "proc_start 或超时的 proc_exec 返回的 bg_id" },
                    "wait_for_exit": { "type": "boolean", "description": "true 表示等到进程退出或超时再返回，false 表示有新输出即返回，默认 true" },
                    "match_pattern": { "type": "string", "description": "可选，输出包含该子串时立即提前返回（适合等服务启动就绪如 Listening on）" },
                    "timeout_secs": { "type": "integer", "description": "最长等待秒数（1..120），默认 60" },
                    "max_bytes": { "type": "integer", "description": "单次读取输出最大字节数（256..24576），默认 16384" }
                },
                "required": ["bg_id"]
            }),
        },
        ToolSpec {
            name: "proc_input".to_string(),
            description: "向以 interactive=true 启动的后台进程写入 stdin 交互输入（或发送 EOF），并立即返回随后产生的新输出。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "bg_id": { "type": "string", "description": "后台进程编号" },
                    "input": { "type": "string", "description": "要写入标准输入的文本内容" },
                    "append_newline": { "type": "boolean", "description": "是否在末尾自动追加换行符，默认 true" },
                    "eof": { "type": "boolean", "description": "写入后是否关闭 stdin 发送 EOF，默认 false" },
                    "wait_ms": { "type": "integer", "description": "写入后等待回显输出的毫秒数（0..10000），默认 500" }
                },
                "required": ["bg_id"]
            }),
        },
        ToolSpec {
            name: "proc_poll".to_string(),
            description: "非阻塞或短时轮询后台沙箱进程状态与增量输出（等长命令完成优先用 proc_wait）。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "bg_id": { "type": "string", "description": "proc_start 返回的 bg_id" },
                    "wait_ms": { "type": "integer", "description": "等待新输出的最长毫秒数（0..10000），默认 1000" },
                    "max_bytes": { "type": "integer", "description": "单次读取输出最大字节数（256..24576），默认 12288" }
                },
                "required": ["bg_id"]
            }),
        },
        ToolSpec {
            name: "proc_stop".to_string(),
            description: "停止指定的后台沙箱进程及其全部子进程，并返回最终状态与尾部输出。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "bg_id": { "type": "string", "description": "proc_start 返回的 bg_id" }
                },
                "required": ["bg_id"]
            }),
        },
        ToolSpec {
            name: "fs_write".to_string(),
            description: format!(
                "创建新文件或整文件写入（创建新文件请用本工具；局部修改优先用 fs_edit；{write_desc}）"
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标文件相对路径" },
                    "content": { "type": "string", "description": "写入的完整文件内容" },
                    "summary": { "type": "string", "description": "本次写入说明" }
                },
                "required": ["path", "content"]
            }),
        },
        ToolSpec {
            name: "fs_propose_patch".to_string(),
            description: format!("整文件写入或创建新文件（{write_desc}）"),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "目标文件相对路径" },
                    "new_content": { "type": "string", "description": "修改后的完整文件内容" },
                    "summary": { "type": "string", "description": "补丁摘要说明" }
                },
                "required": ["path", "new_content"]
            }),
        },
    ];
    if mode == ExecutionMode::Plan {
        specs.retain(|t| {
            matches!(
                t.name.as_str(),
                "ask_user"
                    | "task_plan"
                    | "skill_read"
                    | "context_recall"
                    | "fs_find"
                    | "fs_list"
                    | "fs_read"
                    | "fs_search"
                    | "git_status"
                    | "git_diff"
                    | "git_log"
                    | "git_prepare_commit"
                    | "lsp_diagnostics"
                    | "code_index_query"
                    | "project_context"
                    | "mcp_list_resources"
                    | "mcp_read_resource"
                    | "mcp_list_prompts"
                    | "mcp_get_prompt"
                    | "memory_read"
                    | "web_fetch"
                    | "web_search"
                    | "web_browser_inspect"
                    | "lsp_navigate"
                    | "lsp_symbols"
                    | "subagent_explore"
                    | "subagent_review"
                    | "subagent_run"
                    | "subagent_send"
                    | "subagent_wait"
                    | "subagent_status"
            )
        });
    }
    specs
}
