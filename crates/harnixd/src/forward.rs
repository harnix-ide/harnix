//! 单隧道双向端口转发管理器与 `StreamKind::PortForward` 流量桥接（FR-G4）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use harnix_protocol::{
    MuxServerHandle, MuxStream, PortForwardOpenReq, PortForwardOpenResp, PortForwardReq,
    PortForwardResp, PortForwardSpec, StreamKind, read_frame, write_frame,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;

use crate::events::EventLog;

struct ManagedForward {
    spec: PortForwardSpec,
    task: Option<JoinHandle<()>>,
}

/// 管理单服务端生命周期内的 `local` / `remote` 端口转发规则。
pub struct PortForwardManager {
    next_id: AtomicU64,
    forwards: Mutex<HashMap<String, ManagedForward>>,
    active_muxes: AsyncMutex<Vec<(u64, MuxServerHandle)>>,
}

impl Default for PortForwardManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PortForwardManager {
    /// 创建空端口转发管理器。
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            forwards: Mutex::new(HashMap::new()),
            active_muxes: AsyncMutex::new(Vec::new()),
        }
    }

    /// 登记已通过鉴权的客户端 `MuxServerHandle`，供 `remote` 端口转发反开子流使用。
    pub async fn register_mux(&self, conn_id: u64, handle: MuxServerHandle) {
        let mut guard = self.active_muxes.lock().await;
        guard.retain(|(id, _)| *id != conn_id);
        guard.push((conn_id, handle));
    }

    /// 在客户端连接断开时注销其 `MuxServerHandle`，避免覆盖或拖死仍在存活的主连接。
    pub async fn unregister_mux(&self, conn_id: u64) {
        let mut guard = self.active_muxes.lock().await;
        guard.retain(|(id, _)| *id != conn_id);
    }

    /// 处理控制面 `PortForwardReq`（`"add"` / `"remove"` / `"list"`）。
    pub async fn handle_control(
        self: &Arc<Self>,
        req: &PortForwardReq,
        events: &EventLog,
    ) -> PortForwardResp {
        match req.action.trim().to_ascii_lowercase().as_str() {
            "list" => PortForwardResp {
                ok: true,
                message: "已列举当前转发规则".to_string(),
                forwards: self.list_specs(),
            },
            "remove" => {
                let removed = {
                    let mut guard = self.forwards.lock().expect("forwards poisoned");
                    guard.remove(req.id.trim())
                };
                if let Some(mut item) = removed {
                    if let Some(task) = item.task.take() {
                        task.abort();
                    }
                    events.record(
                        "port_forward_remove",
                        "",
                        format!("移除端口转发 {}", req.id),
                    );
                    PortForwardResp {
                        ok: true,
                        message: format!("已停止并移除 {}", req.id),
                        forwards: self.list_specs(),
                    }
                } else {
                    PortForwardResp {
                        ok: false,
                        message: format!("未找到转发规则: {}", req.id),
                        forwards: self.list_specs(),
                    }
                }
            }
            "add" => self.add_forward(req, events).await,
            other => PortForwardResp {
                ok: false,
                message: format!("未知端口转发动作: {other}"),
                forwards: self.list_specs(),
            },
        }
    }

    async fn add_forward(
        self: &Arc<Self>,
        req: &PortForwardReq,
        events: &EventLog,
    ) -> PortForwardResp {
        let dir = req.direction.trim().to_ascii_lowercase();
        if !matches!(dir.as_str(), "local" | "remote") {
            return PortForwardResp {
                ok: false,
                message: format!("不支持的转发方向: {}（仅支持 local/remote）", req.direction),
                forwards: self.list_specs(),
            };
        }

        let bind_host = if req.bind_host.trim().is_empty() {
            "127.0.0.1".to_string()
        } else {
            req.bind_host.trim().to_string()
        };
        if !matches!(bind_host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            return PortForwardResp {
                ok: false,
                message: format!("安全限制：仅允许绑定本机回环地址，收到 {bind_host}"),
                forwards: self.list_specs(),
            };
        }

        let target_host = if req.target_host.trim().is_empty() {
            "127.0.0.1".to_string()
        } else {
            req.target_host.trim().to_string()
        };
        if req.target_port == 0 || req.target_port > u16::MAX as u32 {
            return PortForwardResp {
                ok: false,
                message: format!("目标端口非法: {}", req.target_port),
                forwards: self.list_specs(),
            };
        }
        if req.bind_port > u16::MAX as u32 {
            return PortForwardResp {
                ok: false,
                message: format!("绑定端口非法: {}", req.bind_port),
                forwards: self.list_specs(),
            };
        }

        let id = if req.id.trim().is_empty() {
            format!("pf-{}", self.next_id.fetch_add(1, Ordering::SeqCst))
        } else {
            req.id.trim().to_string()
        };

        if dir == "local" {
            let spec = PortForwardSpec {
                id: id.clone(),
                direction: dir,
                bind_host,
                bind_port: req.bind_port,
                target_host,
                target_port: req.target_port,
                active: true,
                status: "已注册（等待客户端本地监听连接）".to_string(),
            };
            self.forwards
                .lock()
                .expect("forwards poisoned")
                .insert(id.clone(), ManagedForward { spec, task: None });
            events.record("port_forward_add", "", format!("新增 local 转发 {id}"));
            return PortForwardResp {
                ok: true,
                message: format!("已新增 local 转发 {id}"),
                forwards: self.list_specs(),
            };
        }

        let bind_addr = format!("{bind_host}:{}", req.bind_port);
        let listener = match TcpListener::bind(&bind_addr).await {
            Ok(l) => l,
            Err(err) => {
                return PortForwardResp {
                    ok: false,
                    message: format!("服务端绑定 {bind_addr} 失败: {err}"),
                    forwards: self.list_specs(),
                };
            }
        };
        let actual_port = listener
            .local_addr()
            .map(|a| u32::from(a.port()))
            .unwrap_or(req.bind_port);

        let mgr = Arc::clone(self);
        let fwd_id = id.clone();
        let tgt_host = target_host.clone();
        let tgt_port = req.target_port;
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut tcp, _)) = listener.accept().await else {
                    break;
                };
                let muxes: Vec<MuxServerHandle> = mgr
                    .active_muxes
                    .lock()
                    .await
                    .iter()
                    .rev()
                    .map(|(_, h)| h.clone())
                    .collect();
                if muxes.is_empty() {
                    continue;
                }
                let fid = fwd_id.clone();
                let th = tgt_host.clone();
                tokio::spawn(async move {
                    let mut opened = None;
                    for mux in muxes {
                        if let Ok(stream) = mux.open_stream(StreamKind::PortForward, 0).await {
                            opened = Some(stream);
                            break;
                        }
                    }
                    let Some(mut stream) = opened else {
                        return;
                    };
                    let mut wbuf = Vec::with_capacity(128);
                    let mut rbuf = Vec::with_capacity(128);
                    let open = PortForwardOpenReq {
                        forward_id: fid,
                        target_host: th,
                        target_port: tgt_port,
                    };
                    if write_frame(&mut stream, &open, &mut wbuf).await.is_err() {
                        return;
                    }
                    let Ok(Some(resp)) =
                        read_frame::<_, PortForwardOpenResp>(&mut stream, &mut rbuf).await
                    else {
                        return;
                    };
                    if !resp.accepted {
                        return;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                });
            }
        });

        let spec = PortForwardSpec {
            id: id.clone(),
            direction: "remote".to_string(),
            bind_host,
            bind_port: actual_port,
            target_host,
            target_port: req.target_port,
            active: true,
            status: format!("远端监听 127.0.0.1:{actual_port} 中"),
        };
        if let Some(mut old) = self.forwards.lock().expect("forwards poisoned").insert(
            id.clone(),
            ManagedForward {
                spec,
                task: Some(task),
            },
        ) && let Some(prev_task) = old.task.take()
        {
            prev_task.abort();
        }
        events.record(
            "port_forward_add",
            "",
            format!(
                "新增 remote 转发 {id} 127.0.0.1:{actual_port} -> {}:{}",
                req.target_host, req.target_port
            ),
        );

        PortForwardResp {
            ok: true,
            message: format!("已启动 remote 转发 127.0.0.1:{actual_port}"),
            forwards: self.list_specs(),
        }
    }

    pub fn list_specs(&self) -> Vec<PortForwardSpec> {
        let guard = self.forwards.lock().expect("forwards poisoned");
        let mut out: Vec<PortForwardSpec> = guard.values().map(|m| m.spec.clone()).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// 停止并清理全部远端监听任务。
    pub fn shutdown_all(&self) {
        let mut guard = self.forwards.lock().expect("forwards poisoned");
        for (_, mut item) in guard.drain() {
            if let Some(task) = item.task.take() {
                task.abort();
            }
        }
    }
}

/// 处理客户端发起的 `StreamKind::PortForward`（用于 `local` 方向正向隧道）。
pub async fn handle_port_forward_stream(
    mut stream: MuxStream,
    mut rbuf: Vec<u8>,
    mut wbuf: Vec<u8>,
) {
    let req: PortForwardOpenReq = match read_frame(&mut stream, &mut rbuf).await {
        Ok(Some(r)) => r,
        _ => return,
    };

    if req.target_port == 0 || req.target_port > u16::MAX as u32 {
        let deny = PortForwardOpenResp {
            accepted: false,
            error_message: format!("目标端口非法: {}", req.target_port),
        };
        let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
        return;
    }

    let host = if req.target_host.trim().is_empty() {
        "127.0.0.1"
    } else {
        req.target_host.trim()
    };
    let addr = format!("{host}:{}", req.target_port);

    let mut tcp = match TcpStream::connect(&addr).await {
        Ok(s) => s,
        Err(err) => {
            let deny = PortForwardOpenResp {
                accepted: false,
                error_message: format!("远端连接 {addr} 失败: {err}"),
            };
            let _ = write_frame(&mut stream, &deny, &mut wbuf).await;
            return;
        }
    };

    let ack = PortForwardOpenResp {
        accepted: true,
        error_message: String::new(),
    };
    if write_frame(&mut stream, &ack, &mut wbuf).await.is_err() {
        return;
    }

    let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
}
