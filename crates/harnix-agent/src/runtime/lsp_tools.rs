//! 工作区隔离 LSP 诊断、导航、跨文件重命名与代码自动修复工具（从 `runtime.rs` 拆分）。

use super::*;

impl AgentRuntime {
    pub(super) async fn inspect_code(&self, name: &str, args: &Value) -> Result<String, String> {
        let bridge = self
            .lsp_bridge
            .lock()
            .await
            .clone()
            .ok_or("当前服务端没有语言服务，请改用 fs_search 或在沙箱中运行编译器")?;
        let root = &self.workspace_canon;
        if name == "lsp_symbols" {
            let rel_opt = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(rel) = rel_opt {
                if is_sensitive_mention_path(rel)
                    || Path::new(rel)
                        .components()
                        .any(|c| !matches!(c, std::path::Component::Normal(part) if part != ".git"))
                    || ensure_inside_workspace(root, Path::new(rel))
                        .is_none_or(|p| !p.is_file() || p != root.join(rel))
                {
                    return Err("无法读取此文件的符号大纲，请使用工作区内的普通源码文件".into());
                }
                return bridge.query_document_symbols(root, rel).await;
            }
            return bridge
                .query_symbols(root, args["query"].as_str().unwrap_or("").trim())
                .await;
        }
        let rel = match args.get("path") {
            Some(Value::String(p)) => p.trim(),
            None if name == "lsp_diagnostics" => "",
            _ => return Err("请提供工作区内的相对文件路径".into()),
        };
        if rel.is_empty() && name == "lsp_diagnostics" {
            return bridge.query_diagnostics(root, "").await;
        }
        if rel.is_empty()
            || is_sensitive_mention_path(rel)
            || Path::new(rel)
                .components()
                .any(|c| !matches!(c,std::path::Component::Normal(part) if part!=".git"))
            || ensure_inside_workspace(root, Path::new(rel))
                .is_none_or(|p| !p.is_file() || p != root.join(rel))
        {
            return Err("无法检查此文件，请使用工作区内的普通源码文件".into());
        }
        if name == "lsp_diagnostics" {
            return bridge.query_diagnostics(root, rel).await;
        }
        let kind = args["kind"].as_str().ok_or("缺少查询类型")?;
        if !matches!(
            kind,
            "definition"
                | "references"
                | "hover"
                | "implementation"
                | "incoming_calls"
                | "outgoing_calls"
        ) {
            return Err(
                "只支持 definition、references、hover、implementation、incoming_calls 和 outgoing_calls"
                    .into(),
            );
        }
        let position = |k: &str| {
            args[k]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .and_then(|n| n.checked_sub(1))
                .ok_or("行和 UTF-16 列从 1 开始")
        };
        bridge
            .navigate(root, rel, kind, position("line")?, position("column")?)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn apply_grouped_lsp_edits(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        summary: &str,
        edits: &[AgentLspTextEdit],
        dirty_files: &[String],
        dry_run: bool,
        prov: &mut TaskProvenance,
    ) -> Result<(String, Vec<String>), String> {
        if edits.is_empty() {
            return Err("语言服务未返回任何可应用的文本修改".to_string());
        }
        let mut grouped: BTreeMap<String, Vec<AgentLspTextEdit>> = BTreeMap::new();
        for edit in edits {
            let rel = edit.rel_path.trim().replace('\\', "/");
            if rel.is_empty()
                || rel.starts_with('/')
                || rel.contains("..")
                || rel == ".git"
                || rel.starts_with(".git/")
            {
                return Err(format!("安全拦截：LSP 返回非法路径 `{rel}`"));
            }
            grouped.entry(rel).or_default().push(edit.clone());
        }
        if grouped.len() > 20 {
            return Err(format!(
                "单次语义编辑涉及 {} 个文件，超过上限 20 个，请缩小范围",
                grouped.len()
            ));
        }

        let mut planned_inputs = Vec::with_capacity(grouped.len());
        let mut preview_diffs = Vec::new();
        for (rel, file_edits) in grouped {
            let Some(target) = ensure_inside_workspace(&self.workspace_canon, Path::new(&rel))
            else {
                return Err(format!("安全拦截：LSP 目标文件 `{rel}` 越出工作区"));
            };
            if !target.is_file() {
                return Err(format!("目标文件不存在：`{rel}`"));
            }
            let pending = self.pending_patch_content(task_id, &rel).await;
            let old_content = match pending {
                Some((_, c)) => c,
                None => {
                    fs::read_to_string(&target).map_err(|e| format!("读取 `{rel}` 失败: {e}"))?
                }
            };
            let new_content = apply_lsp_text_edits(&old_content, &file_edits)
                .map_err(|e| format!("应用 `{rel}` 语义编辑失败: {e}"))?;
            if new_content != old_content {
                preview_diffs.push(build_simple_unified_diff(&rel, &old_content, &new_content));
                planned_inputs.push((rel, target, old_content, new_content));
            }
        }
        if planned_inputs.is_empty() {
            return Ok(("语义修改未产生实际文本变化。".to_string(), Vec::new()));
        }
        if dry_run {
            let body = format!(
                "预览将修改 {} 个文件（未落盘）：\n{}",
                planned_inputs.len(),
                preview_diffs.join("\n")
            );
            return Ok((
                truncate_command_output(&body, 12 * 1024, 12 * 1024),
                Vec::new(),
            ));
        }
        self.apply_multi_file_contents(
            task_id,
            session_id,
            mode,
            summary,
            planned_inputs,
            dirty_files,
            prov,
        )
        .await
    }

    pub(super) async fn tool_lsp_rename(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        args: &Value,
        dirty_files: &[String],
        prov: &mut TaskProvenance,
    ) -> Result<(String, Vec<String>), String> {
        let rel_path = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .replace('\\', "/");
        if rel_path.is_empty() {
            return Err("lsp_rename 缺少 path 参数".to_string());
        }
        let line_1 = args
            .get("line")
            .and_then(Value::as_u64)
            .filter(|&v| v >= 1)
            .ok_or("lsp_rename 缺少有效的 1-based line")? as u32;
        let col_1 = args
            .get("column")
            .and_then(Value::as_u64)
            .filter(|&v| v >= 1)
            .ok_or("lsp_rename 缺少有效的 1-based column")? as u32;
        let new_name = args
            .get("new_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if new_name.is_empty() || new_name.contains(['\n', '\r', '\0']) {
            return Err("lsp_rename 的 new_name 不能为空或含换行".to_string());
        }
        let dry_run = args
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let bridge = self
            .lsp_bridge
            .lock()
            .await
            .clone()
            .ok_or("当前运行时未接入语言服务")?;
        let edits = bridge
            .rename_symbol(
                &self.workspace_canon,
                &rel_path,
                line_1.saturating_sub(1),
                col_1.saturating_sub(1),
                &new_name,
            )
            .await?;
        let summary = format!("符号重命名为 {new_name}");
        self.apply_grouped_lsp_edits(
            task_id,
            session_id,
            mode,
            &summary,
            &edits,
            dirty_files,
            dry_run,
            prov,
        )
        .await
    }

    pub(super) async fn tool_lsp_code_actions(
        &self,
        task_id: &str,
        session_id: Option<&str>,
        mode: ExecutionMode,
        args: &Value,
        dirty_files: &[String],
        prov: &mut TaskProvenance,
    ) -> Result<(String, Vec<String>), String> {
        let rel_path = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .replace('\\', "/");
        if rel_path.is_empty() {
            return Err("lsp_code_actions 缺少 path 参数".to_string());
        }
        let line_1 = args
            .get("line")
            .and_then(Value::as_u64)
            .filter(|&v| v >= 1)
            .ok_or("lsp_code_actions 缺少有效的 1-based line")? as u32;
        let col_1 = args
            .get("column")
            .and_then(Value::as_u64)
            .filter(|&v| v >= 1)
            .ok_or("lsp_code_actions 缺少有效的 1-based column")? as u32;
        let apply_index = args.get("apply_index").and_then(Value::as_u64);
        let bridge = self
            .lsp_bridge
            .lock()
            .await
            .clone()
            .ok_or("当前运行时未接入语言服务")?;
        let actions = bridge
            .code_actions(
                &self.workspace_canon,
                &rel_path,
                line_1.saturating_sub(1),
                col_1.saturating_sub(1),
            )
            .await?;
        if actions.is_empty() {
            return Ok((
                format!("位置 `{rel_path}:{line_1}:{col_1}` 未返回可用的代码操作/快速修复"),
                Vec::new(),
            ));
        }
        if let Some(idx_u64) = apply_index {
            let idx = idx_u64 as usize;
            let action = actions
                .get(idx)
                .ok_or_else(|| format!("apply_index={idx} 越界（共 {} 项）", actions.len()))?;
            let summary = format!("应用快速修复: {}", action.title);
            return self
                .apply_grouped_lsp_edits(
                    task_id,
                    session_id,
                    mode,
                    &summary,
                    &action.edits,
                    dirty_files,
                    false,
                    prov,
                )
                .await;
        }
        let mut lines = vec![format!(
            "可用代码操作（共 {} 项，传 apply_index 应用）：",
            actions.len()
        )];
        for (i, a) in actions.iter().enumerate() {
            let pref = if a.is_preferred { " [推荐]" } else { "" };
            let kind = if a.kind.is_empty() { "" } else { &a.kind };
            let files: HashSet<&str> = a.edits.iter().map(|e| e.rel_path.as_str()).collect();
            lines.push(format!(
                "[{i}]{pref} {} ({kind}, {} edits / {} files)",
                a.title,
                a.edits.len(),
                files.len()
            ));
        }
        Ok((lines.join("\n"), Vec::new()))
    }
}
