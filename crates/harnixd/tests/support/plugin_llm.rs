use std::sync::{Arc, atomic::Ordering};
pub async fn spawn_local_mock_llm(
    responses: Vec<String>,
) -> (
    String,
    Arc<tokio::sync::Mutex<Vec<String>>>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reqs_c = Arc::clone(&requests);
    let hits_c = Arc::clone(&hits);

    tokio::spawn(async move {
        let mut idx = 0usize;
        while idx < responses.len() {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut raw = Vec::with_capacity(65536);
            let mut chunk = [0u8; 8192];
            let mut target_len: Option<usize> = None;
            loop {
                if let Some(total) = target_len
                    && raw.len() >= total
                {
                    break;
                }
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                if target_len.is_none()
                    && let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
                    let content_len = hdr_str
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    target_len = Some(hdr_end + 4 + content_len);
                }
            }
            let req_text = String::from_utf8_lossy(&raw).into_owned();
            if req_text.starts_with("GET ") {
                let body = r#"{"data":[{"id":"mock-1"}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
                continue;
            }
            hits_c.fetch_add(1, Ordering::SeqCst);
            reqs_c.lock().await.push(req_text);
            let body = &responses[idx];
            idx += 1;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    (format!("http://{addr}/v1"), requests, hits)
}

pub fn sse_text_reply(text: &str) -> String {
    let escaped = serde_json::to_string(text).unwrap();
    format!(
        "data: {{\"id\":\"c1\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":{escaped}}},\"finish_reason\":null}}]}}\n\n\
             data: {{\"id\":\"c1\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}}}\n\n\
             data: [DONE]\n\n"
    )
}

pub fn sse_tool_call_skill_read(skill_name: &str) -> String {
    let args = serde_json::to_string(&serde_json::json!({ "name": skill_name })).unwrap();
    let args_json = serde_json::to_string(&args).unwrap();
    format!(
        "data: {{\"id\":\"c0\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"tool_calls\":[{{\"index\":0,\"id\":\"call_skill_1\",\"type\":\"function\",\"function\":{{\"name\":\"skill_read\",\"arguments\":{args_json}}}}}]}},\"finish_reason\":null}}]}}\n\n\
             data: {{\"id\":\"c0\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}}}\n\n\
             data: [DONE]\n\n"
    )
}
