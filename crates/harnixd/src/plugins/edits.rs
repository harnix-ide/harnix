//! 插件只提交候选内容。用户看到的差异和最终落盘的内容来自同一份提议。
use super::{
    PluginEditProposal, PluginError, PluginHost, RequestContext,
    journal::{self, Admission, RequestKey, RequestState},
};
use harnix_protocol::{PluginApplyResp, PluginManageReq};
use serde_json::json;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

pub(super) const MAX_BYTES: usize = 256 * 1024;
fn invalid() -> PluginError {
    PluginError::new("EDIT_STALE", "修改提议不存在、已失效或与预览不匹配")
}
fn io_error(e: std::io::Error) -> PluginError {
    PluginError::new("EDIT_IO_ERROR", e.to_string())
}

/// 区分空文件和不存在的文件。提议和确认时都检查每一级目录。
pub(super) fn read_original(root: &Path, path: &str) -> Result<Option<String>, PluginError> {
    if harnix_plugin::normalize_rel_path(path).as_deref() != Some(path)
        || path.chars().any(char::is_control)
        || root.canonicalize().map_err(io_error)? != root
    {
        return Err(invalid());
    }
    let target = root.join(path);
    let mut current = root.to_path_buf();
    for part in Path::new(path).components() {
        current.push(part);
        match current.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => {
                return Err(PluginError::new("INVALID_PATH", "禁止通过符号链接修改文件"));
            }
            Ok(meta) if current == target && !meta.is_file() => return Err(invalid()),
            Ok(meta) if current != target && !meta.is_dir() => return Err(invalid()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(e)),
        }
    }
    let mut text = String::new();
    fs::File::open(target)
        .map_err(io_error)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(io_error)?;
    if text.len() > MAX_BYTES {
        return Err(PluginError::new(
            "EDIT_TOO_LARGE",
            "原文件超过 256 KiB，无法完整预览",
        ));
    }
    Ok(Some(text))
}

impl PluginEditProposal {
    fn matches(&self, ctx: &RequestContext) -> bool {
        self.workspace_root == ctx.workspace_root
            && self.user_id == ctx.user_id
            && self.control_generation == ctx.control_generation
    }
    fn write(&self, check: impl Fn() -> Result<(), PluginError>) -> Result<(), PluginError> {
        let target = self.workspace_root.join(&self.path);
        let parent = target.parent().ok_or_else(invalid)?;
        let unchanged = || {
            if read_original(&self.workspace_root, &self.path)? != self.original {
                return Err(PluginError::new(
                    "EDIT_CONFLICT",
                    "文件已变化，请重新生成提议",
                ));
            }
            Ok(())
        };
        unchanged()?;
        fs::create_dir_all(parent).map_err(io_error)?;
        unchanged()?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
        tmp.write_all(self.new_content.as_bytes())
            .map_err(io_error)?;
        if self.original.is_some() {
            let permissions = fs::metadata(&target).map_err(io_error)?.permissions();
            tmp.as_file()
                .set_permissions(permissions)
                .map_err(io_error)?;
        }
        tmp.as_file().sync_all().map_err(io_error)?;
        check()?;
        unchanged()?;
        if self.original.is_none() {
            tmp.persist_noclobber(&target)
                .map_err(|e| io_error(e.error))?;
        } else {
            tmp.persist(&target).map_err(|e| io_error(e.error))?;
        }
        Ok(())
    }
}

impl PluginHost {
    pub(super) fn list_edits(&self, ctx: &RequestContext, target: &str) -> Vec<String> {
        let queue = self.edit_proposals.lock().unwrap();
        queue
            .values()
            .filter(|p| p.matches(ctx) && (target.is_empty() || target == p.proposal_id))
            .map(|p| {
                let mut item = json!({
                    "proposal_id": p.proposal_id,
                    "plugin_id": p.plugin_id,
                    "path": p.path,
                    "summary": p.summary,
                    "create": p.original.is_none(),
                });
                if !target.is_empty() {
                    item["diff"] = json!(p.diff);
                    item["digest"] = json!(p.digest);
                }
                item.to_string()
            })
            .collect()
    }

    pub(super) fn resolve_edit(
        &self,
        ctx: &RequestContext,
        req: &PluginManageReq,
        approve: bool,
    ) -> Result<u64, PluginError> {
        let key = RequestKey {
            user_id: ctx.user_id.clone(),
            workspace_root: ctx.workspace_root.clone(),
            request_id: req.request_id.clone(),
        };
        let digest = journal::sha256_bytes(
            json!(["plugin/edit", approve, req.target, req.digest])
                .to_string()
                .as_bytes(),
        );
        if let Admission::Existing(state) = self.requests.begin(key.clone(), digest)? {
            return match state {
                RequestState::CompletedApply(result) => Ok(result.revision),
                RequestState::Failed { code, message } => Err(PluginError::new(code, message)),
                _ => Err(PluginError::new("REQUEST_PENDING", "提议正在处理")),
            };
        }
        let result = self.consume_edit(ctx, req, approve);
        let state = match &result {
            Ok(()) => RequestState::CompletedApply(PluginApplyResp {
                revision: ctx.catalog_revision,
                ..Default::default()
            }),
            Err(e) => RequestState::Failed {
                code: e.code.clone(),
                message: e.message.clone(),
            },
        };
        self.requests.finish(&key, state)?;
        result.map(|_| ctx.catalog_revision)
    }

    fn consume_edit(
        &self,
        ctx: &RequestContext,
        req: &PluginManageReq,
        approve: bool,
    ) -> Result<(), PluginError> {
        let _write = self.edit_write.lock().unwrap();
        let root = &ctx.workspace_root;
        let edit = {
            let mut queue = self.edit_proposals.lock().unwrap();
            if !queue
                .get(&req.target)
                .is_some_and(|p| p.matches(ctx) && p.digest == req.digest)
            {
                return Err(invalid());
            }
            queue.remove(&req.target).ok_or_else(invalid)?
        };
        let id = &edit.plugin_id;
        let audit = |outcome| {
            self.journal.record(
                "plugin_edit",
                &ctx.user_id,
                root,
                id,
                outcome,
                json!({
                    "proposal_id": req.target,
                    "request_id": req.request_id,
                    "digest": req.digest,
                    "path": edit.path,
                }),
            )
        };
        let result = (|| {
            if !approve {
                return audit("rejected");
            }
            let _lease = self.scopes.begin_use(root, id)?;
            let check = || {
                if !self
                    .snapshot(root)
                    .instances
                    .get(id)
                    .is_some_and(|i| i.reference == edit.instance)
                {
                    return Err(invalid());
                }
                self.require_grant(
                    ctx,
                    id,
                    harnix_plugin::Action {
                        resource: "fs".into(),
                        action: "write".into(),
                        target: edit.path.clone(),
                        requires_write_control: true,
                        is_text_declaration_only: false,
                    },
                )
            };
            check()?;
            audit("approved")?;
            edit.write(check)?;
            let _ = audit("applied");
            self.emit_workspace_event(root, "file_saved", &json!({"path":edit.path}).to_string());
            Ok(())
        })();
        if result.is_err() {
            let _ = audit("failed");
        }
        self.notify_ui_view_updated(root, id, "*", std::time::Instant::now());
        result
    }
}
