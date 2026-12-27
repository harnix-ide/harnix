//! 协议编解码单元测试、端到端双工测试与 `proptest` 不变量测试（FR-A15）。

use harnix_protocol::{
    CancelReq, ConfigInspectReq, ControlEnvelope, EndpointKind, ErrorResp, EventPollReq,
    FileTransferChunk, FileTransferInitReq, FsListReq, FsReadReq, FsWriteReq, GitDiffReq, HelloReq,
    HelloResp, LspQueryReq, MAX_FRAME_BYTES, MuxClient, PingReq, PongResp, PortForwardOpenReq,
    PortForwardReq, PtyFrame, PtyOpenReq, PtyResize, RuntimeInfo, SearchReq, ServerInfoReq,
    ServerInfoResp, StreamHeader, StreamKind, StreamPriority, constant_time_eq, control_envelope,
    decode_frame, encode_frame, negotiate_version, pty_frame, read_frame, read_runtime_info,
    serve_connection, serve_connection_duplex, write_frame, write_runtime_info_atomic,
};
use proptest::prelude::*;
use prost::Message;

#[test]
fn lsp_index_status_keeps_unknown_distinct_from_ready() {
    use harnix_protocol::LspQueryResp;

    #[derive(Clone, PartialEq, Message)]
    struct PreviousReply {
        #[prost(string, tag = "1")]
        hover_markdown: String,
        #[prost(bool, tag = "8")]
        restarted: bool,
    }
    let old = PreviousReply {
        hover_markdown: "文档".into(),
        restarted: true,
    };
    let mut reply = LspQueryResp::decode(old.encode_to_vec().as_slice()).unwrap();
    assert_eq!(reply.indexing, None);
    for status in [Some(false), Some(true)] {
        reply.indexing = status;
        let bytes = reply.encode_to_vec();
        assert_eq!(PreviousReply::decode(bytes.as_slice()).unwrap(), old);
        assert_eq!(LspQueryResp::decode(bytes.as_slice()).unwrap(), reply);
    }
}

fn arb_payload() -> impl Strategy<Value = control_envelope::Payload> {
    prop_oneof![
        (any::<u64>(), any::<u64>()).prop_map(|(seq, client_time_ms)| {
            control_envelope::Payload::Ping(PingReq {
                seq,
                client_time_ms,
            })
        }),
        (any::<u64>(), any::<u64>()).prop_map(|(seq, server_time_ms)| {
            control_envelope::Payload::Pong(PongResp {
                seq,
                server_time_ms,
            })
        }),
        Just(control_envelope::Payload::ServerInfoReq(ServerInfoReq {})),
        (
            ".*",
            0u32..10,
            any::<u32>(),
            "[a-z0-9_-]{1,16}",
            "[a-z0-9_]{1,16}",
            any::<u64>(),
        )
            .prop_map(|(version, protocol_version, pid, os, arch, uptime_ms)| {
                control_envelope::Payload::ServerInfoResp(ServerInfoResp {
                    version,
                    protocol_version,
                    pid,
                    os,
                    arch,
                    uptime_ms,
                })
            }),
        any::<u64>()
            .prop_map(|target_id| control_envelope::Payload::Cancel(CancelReq { target_id })),
        ("[A-Z0-9_]{1,24}", ".*").prop_map(|(code, message)| {
            control_envelope::Payload::Error(ErrorResp { code, message })
        }),
    ]
}

proptest! {
    #[test]
    fn prop_hello_req_round_trip(
        min_version in 0u32..100,
        max_version in 0u32..100,
        client_id in ".*",
        client_version in ".*",
        token in "[a-f0-9]{0,64}",
    ) {
        let req = HelloReq {
            min_version,
            max_version,
            client_id,
            client_version,
            token,
            features: Vec::new(),
        };
        let mut buf = Vec::new();
        encode_frame(&req, &mut buf).expect("encode HelloReq");
        let decoded: HelloReq = decode_frame(&buf).expect("decode HelloReq");
        prop_assert_eq!(decoded, req);
    }

    #[test]
    fn prop_control_envelope_round_trip(
        id in any::<u64>(),
        payload in prop::option::of(arb_payload()),
    ) {
        let env = ControlEnvelope { id, payload };
        let mut buf = Vec::new();
        encode_frame(&env, &mut buf).expect("encode ControlEnvelope");
        let decoded: ControlEnvelope = decode_frame(&buf).expect("decode ControlEnvelope");
        prop_assert_eq!(decoded, env);
    }

    #[test]
    fn prop_truncated_frame_never_panics(
        id in any::<u64>(),
        seq in any::<u64>(),
        cut in 0usize..32,
    ) {
        let env = ControlEnvelope {
            id,
            payload: Some(control_envelope::Payload::Ping(PingReq { seq, client_time_ms: 42 })),
        };
        let mut buf = Vec::new();
        encode_frame(&env, &mut buf).expect("encode");
        if cut < buf.len() {
            let truncated = &buf[..cut];
            prop_assert!(decode_frame::<ControlEnvelope>(truncated).is_err());
        }
    }
}

#[test]
fn version_negotiation_picks_highest_overlap() {
    assert_eq!(negotiate_version(1, 3, 2, 4), Some(3));
    assert_eq!(negotiate_version(1, 1, 1, 1), Some(1));
    assert_eq!(negotiate_version(1, 2, 3, 4), None);
    assert_eq!(negotiate_version(3, 1, 1, 4), None);
}

#[test]
fn constant_time_eq_checks_full_content_and_length() {
    assert!(constant_time_eq(b"secret-token", b"secret-token"));
    assert!(!constant_time_eq(b"secret-token", b"secret-tokem"));
    assert!(!constant_time_eq(b"secret", b"secret-token"));
    assert!(!constant_time_eq(b"", b"a"));
}

#[test]
fn frame_rejects_oversized_header() {
    let too_big = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();
    let err = decode_frame::<HelloResp>(&too_big).expect_err("should reject oversized header");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn unknown_protobuf_tag_is_ignored_without_error() {
    #[derive(Clone, PartialEq, Message)]
    struct FuturePing {
        #[prost(uint64, tag = "1")]
        seq: u64,
        #[prost(uint64, tag = "2")]
        client_time_ms: u64,
        #[prost(string, tag = "99")]
        future_field: String,
    }

    let msg = FuturePing {
        seq: 7,
        client_time_ms: 1234,
        future_field: "forward-compat".to_string(),
    };
    let mut buf = Vec::new();
    encode_frame(&msg, &mut buf).expect("encode future ping");
    let decoded: PingReq = decode_frame(&buf).expect("decode into current PingReq");
    assert_eq!(
        decoded,
        PingReq {
            seq: 7,
            client_time_ms: 1234,
        }
    );
}

#[test]
fn runtime_info_round_trips_atomically() {
    let dir = std::env::temp_dir().join(format!("harnix-proto-test-{}", std::process::id()));
    let info_path = dir.join("harnix.json");
    let info = RuntimeInfo {
        version: "0.1.0".to_string(),
        protocol_version: 1,
        pid: 4242,
        endpoint: "/tmp/harnixd.sock".to_string(),
        endpoint_kind: EndpointKind::UnixSocket,
        token_file: "/tmp/harnix.token".to_string(),
        started_at_ms: 999,
    };
    write_runtime_info_atomic(&info_path, &info).expect("write runtime info");
    let loaded = read_runtime_info(&info_path).expect("read runtime info");
    assert_eq!(loaded, info);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mux_duplex_hello_and_ping_round_trip() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);

    let server_task = tokio::spawn(async move {
        serve_connection(server_io, |mut stream| async move {
            let mut rbuf = Vec::new();
            let mut wbuf = Vec::new();
            let header: StreamHeader = read_frame(&mut stream, &mut rbuf)
                .await
                .expect("read header")
                .expect("header present");
            assert_eq!(header.kind, StreamKind::Control.as_u32());

            let hello: HelloReq = read_frame(&mut stream, &mut rbuf)
                .await
                .expect("read hello")
                .expect("hello present");
            assert_eq!(hello.token, "tok-123");

            write_frame(
                &mut stream,
                &HelloResp {
                    accepted: true,
                    chosen_version: 2,
                    server_version: "0.1.0-test".to_string(),
                    server_pid: 100,
                    error_message: String::new(),
                    features: Vec::new(),
                },
                &mut wbuf,
            )
            .await
            .expect("write hello resp");

            if let Some(env) = read_frame::<_, ControlEnvelope>(&mut stream, &mut rbuf)
                .await
                .expect("read envelope")
                && let Some(control_envelope::Payload::Ping(ping)) = env.payload
            {
                write_frame(
                    &mut stream,
                    &ControlEnvelope {
                        id: env.id,
                        payload: Some(control_envelope::Payload::Pong(PongResp {
                            seq: ping.seq,
                            server_time_ms: 555,
                        })),
                    },
                    &mut wbuf,
                )
                .await
                .expect("write pong");
            }
        })
        .await
    });

    let client = MuxClient::connect(client_io);
    let (mut ctrl, hello_resp) = client
        .open_control_and_hello("test-client", "0.1.0", "tok-123")
        .await
        .expect("handshake succeeds");
    assert_eq!(hello_resp.server_version, "0.1.0-test");

    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_frame(
        &mut ctrl,
        &ControlEnvelope {
            id: 1,
            payload: Some(control_envelope::Payload::Ping(PingReq {
                seq: 9,
                client_time_ms: 100,
            })),
        },
        &mut wbuf,
    )
    .await
    .expect("send ping");

    let pong: ControlEnvelope = read_frame(&mut ctrl, &mut rbuf)
        .await
        .expect("read pong")
        .expect("pong present");
    assert_eq!(
        pong,
        ControlEnvelope {
            id: 1,
            payload: Some(control_envelope::Payload::Pong(PongResp {
                seq: 9,
                server_time_ms: 555,
            })),
        }
    );

    drop(ctrl);
    drop(client);
    server_task
        .await
        .expect("join server")
        .expect("server clean");
}

#[test]
fn m2_protocol_messages_round_trip() {
    let envelopes = vec![
        ControlEnvelope {
            id: 100,
            payload: Some(control_envelope::Payload::SearchReq(SearchReq {
                workspace_root: "/ws".into(),
                query: "fn main".into(),
                regex: false,
                case_sensitive: true,
                respect_gitignore: true,
                file_glob: "*.rs".into(),
                max_results: 200,
            })),
        },
        ControlEnvelope {
            id: 101,
            payload: Some(control_envelope::Payload::GitDiffReq(GitDiffReq {
                workspace_root: "/ws".into(),
                path: "src/lib.rs".into(),
                staged: false,
            })),
        },
        ControlEnvelope {
            id: 102,
            payload: Some(control_envelope::Payload::LspQueryReq(LspQueryReq {
                workspace_root: "/ws".into(),
                language: "rust".into(),
                kind: "definition".into(),
                file_path: "src/main.rs".into(),
                line: 10,
                col_utf16: 4,
                query: String::new(),
            })),
        },
        ControlEnvelope {
            id: 103,
            payload: Some(control_envelope::Payload::ConfigInspectReq(
                ConfigInspectReq {
                    workspace_root: "/ws".into(),
                    set_trust: true,
                    trusted: true,
                    allow_build_scripts: false,
                    allow_proc_macros: false,
                },
            )),
        },
    ];
    for env in envelopes {
        let mut buf = Vec::new();
        encode_frame(&env, &mut buf).expect("encode envelope");
        let decoded: ControlEnvelope = decode_frame(&buf).expect("decode envelope");
        assert_eq!(decoded, env);
    }

    let open = PtyOpenReq {
        session_id: 0,
        workspace_root: "/ws".into(),
        cols: 120,
        rows: 36,
        shell: String::new(),
    };
    let mut buf = Vec::new();
    encode_frame(&open, &mut buf).expect("encode PtyOpenReq");
    assert_eq!(decode_frame::<PtyOpenReq>(&buf).expect("decode"), open);

    let frame = PtyFrame {
        payload: Some(pty_frame::Payload::Resize(PtyResize {
            cols: 100,
            rows: 30,
        })),
    };
    buf.clear();
    encode_frame(&frame, &mut buf).expect("encode PtyFrame");
    assert_eq!(decode_frame::<PtyFrame>(&buf).expect("decode"), frame);
}

#[test]
fn m3_protocol_messages_round_trip_and_priority_defaults() {
    let m3_envs = vec![
        ControlEnvelope {
            id: 200,
            payload: Some(control_envelope::Payload::FsListReq(FsListReq {
                workspace_root: "/remote/ws".into(),
                rel_path: "crates".into(),
                show_hidden: false,
            })),
        },
        ControlEnvelope {
            id: 201,
            payload: Some(control_envelope::Payload::FsReadReq(FsReadReq {
                workspace_root: "/remote/ws".into(),
                rel_path: "README.md".into(),
                max_bytes: 1024 * 1024,
            })),
        },
        ControlEnvelope {
            id: 202,
            payload: Some(control_envelope::Payload::FsWriteReq(FsWriteReq {
                workspace_root: "/remote/ws".into(),
                rel_path: "README.md".into(),
                content: b"hello m3".to_vec(),
                expected_modified_ms: 12345,
                force: false,
            })),
        },
        ControlEnvelope {
            id: 203,
            payload: Some(control_envelope::Payload::EventPollReq(EventPollReq {
                since_seq: 42,
                limit: 100,
            })),
        },
        ControlEnvelope {
            id: 204,
            payload: Some(control_envelope::Payload::PortForwardReq(PortForwardReq {
                action: "add".into(),
                direction: "local".into(),
                bind_host: "127.0.0.1".into(),
                bind_port: 18080,
                target_host: "127.0.0.1".into(),
                target_port: 8080,
                id: String::new(),
            })),
        },
    ];
    for env in m3_envs {
        let mut buf = Vec::new();
        encode_frame(&env, &mut buf).expect("encode m3 envelope");
        let decoded: ControlEnvelope = decode_frame(&buf).expect("decode m3 envelope");
        assert_eq!(decoded, env);
    }

    let init = FileTransferInitReq {
        direction: "upload".into(),
        workspace_root: "/remote/ws".into(),
        rel_path: "bin.dat".into(),
        total_bytes: 128 * 1024,
        resume_offset: 65536,
        expected_sha256: "abc".into(),
        chunk_size: 65536,
        transfer_id: "tx-1".into(),
    };
    let mut buf = Vec::new();
    encode_frame(&init, &mut buf).expect("encode init");
    assert_eq!(
        decode_frame::<FileTransferInitReq>(&buf).expect("decode init"),
        init
    );

    let chunk = FileTransferChunk {
        offset: 65536,
        data: vec![7u8; 64],
        eof: true,
        cancel: false,
    };
    buf.clear();
    encode_frame(&chunk, &mut buf).expect("encode chunk");
    assert_eq!(
        decode_frame::<FileTransferChunk>(&buf).expect("decode chunk"),
        chunk
    );

    let hdr = StreamHeader {
        kind: StreamKind::PortForward.as_u32(),
        session_id: 9,
        priority: 0,
    };
    assert_eq!(hdr.resolved_priority(), StreamPriority::Medium);
}

#[tokio::test]
async fn mux_duplex_reverse_stream_round_trip() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (rev_tx, rev_rx) = tokio::sync::oneshot::channel::<String>();
    let rev_tx = std::sync::Arc::new(tokio::sync::Mutex::new(Some(rev_tx)));

    let client = MuxClient::connect_with_inbound(client_io, move |mut inbound| {
        let rev_tx = std::sync::Arc::clone(&rev_tx);
        async move {
            let mut rbuf = Vec::new();
            let hdr: StreamHeader = read_frame(&mut inbound, &mut rbuf)
                .await
                .expect("read rev header")
                .expect("hdr");
            assert_eq!(hdr.kind, StreamKind::PortForward.as_u32());
            let open: PortForwardOpenReq = read_frame(&mut inbound, &mut rbuf)
                .await
                .expect("read open")
                .expect("open");
            if let Some(tx) = rev_tx.lock().await.take() {
                let _ = tx.send(format!("{}:{}", open.target_host, open.target_port));
            }
        }
    });

    let server_task = tokio::spawn(async move {
        serve_connection_duplex(server_io, |mut stream, srv| async move {
            let mut rbuf = Vec::new();
            let mut wbuf = Vec::new();
            let _hdr: StreamHeader = read_frame(&mut stream, &mut rbuf)
                .await
                .expect("hdr")
                .expect("hdr");
            let mut rev = srv
                .open_stream(StreamKind::PortForward, 77)
                .await
                .expect("server reverse open");
            write_frame(
                &mut rev,
                &PortForwardOpenReq {
                    forward_id: "pf-1".into(),
                    target_host: "127.0.0.1".into(),
                    target_port: 9001,
                },
                &mut wbuf,
            )
            .await
            .expect("write reverse req");
        })
        .await
    });

    let _stream = client
        .open_stream(StreamKind::Control, 0)
        .await
        .expect("open ctrl");
    let target = rev_rx.await.expect("receive reverse target");
    assert_eq!(target, "127.0.0.1:9001");
    drop(_stream);
    drop(client);
    let _ = server_task.await;
}
