//! 第一方 L3 独立进程 SVN 插件二进制（支持显式 `protobuf-v1` / `jsonrpc-2.0` 双协议）。

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use harnix_plugin::l3::{
    L3_PROTOCOL_VERSION, L3Chunk, L3HandshakeResp, L3Message, L3Protocol, L3Response,
    MAX_L3_MESSAGE_BYTES, encode_frame, try_decode_frame,
};
use harnixd::plugins::svn::{MockSvnBackend, SvnBackend, SvnService, SystemSvnBackend};
use harnixd::plugins::svn_ui::{self, SvnUiSession};
use serde_json::Value;

enum AnyBackend {
    Mock(MockSvnBackend),
    System(SystemSvnBackend),
}

impl SvnBackend for AnyBackend {
    fn probe(
        &self,
    ) -> Result<harnixd::plugins::svn::SvnProbeInfo, harnixd::plugins::svn::SvnError> {
        match self {
            Self::Mock(m) => m.probe(),
            Self::System(s) => s.probe(),
        }
    }

    fn exec(
        &self,
        workspace_root: &std::path::Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<harnixd::plugins::svn::SvnRawOutput, harnixd::plugins::svn::SvnError> {
        match self {
            Self::Mock(m) => m.exec(workspace_root, args, timeout),
            Self::System(s) => s.exec(workspace_root, args, timeout),
        }
    }

    fn exec_cancellable(
        &self,
        workspace_root: &std::path::Path,
        args: &[String],
        timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<harnixd::plugins::svn::SvnRawOutput, harnixd::plugins::svn::SvnError> {
        match self {
            Self::Mock(m) => m.exec_cancellable(workspace_root, args, timeout, cancel),
            Self::System(s) => s.exec_cancellable(workspace_root, args, timeout, cancel),
        }
    }
}

fn write_msg(
    out: &mut impl Write,
    proto: L3Protocol,
    limit: usize,
    msg: &L3Message,
) -> io::Result<()> {
    let frame = encode_frame(proto, msg, limit).map_err(io::Error::other)?;
    out.write_all(&frame)?;
    out.flush()
}

fn main() {
    let mut proto_raw = String::from("protobuf-v1");
    let mut use_mock = false;
    let mut svn_bin: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--protocol" => {
                if let Some(p) = args.next() {
                    proto_raw = p;
                }
            }
            "--mock" => use_mock = true,
            "--svn-bin" => {
                if let Some(p) = args.next() {
                    svn_bin = Some(PathBuf::from(p));
                }
            }
            _ => {}
        }
    }

    let proto = match L3Protocol::parse(&proto_raw) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e}");
            std::process::exit(2);
        }
    };

    let (tx, rx) = mpsc::sync_channel(8);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut raw = Vec::new();
        let mut limit = MAX_L3_MESSAGE_BYTES;
        let mut chunk = [0u8; 4096];
        loop {
            match stdin.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                    loop {
                        match try_decode_frame(proto, &mut raw, limit) {
                            Ok(Some(msg)) => {
                                if let L3Message::HandshakeReq(req) = &msg {
                                    limit = limit.min(req.max_message_bytes as usize);
                                }
                                if tx.send(msg).is_err() {
                                    return;
                                }
                            }
                            Ok(None) => break,
                            Err(e) => {
                                let _ = writeln!(io::stderr(), "{e}");
                                return;
                            }
                        }
                    }
                }
            }
        }
    });

    let mut stdout = io::stdout();
    let (ws, limit) = match rx.recv() {
        Ok(L3Message::HandshakeReq(req)) => {
            let accepted = req.protocol_version == L3_PROTOCOL_VERSION
                && req.max_message_bytes >= 1024
                && semver::Version::parse(&req.host_api_version).is_ok_and(|v| v.major == 1);
            let limit = MAX_L3_MESSAGE_BYTES.min(req.max_message_bytes as usize);
            let resp = L3Message::HandshakeResp(L3HandshakeResp {
                accepted,
                protocol_version: L3_PROTOCOL_VERSION,
                api_version: "1.0.0".into(),
                interfaces: vec![
                    "svn".into(),
                    "views".into(),
                    "commands".into(),
                    "tools".into(),
                ],
                max_message_bytes: limit as u32,
                error: if accepted {
                    String::new()
                } else {
                    "protocol version mismatch".into()
                },
            });
            if write_msg(&mut stdout, proto, MAX_L3_MESSAGE_BYTES, &resp).is_err() || !accepted {
                return;
            }
            (PathBuf::from(req.workspace_id), limit)
        }
        _ => return,
    };

    let backend = if use_mock {
        AnyBackend::Mock(MockSvnBackend::default())
    } else {
        AnyBackend::System(SystemSvnBackend::new(svn_bin))
    };
    let svc = Arc::new(SvnService::new(backend));
    let ui_session = Arc::new(Mutex::new(SvnUiSession::default()));
    let out_shared = Arc::new(Mutex::new(stdout));
    let inflight: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));

    while let Ok(msg) = rx.recv() {
        match msg {
            L3Message::HealthPing(seq) => {
                let mut out = out_shared.lock().unwrap();
                if write_msg(&mut *out, proto, limit, &L3Message::HealthPong(seq)).is_err() {
                    return;
                }
            }
            L3Message::Cancel(c) => {
                if let Some(flag) = inflight.lock().unwrap().get(&c.target_id) {
                    flag.store(true, Ordering::Release);
                }
            }
            L3Message::Request(req) => {
                if use_mock && req.method == "test.slow" {
                    let mut cancelled = false;
                    for _ in 0..40 {
                        if let Ok(L3Message::Cancel(c)) = rx.recv_timeout(Duration::from_millis(25))
                            && c.target_id == req.id
                        {
                            cancelled = true;
                            break;
                        }
                    }
                    let resp = if cancelled {
                        L3Response {
                            id: req.id,
                            ok: false,
                            result_json: String::new(),
                            error_code: "CANCELLED".into(),
                            error_message: "request cancelled".into(),
                        }
                    } else {
                        L3Response {
                            id: req.id,
                            ok: true,
                            result_json: r#"{"done":true}"#.into(),
                            error_code: String::new(),
                            error_message: String::new(),
                        }
                    };
                    let mut out = out_shared.lock().unwrap();
                    if write_msg(&mut *out, proto, limit, &L3Message::Response(resp)).is_err() {
                        return;
                    }
                    continue;
                }
                if use_mock && (req.method == "test.crash" || req.method == "test.commit_crash") {
                    let _ = writeln!(
                        io::stderr(),
                        "fatal: Bearer super-secret-token password=my-pass-123"
                    );
                    let _ = io::stderr().flush();
                    std::process::exit(17);
                }

                let flag = Arc::new(AtomicBool::new(false));
                inflight.lock().unwrap().insert(req.id, Arc::clone(&flag));
                let svc_bg = Arc::clone(&svc);
                let ui_bg = Arc::clone(&ui_session);
                let out_bg = Arc::clone(&out_shared);
                let inflight_bg = Arc::clone(&inflight);
                let ws_bg = ws.clone();
                std::thread::spawn(move || {
                    let params: Value =
                        serde_json::from_str(&req.params_json).unwrap_or(Value::Null);
                    let res = match req.method.as_str() {
                        "views.on_ui_action" => {
                            let parsed =
                                serde_json::from_value::<harnix_plugin::ui::UiAction>(params)
                                    .map_err(|e| {
                                        harnixd::plugins::svn::SvnError::InvalidArgument(
                                            e.to_string(),
                                        )
                                    });
                            parsed.and_then(|action| {
                                let mut session = ui_bg.lock().unwrap();
                                svn_ui::handle_ui_action(
                                    &svc_bg,
                                    &ws_bg,
                                    &mut session,
                                    &action,
                                    Some(&flag),
                                )
                                .map(|val| (val.to_string(), None))
                            })
                        }
                        "commands.run_command" => {
                            let cmd_id = params
                                .get("command_id")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let args = params
                                .get("args")
                                .cloned()
                                .unwrap_or_else(|| serde_json::json!({}));
                            svn_ui::handle_command(&svc_bg, &ws_bg, cmd_id, &args, Some(&flag))
                        }
                        "tools.invoke_tool" => {
                            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                            let arguments_json = params
                                .get("arguments_json")
                                .and_then(Value::as_str)
                                .unwrap_or("{}");
                            let out = svn_ui::handle_tool(
                                &svc_bg,
                                &ws_bg,
                                name,
                                arguments_json,
                                Some(&flag),
                            );
                            Ok((out.to_string(), None))
                        }
                        _ => svc_bg.dispatch_with_cancel(&ws_bg, &req.method, &params, Some(&flag)),
                    };
                    inflight_bg.lock().unwrap().remove(&req.id);
                    let mut out = out_bg.lock().unwrap();
                    let resp = match res {
                        Ok((result_json, maybe_bytes)) => {
                            if let Some(bytes) = maybe_bytes {
                                let parts = bytes.chunks((limit / 8).min(64 * 1024));
                                let count = parts.len();
                                for (idx, part) in parts.enumerate() {
                                    if write_msg(
                                        &mut *out,
                                        proto,
                                        limit,
                                        &L3Message::Chunk(L3Chunk {
                                            request_id: req.id,
                                            seq: idx as u32,
                                            is_last: idx + 1 == count,
                                            payload: part.to_vec(),
                                        }),
                                    )
                                    .is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                            L3Response {
                                id: req.id,
                                ok: true,
                                result_json,
                                error_code: String::new(),
                                error_message: String::new(),
                            }
                        }
                        Err(e) => L3Response {
                            id: req.id,
                            ok: false,
                            result_json: String::new(),
                            error_code: e.code().into(),
                            error_message: e.to_string(),
                        },
                    };
                    let response = L3Message::Response(resp);
                    let frame = match encode_frame(proto, &response, limit) {
                        Ok(frame) => frame,
                        Err(harnix_plugin::l3::L3CodecError::MessageTooLarge { .. }) => {
                            let error = L3Message::Response(L3Response {
                                id: req.id,
                                ok: false,
                                result_json: String::new(),
                                error_code: if req.side_effectful {
                                    "RESULT_UNKNOWN"
                                } else {
                                    "RESULT_TOO_LARGE"
                                }
                                .into(),
                                error_message: "SVN 响应过大，请缩小查询范围或核对写入结果".into(),
                            });
                            let Ok(frame) = encode_frame(proto, &error, limit) else {
                                return;
                            };
                            frame
                        }
                        Err(_) => return,
                    };
                    let _ = out.write_all(&frame).and_then(|_| out.flush());
                });
            }
            _ => {}
        }
    }
}
