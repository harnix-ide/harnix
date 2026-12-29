//! 第一方 L3 独立进程 SVN 插件二进制（支持显式 `protobuf-v1` / `jsonrpc-2.0` 双协议）。

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use harnix_plugin::l3::{
    L3_PROTOCOL_VERSION, L3Chunk, L3HandshakeResp, L3Message, L3Protocol, L3Response,
    MAX_L3_MESSAGE_BYTES, encode_frame, try_decode_frame,
};
use harnixd::plugins::svn::{MockSvnBackend, SvnBackend, SvnService, SystemSvnBackend};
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

    let mut stdout = io::stdout().lock();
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
                interfaces: vec!["svn".into()],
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
    let svc = SvnService::new(backend);

    while let Ok(msg) = rx.recv() {
        match msg {
            L3Message::HealthPing(seq) => {
                if write_msg(&mut stdout, proto, limit, &L3Message::HealthPong(seq)).is_err() {
                    return;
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
                    if write_msg(&mut stdout, proto, limit, &L3Message::Response(resp)).is_err() {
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

                let params: Value = serde_json::from_str(&req.params_json).unwrap_or(Value::Null);
                let resp = match svc.dispatch(&ws, &req.method, &params) {
                    Ok((result_json, maybe_bytes)) => {
                        if let Some(bytes) = maybe_bytes {
                            // 以分块流发送完整 diff 字节
                            // 给 JSON 编码后的字节数组和分块头留空间。
                            let parts = bytes.chunks((limit / 8).min(64 * 1024));
                            let count = parts.len();
                            for (idx, part) in parts.enumerate() {
                                if write_msg(
                                    &mut stdout,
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
                if stdout
                    .write_all(&frame)
                    .and_then(|_| stdout.flush())
                    .is_err()
                {
                    return;
                }
            }
            _ => {}
        }
    }
}
