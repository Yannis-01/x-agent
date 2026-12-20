//! Agent Runtime 的完整 HTTP → V2 Loop → 模型请求 → 真实工具 → SSE/历史的端到端测试。

#[path = "support/e2e.rs"]
mod e2e;

use e2e::{
    DEADLINE, FakeResponse, MODEL, PROVIDER, SERIAL, TestHost, is_auxiliary_request, message_parts,
    primary_requests, properties, request_count_with_tool,
};
use serde_json::json;
use std::time::Duration;
use tokio::time::timeout;

/// 模型根据请求里是否已有工具结果返回 Read 调用或最终文本；标题与建议请求返回普通文本。
fn runtime_model(input: &serde_json::Value) -> FakeResponse {
    if is_auxiliary_request(input) {
        return FakeResponse::Text("auxiliary".into());
    }
    let has_read_tool = input["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "Read"));
    let has_tool_result = input["messages"]
        .as_array()
        .is_some_and(|messages| messages.iter().any(|message| message["role"] == "tool"));
    if has_read_tool && !has_tool_result {
        FakeResponse::ToolCall {
            id: "call-read".into(),
            name: "Read".into(),
            arguments: json!({"file_path": "fixture.txt"}).to_string(),
        }
    } else {
        FakeResponse::Text("fixture read complete".into())
    }
}

/// 用户提示经完整宿主触发一次工具调用，真实 Read 工具读取工作区文件，结果回到模型，
/// 最终文本进入会话历史和 SSE；同时验证工作区事件流上的忙闲状态迁移。
#[tokio::test]
async fn runtime_v2_tool_loop_reaches_http_sse_and_session_history() {
    let _serial = SERIAL.lock().expect("serial test lock");
    let host = TestHost::start(runtime_model).await;
    std::fs::write(host.workspace.join("fixture.txt"), "fixture-read-value\n")
        .expect("write fixture file");

    const SESSION: &str = "00000000-0000-4000-8000-00000000e201";
    let created = host
        .create_session(SESSION, "bypassPermissions", Some((PROVIDER, MODEL)))
        .await;
    assert_eq!(created["id"], SESSION, "{created}");

    let mut events = host.open_events().await;
    let accepted = host
        .prompt_async(SESSION, "read the fixture file", Some((PROVIDER, MODEL)))
        .await;
    assert_eq!(accepted["status"], "started", "{accepted}");

    let mut saw_busy = false;
    let mut saw_idle = false;
    timeout(DEADLINE, async {
        while !(saw_busy && saw_idle) {
            let frame = events.next().await;
            if frame.event != "session.status" {
                continue;
            }
            let props = properties(&frame);
            if props["sessionID"] != SESSION {
                continue;
            }
            match props["status"]["type"].as_str() {
                Some("busy") => saw_busy = true,
                Some("idle") => saw_idle = true,
                _ => {}
            }
        }
    })
    .await
    .expect("the session must transition busy then idle on the event stream");
    assert!(saw_busy && saw_idle);

    let history = timeout(DEADLINE, async {
        loop {
            let history = host.messages(SESSION).await;
            let parts = message_parts(&history);
            let has_tool = parts.iter().any(|part| {
                part["type"] == "tool"
                    && part["tool"] == "Read"
                    && part["state"]["status"] == "completed"
                    && part["state"]["output"]
                        .to_string()
                        .contains("fixture-read-value")
            });
            let has_text = parts
                .iter()
                .any(|part| part["type"] == "text" && part["text"] == "fixture read complete");
            if has_tool && has_text {
                return history;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the tool result and final answer must appear in session history");

    let parts = message_parts(&history);
    assert!(
        parts.iter().any(|part| {
            part["type"] == "tool"
                && part["tool"] == "Read"
                && part["state"]["status"] == "completed"
                && part["state"]["output"]
                    .to_string()
                    .contains("fixture-read-value")
        }),
        "completed Read tool part missing: {history}"
    );
    assert!(
        parts
            .iter()
            .any(|part| part["type"] == "text" && part["text"] == "fixture read complete"),
        "final assistant text missing: {history}"
    );

    let requests = host.model.requests();
    let primary = primary_requests(&requests);
    assert_eq!(
        request_count_with_tool(&requests, "Read"),
        2,
        "two main requests should advertise the Read tool: {requests:?}"
    );
    assert_eq!(
        primary.len(),
        2,
        "unexpected primary model requests: {primary:?}"
    );
    let second = primary
        .iter()
        .find(|request| {
            request["messages"]
                .as_array()
                .is_some_and(|messages| messages.iter().any(|message| message["role"] == "tool"))
        })
        .expect("the second model request must carry the real tool result");
    assert!(
        second.to_string().contains("fixture-read-value"),
        "tool result should contain the file content: {second}"
    );

    // 暴露一个编译期检查，确保共享夹具中的 HTTP 请求入口仍可复用。

    drop(events);
    host.shutdown().await;
}
