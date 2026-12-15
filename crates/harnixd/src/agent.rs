//! `harnixd` 侧 Agent 运行时托管与控制/事件流分发。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use harnix_agent::crypto::sha256_hex;
use harnix_agent::{
    AgentRunRequest, AgentRuntime, AgentRuntimeConfig, DataEgressMode, DegradePolicy,
};
use harnix_protocol::{
    AgentActiveGrant, AgentAuditExportReq, AgentAuditExportResp, AgentAuditVerifyReq,
    AgentAuditVerifyResp, AgentCancelReq, AgentCancelResp, AgentEventsSubReq,
    AgentGrantDecisionReq, AgentGrantDecisionResp, AgentPatchDecisionReq, AgentPatchDecisionResp,
    AgentPendingGrant, AgentPendingPatch, AgentProvenanceReq, AgentProvenanceResp,
    AgentProvenanceSummary, AgentRoleInfo, AgentRollbackReq, AgentRollbackResp, AgentRunReq,
    AgentRunResp, AgentShadowSnapshot, AgentStatusReq, AgentStatusResp, AgentStreamEvent,
    MuxStream, default_runtime_dir, read_frame, write_frame,
};
use harnix_workspace::{AgentConfig, load_resolved_config};
use tokio::sync::Mutex;

use crate::events::EventLog;

/// 按工作区路径隔离管理的 Agent 运行时表。
pub struct AgentManager {
    runtime_dir: PathBuf,
    workspaces: Mutex<HashMap<PathBuf, Arc<AgentRuntime>>>,
}

impl AgentManager {
    pub fn new(runtime_dir: PathBuf) -> Self {
        Self {
            runtime_dir,
            workspaces: Mutex::new(HashMap::new()),
        }
    }

    pub async fn get_or_open(&self, workspace_root: &str) -> Result<Arc<AgentRuntime>, String> {
        let root = PathBuf::from(workspace_root);
        if !root.is_dir() {
            return Err(format!("工作区目录不存在: {workspace_root}"));
        }
        let canon = root.canonicalize().unwrap_or(root);

        let user_dir = default_runtime_dir()
            .ok()
            .and_then(|d| d.parent().map(Path::to_path_buf));
        let resolved = load_resolved_config(user_dir.as_deref(), &canon);
        let runtime_cfg = map_agent_config(&resolved.effective.agent);

        let mut guard = self.workspaces.lock().await;
        if let Some(rt) = guard.get(&canon) {
            rt.update_config(runtime_cfg).await;
            return Ok(Arc::clone(rt));
        }

        let ws_hash = &sha256_hex(canon.to_string_lossy().as_bytes())[..16];
        let state_dir = self.runtime_dir.join("agent-state").join(ws_hash);
        // 检查点独立存放在日志链之外目录，防尾部截断攻击（D67）
        let ckpt_path = self
            .runtime_dir
            .join("agent-checkpoints")
            .join(format!("{ws_hash}.ckpt.json"));

        let rt = AgentRuntime::open(canon.clone(), state_dir, ckpt_path, runtime_cfg)
            .map_err(|e| format!("初始化 Agent 运行时失败: {e}"))?;
        guard.insert(canon, Arc::clone(&rt));
        Ok(rt)
    }

    pub async fn handle_run(
        &self,
        req: &AgentRunReq,
        events: &EventLog,
    ) -> Result<AgentRunResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let egress_override = if req.egress_mode.trim().is_empty() {
            None
        } else {
            DataEgressMode::parse_str(&req.egress_mode)
        };
        let active_file =
            (!req.active_file.trim().is_empty()).then(|| PathBuf::from(&req.active_file));
        let run_req = AgentRunRequest {
            workspace_root: PathBuf::from(&req.workspace_root),
            prompt: req.prompt.clone(),
            role: req.role.clone(),
            active_file,
            provider_override: (!req.provider_override.trim().is_empty())
                .then(|| req.provider_override.clone()),
            model_override: (!req.model_override.trim().is_empty())
                .then(|| req.model_override.clone()),
            base_url_override: (!req.base_url_override.trim().is_empty())
                .then(|| req.base_url_override.clone()),
            api_key_override: (!req.api_key_override.trim().is_empty())
                .then(|| req.api_key_override.clone()),
            egress_mode_override: egress_override,
            extra_instruction_files: Vec::new(),
            max_steps: None,
            implementer_model: (!req.implementer_model.trim().is_empty())
                .then(|| req.implementer_model.clone()),
            enable_package_proxy: req.enable_package_proxy,
            proxy_offline_only: req.proxy_offline_only,
        };

        events.record(
            "agent_run",
            &req.workspace_root,
            format!("启动 Agent 顾问任务 (role={})", req.role),
        );

        match rt.run_advisor_task(run_req).await {
            Ok(prov) => Ok(AgentRunResp {
                ok: true,
                task_id: prov.task_id,
                status: prov.status,
                assistant_summary: prov.assistant_summary,
                role: prov.role,
                provider: prov.model_binding.provider,
                model: prov.model_binding.model,
                model_source_layer: prov.model_binding.source_layer,
                binding_warnings: prov.model_binding.warnings,
                loaded_instructions: prov.loaded_instructions,
                degradations: prov
                    .degradations
                    .into_iter()
                    .map(|d| format!("[{}] {}", d.capability, d.message))
                    .collect(),
                input_tokens: prov.total_input_tokens,
                output_tokens: prov.total_output_tokens,
                message: "任务执行完成".to_string(),
            }),
            Err(err) => Ok(AgentRunResp {
                ok: false,
                task_id: String::new(),
                status: "failed".to_string(),
                assistant_summary: String::new(),
                role: req.role.clone(),
                provider: req.provider_override.clone(),
                model: req.model_override.clone(),
                model_source_layer: String::new(),
                binding_warnings: Vec::new(),
                loaded_instructions: Vec::new(),
                degradations: Vec::new(),
                input_tokens: 0,
                output_tokens: 0,
                message: err,
            }),
        }
    }

    pub async fn handle_cancel(&self, req: &AgentCancelReq) -> Result<AgentCancelResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let cancelled = rt.cancel_task(&req.task_id).await;
        Ok(AgentCancelResp {
            ok: cancelled,
            message: if cancelled {
                format!("已取消任务 {}", req.task_id)
            } else {
                format!("未找到运行中任务 {}", req.task_id)
            },
        })
    }

    pub async fn handle_patch_decision(
        &self,
        req: &AgentPatchDecisionReq,
        events: &EventLog,
    ) -> Result<AgentPatchDecisionResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .decide_patch(
                &req.patch_id,
                req.approved,
                req.is_trusted_input,
                &req.approval_token,
                &req.dirty_files,
            )
            .await
        {
            Ok((patch, snap)) => {
                let snap_id = snap.map(|s| s.id).unwrap_or_default();
                events.record(
                    "agent_patch_decision",
                    &req.workspace_root,
                    format!(
                        "补丁 {} -> {} (snap={})",
                        patch.patch_id, patch.status, snap_id
                    ),
                );
                Ok(AgentPatchDecisionResp {
                    ok: true,
                    patch_id: patch.patch_id,
                    status: patch.status,
                    snapshot_id: snap_id.clone(),
                    message: if req.approved {
                        format!("补丁已安全落地（回滚快照 {snap_id}）")
                    } else {
                        "已拒绝该补丁".to_string()
                    },
                })
            }
            Err(err) => Ok(AgentPatchDecisionResp {
                ok: false,
                patch_id: req.patch_id.clone(),
                status: "error".to_string(),
                snapshot_id: String::new(),
                message: err,
            }),
        }
    }

    pub async fn handle_grant_decision(
        &self,
        req: &AgentGrantDecisionReq,
        events: &EventLog,
    ) -> Result<AgentGrantDecisionResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .decide_grant(
                &req.request_id,
                req.approved,
                req.is_trusted_input,
                &req.approval_token,
            )
            .await
        {
            Ok((pending, grant)) => {
                let grant_id = grant.map(|g| g.grant_id).unwrap_or_default();
                events.record(
                    "agent_grant_decision",
                    &req.workspace_root,
                    format!(
                        "授权申请 {} -> {} ({})",
                        pending.request_id, pending.status, grant_id
                    ),
                );
                Ok(AgentGrantDecisionResp {
                    ok: true,
                    request_id: pending.request_id,
                    grant_id,
                    status: pending.status,
                    message: "授权审批已处理".to_string(),
                })
            }
            Err(err) => Ok(AgentGrantDecisionResp {
                ok: false,
                request_id: req.request_id.clone(),
                grant_id: String::new(),
                status: "error".to_string(),
                message: err,
            }),
        }
    }

    pub async fn handle_status(&self, req: &AgentStatusReq) -> Result<AgentStatusResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let snap = rt.status_snapshot().await;
        Ok(AgentStatusResp {
            active_task_id: snap.active_task_id.unwrap_or_default(),
            active_task_status: snap.active_task_status,
            roles: snap
                .roles
                .into_iter()
                .map(|r| AgentRoleInfo {
                    name: r.name,
                    title: r.title,
                    description: r.description,
                    source: r.source,
                })
                .collect(),
            pending_patches: snap
                .pending_patches
                .into_iter()
                .map(|p| AgentPendingPatch {
                    patch_id: p.patch_id,
                    task_id: p.task_id,
                    rel_path: p.rel_path,
                    summary: p.summary,
                    unified_diff: p.unified_diff,
                    human_exec_trigger_warning: p.human_exec_trigger_warning.unwrap_or_default(),
                    approval_token: p.approval_token,
                    status: p.status,
                })
                .collect(),
            pending_grants: snap
                .pending_grants
                .into_iter()
                .map(|g| AgentPendingGrant {
                    request_id: g.request_id,
                    task_id: g.task_id,
                    profile: g.profile.as_str().to_string(),
                    reason: g.reason,
                    command_preview: g.command_preview,
                    approval_token: g.approval_token,
                    status: g.status,
                })
                .collect(),
            active_grants: snap
                .active_grants
                .into_iter()
                .map(|g| AgentActiveGrant {
                    grant_id: g.grant_id,
                    profile: g.profile.as_str().to_string(),
                    scope: g.scope,
                    revoked: g.revoked,
                })
                .collect(),
            snapshots: snap
                .snapshots
                .into_iter()
                .map(|s| AgentShadowSnapshot {
                    id: s.id,
                    label: s.label,
                    created_ms: s.created_ms,
                    git_commit: s.git_commit,
                })
                .collect(),
            audit_head_seq: snap.audit_head_seq,
            audit_head_hash: snap.audit_head_hash,
            audit_ok: snap.audit_ok,
        })
    }

    pub async fn handle_audit_verify(
        &self,
        req: &AgentAuditVerifyReq,
    ) -> Result<AgentAuditVerifyResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let rep = rt.verify_audit().await;
        Ok(AgentAuditVerifyResp {
            ok: rep.ok,
            entry_count: rep.entry_count,
            head_seq: rep.head_seq,
            head_hash: rep.head_hash,
            checkpoint_seq: rep.checkpoint_seq,
            summary: rep.summary,
        })
    }

    pub async fn handle_audit_export(
        &self,
        req: &AgentAuditExportReq,
    ) -> Result<AgentAuditExportResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .export_audit_jsonl(req.confirmed, &req.exporter, Path::new(&req.dest_path))
            .await
        {
            Ok(cnt) => Ok(AgentAuditExportResp {
                ok: true,
                exported_count: cnt,
                dest_path: req.dest_path.clone(),
                message: format!("已导出 {cnt} 条带水印脱敏审计记录"),
            }),
            Err(err) => Ok(AgentAuditExportResp {
                ok: false,
                exported_count: 0,
                dest_path: req.dest_path.clone(),
                message: err,
            }),
        }
    }

    pub async fn handle_provenance(
        &self,
        req: &AgentProvenanceReq,
    ) -> Result<AgentProvenanceResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        let list = rt
            .list_provenance()
            .map_err(|e| format!("读取任务溯源列表失败: {e}"))?;
        let entries = list
            .into_iter()
            .map(|p| AgentProvenanceSummary {
                task_id: p.task_id,
                role: p.role,
                provider: p.model_binding.provider,
                model: p.model_binding.model,
                status: p.status,
                prompt: p.prompt,
                created_ms: p.created_ms,
            })
            .collect();

        let detail_json = if req.task_id.trim().is_empty() {
            String::new()
        } else {
            let prov = rt
                .load_provenance(&req.task_id)
                .map_err(|e| format!("加载任务溯源详情失败: {e}"))?;
            serde_json::to_string_pretty(&prov).unwrap_or_default()
        };
        Ok(AgentProvenanceResp {
            entries,
            detail_json,
        })
    }

    pub async fn handle_rollback(
        &self,
        req: &AgentRollbackReq,
        events: &EventLog,
    ) -> Result<AgentRollbackResp, String> {
        let rt = self.get_or_open(&req.workspace_root).await?;
        match rt
            .rollback_snapshot(&req.snapshot_id, req.is_trusted_input)
            .await
        {
            Ok(snap) => {
                events.record(
                    "agent_rollback",
                    &req.workspace_root,
                    format!("已回滚影子快照 {} ({})", snap.id, snap.git_commit),
                );
                Ok(AgentRollbackResp {
                    ok: true,
                    snapshot_id: snap.id,
                    message: "工作区已恢复至选定外部快照状态".to_string(),
                })
            }
            Err(err) => Ok(AgentRollbackResp {
                ok: false,
                snapshot_id: req.snapshot_id.clone(),
                message: err,
            }),
        }
    }

    pub async fn shutdown_all(&self) {
        let runtimes: Vec<Arc<AgentRuntime>> =
            self.workspaces.lock().await.values().cloned().collect();
        for rt in runtimes {
            rt.shutdown().await;
        }
    }
}

/// 处理 `StreamKind::AgentEvents = 4` 流式推送，采用单拥有者 `tokio::select!` 避免读写分离死锁。
pub async fn handle_agent_events_stream(
    mut stream: MuxStream,
    mgr: Arc<AgentManager>,
    mut rbuf: Vec<u8>,
    mut wbuf: Vec<u8>,
) {
    let sub: AgentEventsSubReq = match read_frame(&mut stream, &mut rbuf).await {
        Ok(Some(r)) => r,
        _ => return,
    };

    let rt = match mgr.get_or_open(&sub.workspace_root).await {
        Ok(r) => r,
        Err(msg) => {
            let ev = AgentStreamEvent {
                task_id: String::new(),
                kind: "error".to_string(),
                delta: msg,
                detail_json: String::new(),
                timestamp_ms: 0,
            };
            let _ = write_frame(&mut stream, &ev, &mut wbuf).await;
            return;
        }
    };

    let mut rx = rt.subscribe();
    let ready = AgentStreamEvent {
        task_id: String::new(),
        kind: "subscribed".to_string(),
        delta: "Agent 事件流已就绪".to_string(),
        detail_json: String::new(),
        timestamp_ms: 0,
    };
    if write_frame(&mut stream, &ready, &mut wbuf).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            ev_res = rx.recv() => {
                match ev_res {
                    Ok(ev) => {
                        let frame = AgentStreamEvent {
                            task_id: ev.task_id,
                            kind: ev.kind,
                            delta: ev.delta,
                            detail_json: ev.detail_json,
                            timestamp_ms: ev.timestamp_ms,
                        };
                        if write_frame(&mut stream, &frame, &mut wbuf).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            inbound = read_frame::<_, AgentEventsSubReq>(&mut stream, &mut rbuf) => {
                match inbound {
                    Ok(None) | Err(_) => break,
                    Ok(Some(_)) => {}
                }
            }
        }
    }
}

fn map_agent_config(cfg: &AgentConfig) -> AgentRuntimeConfig {
    AgentRuntimeConfig {
        default_provider: cfg.default_provider.clone(),
        default_model: cfg.default_model.clone(),
        default_role: cfg.default_role.clone(),
        base_url: cfg.base_url.clone(),
        egress_mode: DataEgressMode::parse_str(&cfg.egress_mode).unwrap_or_default(),
        role_bindings: cfg.role_bindings.clone(),
        project_model_override: cfg.project_model_override.clone(),
        extra_instruction_files: cfg.extra_instruction_files.clone(),
        max_grants_per_task: cfg.max_grants_per_task,
        task_max_steps: cfg.task_max_steps,
        checkpoint_interval: cfg.checkpoint_interval,
        degrade_policy: DegradePolicy::FailClosed,
        ..Default::default()
    }
}
