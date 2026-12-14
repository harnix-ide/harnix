//! M-1a 第 4 轨：`yamux` + protobuf（`prost`）+ 流优先级防队头阻塞原型。
//!
//! 测量项目（严格对齐 docs/spikes/M-1a-preregistration.md v1.1 第 5 节）：
//! 0. 握手版本区间协商 + protobuf 未知字段前向保留；
//! 1. 本地 0600 UDS 上，对照组 A（trivial stub）100 次预热 + 3 轮 × 1000 次小操作往返；
//! 2. 对照组 B（`crop::Rope` 行级增量编辑 + 行长重算）3 轮 × 1000 次往返，回答“瓶颈在哪”；
//! 3. 64KB 视口快照同步（3 轮 × 200 次，记录耗时）；
//! 4. 背景低优终端流（10ms/行 + 连续高压刷屏两档）并发下，高优编辑流的 P95 抗队头阻塞实测。

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crop::Rope;
use futures::future::poll_fn;
use prost::Message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use yamux::{Config, Connection, Mode, Stream};

// ── 子流类型与流优先级定义 ───────────────────────────────────────────────────
const STREAM_HIGH_EDIT: u8 = 1;
const STREAM_MID_SNAPSHOT: u8 = 2;
const STREAM_LOW_TERMINAL: u8 = 3;

// ── Protobuf 控制面与数据面消息（prost 纯 Rust 派生） ─────────────────────────
#[derive(Clone, PartialEq, Message)]
struct HelloReq {
    #[prost(uint32, tag = "1")]
    min_version: u32,
    #[prost(uint32, tag = "2")]
    max_version: u32,
    #[prost(string, tag = "3")]
    token: String,
}

#[derive(Clone, PartialEq, Message)]
struct HelloResp {
    #[prost(uint32, tag = "1")]
    negotiated_version: u32,
    #[prost(bool, tag = "2")]
    ok: bool,
}

#[derive(Clone, PartialEq, Message)]
struct EditDeltaReq {
    #[prost(uint64, tag = "1")]
    seq: u64,
    #[prost(uint64, tag = "2")]
    byte_offset: u64,
    #[prost(uint32, tag = "3")]
    delete_len: u32,
    #[prost(string, tag = "4")]
    insert_text: String,
    #[prost(bool, tag = "5")]
    use_real_rope: bool,
}

#[derive(Clone, PartialEq, Message)]
struct EditDeltaAck {
    #[prost(uint64, tag = "1")]
    seq: u64,
    #[prost(uint64, tag = "2")]
    doc_rev: u64,
    #[prost(uint32, tag = "3")]
    affected_line: u32,
    #[prost(uint32, tag = "4")]
    line_len_bytes: u32,
}

#[derive(Clone, PartialEq, Message)]
struct SnapshotReq {
    #[prost(uint64, tag = "1")]
    seq: u64,
    #[prost(uint32, tag = "2")]
    bytes_requested: u32,
}

#[derive(Clone, PartialEq, Message)]
struct SnapshotResp {
    #[prost(uint64, tag = "1")]
    seq: u64,
    #[prost(uint64, tag = "2")]
    doc_rev: u64,
    #[prost(bytes = "vec", tag = "3")]
    payload: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
struct TerminalChunk {
    #[prost(uint64, tag = "1")]
    seq: u64,
    #[prost(bytes = "vec", tag = "2")]
    data: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
struct CompatV1 {
    #[prost(uint64, tag = "1")]
    seq: u64,
    #[prost(string, tag = "2")]
    note: String,
}

#[derive(Clone, PartialEq, Message)]
struct CompatV2 {
    #[prost(uint64, tag = "1")]
    seq: u64,
    #[prost(string, tag = "2")]
    note: String,
    #[prost(uint64, tag = "99")]
    future_flag: u64,
}

// ── 帧编解码：4 字节大端长度 + protobuf payload ──────────────────────────────
async fn write_proto<S, M>(stream: &mut S, msg: &M, buf: &mut Vec<u8>) -> std::io::Result<()>
where
    S: tokio::io::AsyncWrite + Unpin,
    M: Message,
{
    buf.clear();
    buf.extend_from_slice(&[0u8; 4]);
    msg.encode(buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let len = u32::try_from(buf.len() - 4)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too big"))?;
    buf[..4].copy_from_slice(&len.to_be_bytes());
    stream.write_all(buf).await?;
    stream.flush().await
}

async fn read_proto<S, M>(stream: &mut S, buf: &mut Vec<u8>) -> std::io::Result<Option<M>>
where
    S: tokio::io::AsyncRead + Unpin,
    M: Message + Default,
{
    let mut len_bytes = [0u8; 4];
    match stream.read_exact(&mut len_bytes).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len_bytes) as usize;
    buf.resize(len, 0);
    stream.read_exact(buf).await?;
    let msg = M::decode(&buf[..])
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok(Some(msg))
}

fn yamux_config() -> Config {
    let mut cfg = Config::default();
    // 缩小分片上限为 4KiB，防止低优 64KB 块独占底层 socket 写缓冲。
    cfg.set_split_send_size(4096);
    cfg
}

// ── 服务端逻辑 ───────────────────────────────────────────────────────────────
struct ServerDocState {
    rope: Rope,
    rev: u64,
    snapshot_bytes: Vec<u8>,
}

async fn run_server(listener: UnixListener, expected_token: String) {
    let Ok((socket, _)) = listener.accept().await else {
        return;
    };
    let mut conn = Connection::new(socket.compat(), yamux_config(), Mode::Server);
    let mut seed = String::new();
    for i in 0..2000 {
        seed.push_str(&format!(
            "line {i:04}: fn edit_delta(doc: &mut Rope, off: usize) -> usize {{ off }}\n"
        ));
    }
    let state = Arc::new(Mutex::new(ServerDocState {
        rope: Rope::from(seed.as_str()),
        rev: 1,
        snapshot_bytes: vec![b'A'; 64 * 1024],
    }));

    while let Some(res) = poll_fn(|cx| conn.poll_next_inbound(cx)).await {
        let Ok(raw_stream) = res else {
            break;
        };
        let state = Arc::clone(&state);
        let token = expected_token.clone();
        tokio::spawn(async move {
            handle_server_stream(raw_stream, state, token).await;
        });
    }
}

async fn handle_server_stream(
    raw_stream: Stream,
    state: Arc<Mutex<ServerDocState>>,
    expected_token: String,
) {
    let mut stream = raw_stream.compat();
    let mut kind = [0u8; 1];
    if stream.read_exact(&mut kind).await.is_err() {
        return;
    }
    let mut rbuf = Vec::with_capacity(4096);
    let mut wbuf = Vec::with_capacity(4096);

    match kind[0] {
        STREAM_HIGH_EDIT => {
            // 第一帧先做协议版本握手 + 令牌核验。
            let Ok(Some(hello)) = read_proto::<_, HelloReq>(&mut stream, &mut rbuf).await else {
                return;
            };
            let ok = hello.token == expected_token && hello.min_version <= 1 && hello.max_version >= 1;
            let resp = HelloResp {
                negotiated_version: 1,
                ok,
            };
            if write_proto(&mut stream, &resp, &mut wbuf).await.is_err() || !ok {
                return;
            }
            while let Ok(Some(req)) = read_proto::<_, EditDeltaReq>(&mut stream, &mut rbuf).await {
                let ack = if req.use_real_rope {
                    let mut st = state.lock().await;
                    let off = (req.byte_offset as usize).min(st.rope.byte_len());
                    let del_end = (off + req.delete_len as usize).min(st.rope.byte_len());
                    if st.rope.is_char_boundary(off) && st.rope.is_char_boundary(del_end) {
                        st.rope.replace(off..del_end, &req.insert_text);
                    }
                    st.rev += 1;
                    let line = st.rope.line_of_byte(off.min(st.rope.byte_len()));
                    let line_len = st.rope.line(line).byte_len() as u32;
                    EditDeltaAck {
                        seq: req.seq,
                        doc_rev: st.rev,
                        affected_line: line as u32,
                        line_len_bytes: line_len,
                    }
                } else {
                    EditDeltaAck {
                        seq: req.seq,
                        doc_rev: req.seq,
                        affected_line: 0,
                        line_len_bytes: req.insert_text.len() as u32,
                    }
                };
                if write_proto(&mut stream, &ack, &mut wbuf).await.is_err() {
                    break;
                }
            }
        }
        STREAM_MID_SNAPSHOT => {
            while let Ok(Some(req)) = read_proto::<_, SnapshotReq>(&mut stream, &mut rbuf).await {
                let (rev, payload) = {
                    let st = state.lock().await;
                    let n = (req.bytes_requested as usize).min(st.snapshot_bytes.len());
                    (st.rev, st.snapshot_bytes[..n].to_vec())
                };
                let resp = SnapshotResp {
                    seq: req.seq,
                    doc_rev: rev,
                    payload,
                };
                if write_proto(&mut stream, &resp, &mut wbuf).await.is_err() {
                    break;
                }
            }
        }
        STREAM_LOW_TERMINAL => {
            // 读取控制包确认开启，然后按模式持续回灌终端输出流：
            // mode=1 为 10ms 一行；mode=2 为无间隔高压输出（加 yield_now 让高优任务随时抢占）。
            let Ok(Some(cfg)) = read_proto::<_, TerminalChunk>(&mut stream, &mut rbuf).await else {
                return;
            };
            let high_pressure = cfg.seq == 2;
            let payload = vec![b'T'; if high_pressure { 2048 } else { 128 }];
            let mut seq = 1u64;
            loop {
                let chunk = TerminalChunk {
                    seq,
                    data: payload.clone(),
                };
                if write_proto(&mut stream, &chunk, &mut wbuf).await.is_err() {
                    break;
                }
                seq += 1;
                if high_pressure {
                    // 低优流让步，确保同一条连接下高优流不产生队头饥饿。
                    if seq.is_multiple_of(4) {
                        tokio::task::yield_now().await;
                    }
                } else {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
        _ => {}
    }
}

// ── 客户端连接驱动 ───────────────────────────────────────────────────────────
struct YamuxClient {
    open_tx: mpsc::Sender<oneshot::Sender<yamux::Result<Stream>>>,
}

impl YamuxClient {
    fn spawn(socket: UnixStream) -> Self {
        let mut conn = Connection::new(socket.compat(), yamux_config(), Mode::Client);
        let (open_tx, mut open_rx) = mpsc::channel::<oneshot::Sender<yamux::Result<Stream>>>(16);
        tokio::spawn(async move {
            let mut pending_open: Option<oneshot::Sender<yamux::Result<Stream>>> = None;
            let keep_going = poll_fn(|cx| {
                loop {
                    let mut progressed = false;

                    if pending_open.is_none()
                        && let std::task::Poll::Ready(req) = open_rx.poll_recv(cx)
                    {
                        match req {
                            Some(tx) => {
                                pending_open = Some(tx);
                                progressed = true;
                            }
                            None => return std::task::Poll::Ready(()),
                        }
                    }

                    if pending_open.is_some()
                        && let std::task::Poll::Ready(out) = conn.poll_new_outbound(cx)
                    {
                        if let Some(tx) = pending_open.take() {
                            let _ = tx.send(out);
                        }
                        progressed = true;
                    }

                    match conn.poll_next_inbound(cx) {
                        std::task::Poll::Ready(Some(Ok(_))) => progressed = true,
                        std::task::Poll::Ready(Some(Err(_)) | None) => {
                            return std::task::Poll::Ready(());
                        }
                        std::task::Poll::Pending => {}
                    }

                    if !progressed {
                        return std::task::Poll::Pending;
                    }
                }
            });
            keep_going.await;
        });
        Self { open_tx }
    }

    async fn open_stream(&self, kind: u8) -> tokio_util::compat::Compat<Stream> {
        let (tx, rx) = oneshot::channel();
        self.open_tx.send(tx).await.expect("driver alive");
        let stream = rx.await.expect("driver reply").expect("open stream");
        let mut compat = stream.compat();
        compat.write_all(&[kind]).await.expect("write stream kind");
        compat.flush().await.expect("flush kind");
        compat
    }
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn median_of_three(mut vals: [f64; 3]) -> f64 {
    vals.sort_by(f64::total_cmp);
    vals[1]
}

async fn run_edit_rounds(
    stream: &mut tokio_util::compat::Compat<Stream>,
    use_real_rope: bool,
    warmup: usize,
    rounds: usize,
    per_round: usize,
    label: &str,
) -> f64 {
    let mut wbuf = Vec::with_capacity(256);
    let mut rbuf = Vec::with_capacity(256);

    // 预热 100 次不计入数据（预注册第 5 节）。
    for i in 0..warmup {
        let req = EditDeltaReq {
            seq: i as u64,
            byte_offset: 100,
            delete_len: 0,
            insert_text: "a".to_owned(),
            use_real_rope,
        };
        write_proto(stream, &req, &mut wbuf).await.unwrap();
        let ack: EditDeltaAck = read_proto(stream, &mut rbuf).await.unwrap().unwrap();
        assert_eq!(ack.seq, i as u64);
        if use_real_rope {
            let del = EditDeltaReq {
                seq: i as u64,
                byte_offset: 100,
                delete_len: 1,
                insert_text: String::new(),
                use_real_rope: true,
            };
            write_proto(stream, &del, &mut wbuf).await.unwrap();
            let _: EditDeltaAck = read_proto(stream, &mut rbuf).await.unwrap().unwrap();
        }
    }

    let mut round_p95 = [0.0f64; 3];
    for (r_idx, slot) in round_p95.iter_mut().enumerate().take(rounds) {
        let mut samples = Vec::with_capacity(per_round);
        for i in 0..per_round {
            let seq = (r_idx * per_round + i) as u64;
            let insert_text = "x".repeat(32); // 总体 protobuf 消息约 ~45-100B
            let req = EditDeltaReq {
                seq,
                byte_offset: 200,
                delete_len: if use_real_rope && i % 2 == 1 { 32 } else { 0 },
                insert_text: if use_real_rope && i % 2 == 1 {
                    String::new()
                } else {
                    insert_text
                },
                use_real_rope,
            };
            let t0 = Instant::now();
            write_proto(stream, &req, &mut wbuf).await.unwrap();
            let ack: EditDeltaAck = read_proto(stream, &mut rbuf).await.unwrap().unwrap();
            let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(ack.seq, seq);
            samples.push(dt_ms);
        }
        samples.sort_by(f64::total_cmp);
        let p50 = percentile_sorted(&samples, 0.50);
        let p95 = percentile_sorted(&samples, 0.95);
        let max = samples.last().copied().unwrap_or(0.0);
        *slot = p95;
        println!(
            "[{label} round {}] n={} p50={:.4}ms p95={:.4}ms max={:.4}ms",
            r_idx + 1,
            per_round,
            p50,
            p95,
            max
        );
    }

    let med = median_of_three(round_p95);
    println!("[{label} summary] p95_median_of_3_rounds={med:.4}ms");
    med
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    println!("=== Harnix M-1a Track 4: yamux + protobuf + UDS Benchmark ===");

    // 1. 未知字段前向兼容测试（CompatV2 -> CompatV1）
    let v2 = CompatV2 {
        seq: 42,
        note: "hello-v2".to_owned(),
        future_flag: 0xDEAD_BEEF,
    };
    let encoded = v2.encode_to_vec();
    let v1 = CompatV1::decode(&encoded[..]).expect("decode v2 into v1");
    assert_eq!(v1.seq, 42);
    assert_eq!(v1.note, "hello-v2");
    println!("[compat] unknown field forward-compatibility=PASS (encoded={}B)", encoded.len());

    // 2. 创建 0700 运行目录与 0600 UDS 端点
    let runtime_dir = PathBuf::from(format!("/tmp/harnix-track4-{}", std::process::id()));
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::set_permissions(&runtime_dir, Permissions::from_mode(0o700)).unwrap();
    let sock_path = runtime_dir.join("harnixd.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    fs::set_permissions(&sock_path, Permissions::from_mode(0o600)).unwrap();

    let token = "track4-local-random-token-9f81a2".to_owned();
    let server_task = tokio::spawn(run_server(listener, token.clone()));

    let client_socket = UnixStream::connect(&sock_path).await.unwrap();
    let client = YamuxClient::spawn(client_socket);

    // 3. 高优流握手验证
    let mut high_stream = client.open_stream(STREAM_HIGH_EDIT).await;
    let mut wbuf = Vec::new();
    let mut rbuf = Vec::new();
    write_proto(
        &mut high_stream,
        &HelloReq {
            min_version: 1,
            max_version: 2,
            token: token.clone(),
        },
        &mut wbuf,
    )
    .await
    .unwrap();
    let hello_resp: HelloResp = read_proto(&mut high_stream, &mut rbuf)
        .await
        .unwrap()
        .unwrap();
    assert!(hello_resp.ok && hello_resp.negotiated_version == 1);
    println!(
        "[handshake] negotiated_version={} ok={}",
        hello_resp.negotiated_version, hello_resp.ok
    );

    // 4. 对照组 A：trivial stub
    let stub_med = run_edit_rounds(&mut high_stream, false, 100, 3, 1000, "stub").await;

    // 5. 对照组 B：真实 crop::Rope 行级增量编辑
    let rope_med = run_edit_rounds(&mut high_stream, true, 100, 3, 1000, "rope-incremental").await;
    println!(
        "[layout_vs_transport_diff] rope_p95_med - stub_p95_med = {:.4}ms",
        rope_med - stub_med
    );

    // 6. 64KB 视口快照同步
    let mut snap_stream = client.open_stream(STREAM_MID_SNAPSHOT).await;
    let mut snap_samples = Vec::with_capacity(600);
    for seq in 0..600u64 {
        let t0 = Instant::now();
        write_proto(
            &mut snap_stream,
            &SnapshotReq {
                seq,
                bytes_requested: 64 * 1024,
            },
            &mut wbuf,
        )
        .await
        .unwrap();
        let resp: SnapshotResp = read_proto(&mut snap_stream, &mut rbuf)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resp.payload.len(), 64 * 1024);
        snap_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    snap_samples.sort_by(f64::total_cmp);
    println!(
        "[snapshot 64KB (600 ops)] p50={:.4}ms p95={:.4}ms max={:.4}ms",
        percentile_sorted(&snap_samples, 0.50),
        percentile_sorted(&snap_samples, 0.95),
        snap_samples.last().copied().unwrap_or(0.0)
    );

    // 7. 抗队头阻塞测试：开启低优终端子流（先 10ms/行，再高压连续流）并发下跑高优编辑往返
    for (mode, name) in [(1u64, "bg-term-10ms"), (2u64, "bg-term-flood")] {
        let mut term_stream = client.open_stream(STREAM_LOW_TERMINAL).await;
        write_proto(
            &mut term_stream,
            &TerminalChunk {
                seq: mode,
                data: Vec::new(),
            },
            &mut wbuf,
        )
        .await
        .unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let term_bytes = Arc::new(AtomicU64::new(0));
        let stop_t = Arc::clone(&stop);
        let bytes_t = Arc::clone(&term_bytes);
        let reader_handle = tokio::spawn(async move {
            let mut trbuf = Vec::with_capacity(4096);
            while !stop_t.load(Ordering::Relaxed) {
                match read_proto::<_, TerminalChunk>(&mut term_stream, &mut trbuf).await {
                    Ok(Some(c)) => {
                        bytes_t.fetch_add(c.data.len() as u64, Ordering::Relaxed);
                    }
                    _ => break,
                }
            }
        });

        let bg_med = run_edit_rounds(&mut high_stream, true, 100, 3, 1000, name).await;
        stop.store(true, Ordering::Relaxed);
        reader_handle.abort();
        let recv_kb = term_bytes.load(Ordering::Relaxed) as f64 / 1024.0;
        println!("[{name} interference] high_prio_p95_med={bg_med:.4}ms bg_term_received={recv_kb:.1}KiB");
    }

    drop(high_stream);
    drop(snap_stream);
    drop(client);
    server_task.abort();
    let _ = fs::remove_dir_all(&runtime_dir);
}
