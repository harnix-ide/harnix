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

fn write_msg(out: &mut impl Write, proto: L3Protocol, msg: &L3Message) -> io::Result<()> {
    let frame = encode_frame(proto, msg, MAX_L3_MESSAGE_BYTES)
        .map_err(|e| io::Error::other(e.to_string()))?;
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

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match stdin.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                    loop {
                        match try_decode_frame(proto, &mut raw, MAX_L3_MESSAGE_BYTES) {
                            Ok(Some(msg)) => {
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
    let ws = match rx.recv() {
        Ok(L3Message::HandshakeReq(req)) => {
            let resp = L3Message::HandshakeResp(L3HandshakeResp {
                accepted: req.protocol_version == L3_PROTOCOL_VERSION,
                protocol_version: L3_PROTOCOL_VERSION,
                api_version: env!("CARGO_PKG_VERSION").into(),
                interfaces: vec!["svn".into()],
                max_message_bytes: MAX_L3_MESSAGE_BYTES as u32,
                error: if req.protocol_version == L3_PROTOCOL_VERSION {
                    String::new()
                } else {
                    "protocol version mismatch".into()
                },
            });
            if write_msg(&mut stdout, proto, &resp).is_err() {
                return;
            }
            PathBuf::from(req.workspace_id)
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
                let _ = write_msg(&mut stdout, proto, &L3Message::HealthPong(seq));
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
                    let _ = write_msg(&mut stdout, proto, &L3Message::Response(resp));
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

                let params: Value = serde_json::from_str(&req.params_json)
                    .unwrap_or(Value::Object(Default::default()));
                let resp = match svc.dispatch(&ws, &req.method, &params) {
                    Ok((result_json, maybe_bytes)) => {
                        if let Some(bytes) = maybe_bytes {
                            // 以分块流发送完整 diff 字节
                            let parts: Vec<&[u8]> = if bytes.is_empty() {
                                vec![]
                            } else {
                                bytes.chunks(128).collect()
                            };
                            for (idx, part) in parts.iter().enumerate() {
                                let _ = write_msg(
                                    &mut stdout,
                                    proto,
                                    &L3Message::Chunk(L3Chunk {
                                        request_id: req.id,
                                        seq: idx as u32,
                                        is_last: idx + 1 == parts.len(),
                                        payload: (*part).to_vec(),
                                    }),
                                );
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
                let _ = write_msg(&mut stdout, proto, &L3Message::Response(resp));
            }
            _ => {}
        }
    }
}
