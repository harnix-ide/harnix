//! 用本地模型依次检索、调用插件工具，核对下一轮请求是否带回结果。
use harnix_agent::runtime::{AgentRuntime, AgentRuntimeConfig, ExecutionMode, SessionTurnRequest};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};

#[path = "plugin_llm.rs"]
#[allow(dead_code)]
mod llm;

fn reply(id: &str, name: &str, args: Value) -> String {
    let event = json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[
        {"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}
    ]},"finish_reason":"tool_calls"}]});
    format!("data: {event}\n\ndata: [DONE]\n\n")
}

pub async fn exercise(
    rt: &Arc<AgentRuntime>,
    root: &Path,
    tool: &str,
    args: Value,
    expected: &str,
) {
    assert!(
        tool.len() <= 64
            && tool
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    );
    let (url, captured, _) = llm::spawn_local_mock_llm(vec![
        reply("search-1", "tool_search", json!({"select":[tool]})),
        reply("tool-1", tool, args),
        llm::sse_text_reply("执行完成"),
        llm::sse_text_reply("仅做规划"),
    ])
    .await;
    rt.update_config(AgentRuntimeConfig {
        provider_connections: vec![harnix_workspace::config::ProviderConnectionConfig {
            id: "ollama".into(),
            kind: "ollama".into(),
            display_name: "Mock".into(),
            base_url: Some(url),
            credential_base_url: None,
        }],
        ..Default::default()
    })
    .await;
    let mut turn = SessionTurnRequest {
        workspace_root: root.into(),
        session_id: None,
        prompt: "查询插件信息".into(),
        mode: ExecutionMode::Execute,
        role: "implementer".into(),
        active_file: None,
        provider_override: Some("ollama".into()),
        model_override: Some("mock-1".into()),
        base_url_override: None,
        api_key_override: None,
        egress_mode_override: None,
        extra_instruction_files: vec![],
        dirty_files: vec![],
        implementer_model: None,
        enable_package_proxy: false,
        proxy_offline_only: true,
        image_paths: vec![],
        inline_images: vec![],
        reasoning_effort_override: None,
        ide_context: None,
    };
    for mode in [ExecutionMode::Execute, ExecutionMode::Plan] {
        turn.mode = mode;
        let (session, _) = rt.start_session_turn(turn.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Ok(s) = rt.load_session(&session)
                    && s.status != "running"
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }
    let calls = captured.lock().await;
    assert_eq!(calls.len(), 4);
    let body = |i: usize| -> Value {
        serde_json::from_str(calls[i].split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    let has = |i: usize, name: &str| {
        body(i)["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == name)
    };
    assert!(has(0, "tool_search") && !has(0, tool));
    assert!(body(0)["messages"].to_string().contains(tool));
    assert!(has(1, tool));
    assert!(!has(3, tool) && !body(3)["messages"].to_string().contains(tool));
    assert!(
        body(2)["messages"].to_string().contains(expected),
        "工具结果 {:?}",
        body(2)["messages"].as_array().unwrap().last()
    );
}
