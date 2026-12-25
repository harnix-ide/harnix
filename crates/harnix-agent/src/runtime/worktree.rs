//! 按创建工作树时的提交回收修改。Git 的路径列表以 NUL 分隔。
use super::*;

impl AgentRuntime {
    pub(super) async fn collect_worktree(
        &self,
        child: &Self,
        base: &str,
        task: &str,
        written: &[String],
        summary: &str,
    ) -> Result<Vec<PendingPatch>, String> {
        // 关闭重命名检测。移动文件拆成删除原路径和新建目标路径。
        let raw = child
            .git_bytes(&[
                "diff",
                "--no-ext-diff",
                "--raw",
                "--no-abbrev",
                "--no-renames",
                "-z",
                base,
                "--",
            ])
            .await?;
        let text = std::str::from_utf8(&raw).map_err(|_| "工作树包含非 UTF-8 路径")?;
        let mut entries = text.split_terminator('\0');
        let mut originals = BTreeMap::new();
        while let Some(header) = entries.next() {
            let rel = entries.next().ok_or("Git 未返回变更路径")?;
            let fields: Vec<_> = header
                .trim_start_matches(':')
                .split_ascii_whitespace()
                .collect();
            let [old, new, oid, _, _] = fields.as_slice() else {
                return Err(format!("无法识别 Git 记录 {header}"));
            };
            if !matches!(
                (*old, *new),
                ("100644" | "100755", "000000")
                    | ("100644" | "000000", "100644")
                    | ("100755", "100755")
            ) {
                return Err(format!("{rel} 含权限变更或特殊文件，无法用文本补丁表示"));
            }
            let original = if *old == "000000" {
                None
            } else {
                let blob = child.git_bytes(&["cat-file", "blob", oid]).await?;
                Some(String::from_utf8(blob).map_err(|_| format!("不能回收二进制文件 {rel}"))?)
            };
            originals.insert(rel.to_owned(), original);
        }
        let extra = child
            .git_bytes(&["ls-files", "--others", "--exclude-standard", "-z"])
            .await?;
        for rel in std::str::from_utf8(&extra)
            .map_err(|_| "工作树包含非 UTF-8 路径")?
            .split_terminator('\0')
        {
            originals.entry(rel.into()).or_insert(None);
        }
        // 显式写入的文件即使匹配 .gitignore 也需要回收。未变化的已跟踪文件跳过。
        for rel in written {
            if !originals.contains_key(rel)
                && child
                    .git_bytes(&["--literal-pathspecs", "ls-files", "-z", "--", rel])
                    .await?
                    .is_empty()
            {
                originals.insert(rel.clone(), None);
            }
        }
        let mut previews = HashMap::new();
        for p in child
            .pending_patches
            .lock()
            .await
            .iter()
            .filter(|p| p.status == "pending")
        {
            let path = child.write_target(&p.rel_path)?;
            check_base(&path, p.original())?;
            originals
                .entry(p.rel_path.clone())
                .or_insert_with(|| p.original().map(str::to_owned));
            previews.insert(
                p.rel_path.clone(),
                (!p.delete).then(|| p.new_content.clone()),
            );
        }
        let _write = self.workspace_write.lock().await;
        let mut merged = Vec::new();
        for (rel, original) in originals {
            if rel.contains('\\') {
                return Err(format!("无法跨平台表示路径 {rel:?}"));
            }
            let src = child.write_target(&rel)?;
            let theirs = match previews.remove(&rel) {
                Some(preview) => preview,
                None => read_text(&src)?,
            };
            if original == theirs {
                continue;
            }
            if original
                .iter()
                .chain(theirs.iter())
                .any(|s| s.contains('\0'))
            {
                return Err(format!("不能回收二进制文件 {rel}"));
            }
            let target = self.write_target(&rel)?;
            let disk = read_text(&target)?;
            self.check_observed(task, &target, disk.as_deref())?;
            self.observe(task, &target, disk.as_deref().map(str::as_bytes));
            let ours = match self
                .pending_patches
                .lock()
                .await
                .iter()
                .find(|p| p.task_id == task && p.rel_path == rel && p.status == "pending")
            {
                Some(p) => (!p.delete).then(|| p.new_content.clone()),
                None => disk,
            };
            if ours == theirs {
                continue;
            }
            let content = if ours == original {
                theirs
            } else if let (Some(base), Some(local), Some(remote)) =
                (original, ours.as_ref(), theirs)
            {
                Some(
                    three_way_merge_text(&base, local, &remote)
                        .map_err(|e| format!("{rel} 合并冲突，{}", e.join("，")))?,
                )
            } else {
                return Err(format!("{rel} 新建或删除冲突"));
            };
            merged.push((rel, content));
        }
        if merged.is_empty() {
            return Ok(Vec::new());
        }
        let changes: Vec<_> = merged
            .iter()
            .map(|(rel, content)| (rel.as_str(), content.as_deref(), summary))
            .collect();
        self.propose_changes(task, &changes).await
    }
}
