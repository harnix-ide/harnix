use harnix_plugin::l3::{
    L3_PROTOCOL_VERSION, L3Cancel, L3Chunk, L3CodecError, L3HandshakeReq, L3HandshakeResp,
    L3Message, L3Protocol, L3Request, L3Response, MAX_L3_MESSAGE_BYTES, encode_frame,
    try_decode_frame,
};

#[test]
fn all_three_l3_protocols_roundtrip_all_message_kinds() {
    let messages = vec![
        L3Message::HandshakeReq(L3HandshakeReq {
            protocol_version: L3_PROTOCOL_VERSION,
            host_api_version: "1.0.0".into(),
            workspace_id: "/ws/demo".into(),
            plugin_id: "harnix.svn".into(),
            instance_id: "inst-1".into(),
            generation: 2,
            max_message_bytes: MAX_L3_MESSAGE_BYTES as u32,
        }),
        L3Message::HandshakeResp(L3HandshakeResp {
            accepted: true,
            protocol_version: L3_PROTOCOL_VERSION,
            api_version: "1.0.0".into(),
            interfaces: vec!["svn".into()],
            max_message_bytes: MAX_L3_MESSAGE_BYTES as u32,
            error: String::new(),
        }),
        L3Message::Request(L3Request {
            id: 42,
            method: "svn.status".into(),
            params_json: r#"{"path":"."}"#.into(),
            deadline_ms: 5000,
            side_effectful: false,
        }),
        L3Message::Response(L3Response {
            id: 42,
            ok: true,
            result_json: r#"{"entries":[]}"#.into(),
            error_code: String::new(),
            error_message: String::new(),
        }),
        L3Message::Response(L3Response {
            id: 43,
            ok: false,
            result_json: String::new(),
            error_code: "SVN_XML_PARSE".into(),
            error_message: "bad xml".into(),
        }),
        L3Message::Cancel(L3Cancel {
            target_id: 42,
            reason: "user".into(),
        }),
        L3Message::Chunk(L3Chunk {
            request_id: 42,
            seq: 0,
            is_last: true,
            payload: vec![0, 1, 2, 254, 255],
        }),
        L3Message::HealthPing(7),
        L3Message::HealthPong(7),
    ];

    for proto in [
        L3Protocol::ProtobufV1,
        L3Protocol::JsonRpc20ContentLength,
        L3Protocol::JsonRpc20Ndjson,
    ] {
        let mut buf = Vec::new();
        for msg in &messages {
            let encoded = encode_frame(proto, msg, MAX_L3_MESSAGE_BYTES).unwrap();
            buf.extend_from_slice(&encoded);
        }
        let mut decoded = Vec::new();
        while let Some(msg) = try_decode_frame(proto, &mut buf, MAX_L3_MESSAGE_BYTES).unwrap() {
            decoded.push(msg);
        }
        assert!(buf.is_empty(), "leftover bytes for {proto:?}");
        assert_eq!(decoded, messages, "mismatch for {proto:?}");
    }
}

#[test]
fn l3_protocol_rejects_mismatched_framing_and_oversized_messages() {
    assert!(L3Protocol::parse("guess-it").is_err());

    let msg = L3Message::HealthPing(1);
    let ndjson = encode_frame(L3Protocol::JsonRpc20Ndjson, &msg, 1024).unwrap();
    let mut as_cl = ndjson.clone();
    assert!(try_decode_frame(L3Protocol::JsonRpc20ContentLength, &mut as_cl, 1024).is_ok()); // incomplete header < 1024
    let mut padded = b"X-Wrong: 1\r\n\r\n{}".to_vec();
    assert!(matches!(
        try_decode_frame(L3Protocol::JsonRpc20ContentLength, &mut padded, 1024),
        Err(L3CodecError::Framing(_))
    ));

    let mut as_pb = ndjson;
    assert!(matches!(
        try_decode_frame(L3Protocol::ProtobufV1, &mut as_pb, 1024),
        Err(L3CodecError::MessageTooLarge { .. } | L3CodecError::Framing(_))
    ));

    let huge = L3Message::Request(L3Request {
        id: 1,
        method: "svn.diff".into(),
        params_json: "a".repeat(2048),
        deadline_ms: 1000,
        side_effectful: false,
    });
    assert!(matches!(
        encode_frame(L3Protocol::ProtobufV1, &huge, 128),
        Err(L3CodecError::MessageTooLarge { .. })
    ));
}

#[test]
fn reject_ambiguous_length_and_invalid_json_rpc_data() {
    let mut frame = encode_frame(
        L3Protocol::JsonRpc20ContentLength,
        &L3Message::HealthPing(1),
        1024,
    )
    .unwrap();
    frame.splice(..0, b"content-length: 1\r\n".iter().copied());
    assert!(try_decode_frame(L3Protocol::JsonRpc20ContentLength, &mut frame, 1024).is_err());
    for msg in [
        r#"{"jsonrpc":"2.0","method":"harnix/chunk","params":{"request_id":1,"seq":4294967296,"is_last":true,"payload_hex":"00"}}"#,
        r#"{"jsonrpc":"2.0","method":"harnix/chunk","params":{"request_id":1,"seq":0}}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"svn.update","params":{"params_json":null}}"#,
    ] {
        let mut buf = format!("{msg}\n").into_bytes();
        assert!(
            try_decode_frame(L3Protocol::JsonRpc20Ndjson, &mut buf, 1024).is_err(),
            "{msg}"
        );
    }
}
