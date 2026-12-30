use super::{PluginError, PluginHost, RequestContext, scope::to_proto_instance};
use harnix_plugin::HandlerKind;
use harnix_protocol::PluginInvokeReq;
use serde_json::{Value, json};

impl PluginHost {
    /// 校验面板提交时的实例，不能把旧快捷键转给重载后的新代码。
    pub async fn run_palette_command(
        &self,
        ctx: &RequestContext,
        req: &PluginInvokeReq,
    ) -> Result<String, PluginError> {
        let invalid = || PluginError::new("INVALID_REQUEST", "命令请求缺少目标或参数无效");
        let stale = || PluginError::new("PLUGIN_STALE", "命令已停用或重载，请刷新目录");
        if req.turn.is_some() || req.role.is_some() || req.args.len() > 256 * 1024 {
            return Err(invalid());
        }
        let target = req.command.as_ref().ok_or_else(invalid)?;
        let (id, name) = target.full_name.split_once(':').ok_or_else(invalid)?;
        let _lease = self.scopes.begin_use(&ctx.workspace_root, id)?;
        let current = || {
            let snap = self.snapshot(&ctx.workspace_root);
            if snap.revision != ctx.catalog_revision
                || !snap
                    .instances
                    .get(id)
                    .is_some_and(|i| Some(to_proto_instance(&i.reference)) == target.instance)
                || self.current_control_gen_fn(ctx.control_generation)(&ctx.workspace_root)
                    != ctx.control_generation
            {
                return Err(stale());
            }
            self.check_running(&ctx.workspace_root, id)?;
            Ok(snap)
        };
        let snap = current()?;
        let handler = snap
            .resources
            .get(id)
            .and_then(|pkg| {
                pkg.package
                    .manifest
                    .contributions
                    .palette_commands
                    .iter()
                    .find(|c| c.id == name)
            })
            .and_then(|c| c.handler)
            .ok_or_else(stale)?;
        let args = if req.args.is_empty() {
            "{}"
        } else {
            req.args.as_str()
        };
        harnix_plugin::manifest::check_json_duplicate_keys(args.as_bytes(), "args")
            .map_err(|_| invalid())?;
        let value: Value = serde_json::from_str(args).map_err(|_| invalid())?;
        if !value.is_object() {
            return Err(invalid());
        }
        self.journal.record(
            "plugin_command",
            &ctx.user_id,
            &ctx.workspace_root,
            id,
            "started",
            json!({"command":name, "request_id":req.request_id}),
        )?;
        let result = match handler {
            HandlerKind::Wasm => {
                #[cfg(feature = "wasm-plugins")]
                {
                    self.run_wasm_command(ctx, id, name, args, true, true).await
                }
                #[cfg(not(feature = "wasm-plugins"))]
                {
                    Err(PluginError::new("RUNTIME_UNAVAILABLE", "未编译 WASM 支持"))
                }
            }
            HandlerKind::Process => {
                self.require_svn_vcs_grant(ctx, id, name)?;
                self.call_process(
                    ctx,
                    id,
                    "commands.run_command",
                    json!({"command_id": name, "args": value}).to_string(),
                )
                .await
                .map(|out| out.result_json)
            }
        };
        let result = result.and_then(|output| {
            current()?;
            if output.len() > 1024 * 1024 {
                return Err(PluginError::new(
                    "FRAME_TOO_LARGE",
                    "插件命令输出超过 1 MiB",
                ));
            }
            Ok(output)
        });
        let _ = self.journal.record(
            "plugin_command",
            &ctx.user_id,
            &ctx.workspace_root,
            id,
            if result.is_ok() {
                "completed"
            } else {
                "failed"
            },
            json!({
                "command": name,
                "request_id": req.request_id,
                "error": result.as_ref().err().map(|e| &e.code),
            }),
        );
        result
    }
}
