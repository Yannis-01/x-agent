//! Agent Runtime 的完整 HTTP → V2 Loop → 模型请求 → 真实工具 → SSE/历史的端到端测试。

#[path = "support/e2e.rs"]
mod e2e;

use e2e::{
    DEADLINE, FakeResponse, MODEL, PROVIDER, SERIAL, TestHost, is_auxiliary_request, message_parts,
    primary_requests, properties, request_count_with_tool,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, watch};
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

/// A gate that lets the test block selected model requests until it releases them.
#[derive(Clone)]
struct Gate {
    /// Shared state protected by tokio's async mutex.
    state: Arc<Mutex<GateState>>,
    /// Broadcasts the open transition without losing wakeups.
    opened: watch::Receiver<bool>,
}

impl Gate {
    /// Create a gate with its own open broadcast channel.
    fn new() -> Self {
        let (sender, opened) = watch::channel(false);
        Self {
            state: Arc::new(Mutex::new(GateState {
                open: false,
                arrived: 0,
                sender,
            })),
            opened,
        }
    }

    /// Block until the gate is opened, then return the response.
    async fn wait(&self, response: FakeResponse) -> FakeResponse {
        let mut state = self.state.lock().await;
        state.arrived += 1;
        while !state.open {
            let mut opened = self.opened.clone();
            drop(state);
            let _ = opened.changed().await;
            state = self.state.lock().await;
        }
        response
    }

    /// Open the gate and wake every blocked model request.
    async fn open(&self) {
        let mut state = self.state.lock().await;
        state.open = true;
        state.sender.send(true).expect("gate receiver exists");
    }

    /// Wait until at least the requested number of requests has entered the gate.
    async fn wait_arrived(&self, count: usize) {
        timeout(DEADLINE, async {
            loop {
                if self.state.lock().await.arrived >= count {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the gated model request did not arrive");
    }
}

/// Mutable state protected by the gate's mutex.
struct GateState {
    /// Whether blocked requests may return.
    open: bool,
    /// Number of primary model requests that reached the gate.
    arrived: usize,
    /// Broadcasts the open transition.
    sender: watch::Sender<bool>,
}

/// Submit one prompt and return its HTTP receipt.
async fn submit(host: &TestHost, session: &str, text: &str) -> serde_json::Value {
    host.prompt_async(session, text, Some((PROVIDER, MODEL)))
        .await
}

/// Return whether the request's user messages contain the given prompt text.
fn has_user_text(request: &serde_json::Value, text: &str) -> bool {
    request["messages"].as_array().is_some_and(|messages| {
        messages.iter().any(|message| {
            message["role"] == "user"
                && message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains(text))
        })
    })
}

/// Return the latest user message text, which identifies the prompt of one Run.
fn latest_user_text(request: &serde_json::Value) -> String {
    request["messages"]
        .as_array()
        .and_then(|messages| {
            messages
                .iter()
                .rev()
                .find(|message| message["role"] == "user")
        })
        .and_then(|message| message["content"].as_str())
        .unwrap_or_default()
        .to_owned()
}

/// Abort an active Run over HTTP and assert that the server accepted it.
async fn abort_active(host: &TestHost, session: &str) {
    let aborted = timeout(DEADLINE, host.abort(session))
        .await
        .expect("abort request timeout");
    assert_eq!(
        aborted["aborted"],
        json!(true),
        "abort must be accepted: {aborted}"
    );
}

/// Runtime HTTP abort stops the active Run and the queued input becomes the next Run.
#[tokio::test]
async fn runtime_v2_abort_stops_active_run_and_continues_queued_input() {
    let _serial = SERIAL.lock().expect("serial test lock");
    let gate = Gate::new();
    let model_gate = gate.clone();
    let host = TestHost::start_async(move |request| {
        let model_gate = model_gate.clone();
        Box::pin(async move {
            if is_auxiliary_request(&request) {
                return FakeResponse::Text("auxiliary".into());
            }
            let first = model_gate.state.lock().await.arrived == 0;
            if first {
                model_gate
                    .wait(FakeResponse::Text("first aborted".into()))
                    .await
            } else {
                FakeResponse::Text("queued completed".into())
            }
        })
    })
    .await;

    const SESSION: &str = "00000000-0000-4000-8000-00000000e211";
    let created = host
        .create_session(SESSION, "bypassPermissions", Some((PROVIDER, MODEL)))
        .await;
    assert_eq!(created["id"], SESSION, "{created}");

    let first = submit(&host, SESSION, "first prompt").await;
    assert_eq!(first["status"], "started", "{first}");
    gate.wait_arrived(1).await;

    let second = submit(&host, SESSION, "queued prompt").await;
    assert_eq!(second["status"], "queued", "{second}");

    abort_active(&host, SESSION).await;
    gate.open().await;

    let history = timeout(DEADLINE, async {
        loop {
            let history = host.messages(SESSION).await;
            let parts = message_parts(&history);
            let has_queued = parts
                .iter()
                .any(|part| part["type"] == "text" && part["text"] == "queued prompt");
            let has_reply = parts
                .iter()
                .any(|part| part["type"] == "text" && part["text"] == "queued completed");
            if has_queued && has_reply {
                return history;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the queued prompt must run after aborting the active run");

    let parts = message_parts(&history);
    assert!(
        parts
            .iter()
            .any(|part| part["type"] == "text" && part["text"] == "queued prompt"),
        "queued prompt missing from session history: {history}"
    );
    assert!(
        parts
            .iter()
            .any(|part| part["type"] == "text" && part["text"] == "queued completed"),
        "queued run reply missing: {history}"
    );
    assert!(
        !parts
            .iter()
            .any(|part| part["type"] == "text" && part["text"] == "first aborted"),
        "aborted run output must not be committed: {history}"
    );

    let recorded = host.model.requests();
    let requests = primary_requests(&recorded);
    assert_eq!(
        requests.len(),
        2,
        "the aborted run and the queued run must each reach the model once: {requests:?}"
    );
    assert!(
        has_user_text(&requests[0], "first prompt"),
        "the first request must belong to the aborted run: {requests:?}"
    );
    assert!(
        has_user_text(&requests[1], "queued prompt"),
        "the second request must belong to the queued run: {requests:?}"
    );
    host.shutdown().await;
}

/// Runtime HTTP queue executes queued prompts once in receipt order without losing input.
#[tokio::test]
async fn runtime_v2_queued_prompts_execute_once_in_receipt_order() {
    let _serial = SERIAL.lock().expect("serial test lock");
    let gate = Gate::new();
    let model_gate = gate.clone();
    let host = TestHost::start_async(move |request| {
        let model_gate = model_gate.clone();
        Box::pin(async move {
            if is_auxiliary_request(&request) {
                return FakeResponse::Text("auxiliary".into());
            }
            let prompt = latest_user_text(&request);
            if prompt.contains("queued-one") {
                return FakeResponse::Text("reply-one".into());
            }
            if prompt.contains("queued-two") {
                return FakeResponse::Text("reply-two".into());
            }
            model_gate
                .wait(FakeResponse::Text("reply-first".into()))
                .await
        })
    })
    .await;

    const SESSION: &str = "00000000-0000-4000-8000-00000000e212";
    host.create_session(SESSION, "bypassPermissions", Some((PROVIDER, MODEL)))
        .await;

    let first = submit(&host, SESSION, "first-batch").await;
    assert_eq!(first["status"], "started", "{first}");
    gate.wait_arrived(1).await;

    let second = host
        .prompt_async_with(
            SESSION,
            "queued-one",
            Some((PROVIDER, MODEL)),
            Some(true),
            Some("command"),
        )
        .await;
    let third = host
        .prompt_async_with(
            SESSION,
            "queued-two",
            Some((PROVIDER, MODEL)),
            Some(true),
            Some("command"),
        )
        .await;
    assert_eq!(second["status"], "queued", "{second}");
    assert_eq!(third["status"], "queued", "{third}");
    gate.open().await;

    let history = timeout(DEADLINE, async {
        loop {
            let history = host.messages(SESSION).await;
            let parts = message_parts(&history);
            let has_first = parts
                .iter()
                .any(|part| part["type"] == "text" && part["text"] == "reply-first");
            let has_one = parts
                .iter()
                .any(|part| part["type"] == "text" && part["text"] == "reply-one");
            let has_two = parts
                .iter()
                .any(|part| part["type"] == "text" && part["text"] == "reply-two");
            if has_first && has_one && has_two {
                return history;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let recorded = host.model.requests();
        let summary: Vec<String> = primary_requests(&recorded)
            .iter()
            .map(|request| latest_user_text(request))
            .collect();
        panic!("all queued prompts must complete in receipt order; latest_user_texts={summary:?}");
    });

    let parts = message_parts(&history);
    assert_eq!(
        parts
            .iter()
            .filter(|part| part["type"] == "text" && part["text"] == "reply-one")
            .count(),
        1,
        "queued-one must execute exactly once"
    );
    assert_eq!(
        parts
            .iter()
            .filter(|part| part["type"] == "text" && part["text"] == "reply-two")
            .count(),
        1,
        "queued-two must execute exactly once"
    );
    let recorded = host.model.requests();
    let requests = primary_requests(&recorded);
    assert_eq!(
        requests.len(),
        3,
        "three runs must reach the model exactly once: {requests:?}"
    );
    let order: Vec<String> = requests
        .iter()
        .map(|request| {
            let prompt = latest_user_text(request);
            if prompt.contains("queued-one") {
                "queued-one".into()
            } else if prompt.contains("queued-two") {
                "queued-two".into()
            } else {
                "first-batch".into()
            }
        })
        .collect();
    assert_eq!(order, ["first-batch", "queued-one", "queued-two"]);
    host.shutdown().await;
}
