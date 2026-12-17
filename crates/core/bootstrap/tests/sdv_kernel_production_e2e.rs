//! PR-B AgentKernel 真实生产装配端到端验收（sdv_）。
//!
//! 公开入口→真实插件组合：HTTP prompt → 真实 SessionControllerPlugin → kernel 背书
//! facade → Cordis waterfall → 真实 ModelPortAdapter(脚本绑定) → 真实工具运行时
//! → 原权限审批 → SSE/journal → 最终状态。复用 PR-6/PR-7 脚本模型夹具（真实四端口）。
//!
//! 装配复用生产路径 `LocalService::open_with_profile`＋`serve_with_model_catalog`，
//! 仅在 serving 前经 `mount_plugin` 预发布脚本化 ModelPort 服务槽（内核 mount 检测到
//! 已发布即不重复挂载目录提供方）。

#[path = "../../bootstrap-runtime/tests/unit/service/agent_kernel/support.rs"]
mod fixtures;

#[path = "support/kernel_context_edits.rs"]
mod kernel_context_edits;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use cordis_rs::Service as _;
use core_bootstrap::LocalService;
use core_contracts::{ModelRef, PluginId};
use fixtures::{ScriptedModelPortPlugin, text_round, tool_round};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tool_execution_contracts::{
    ToolCatalog as _, ToolDefinition, ToolRegistrationOptions, ToolRegistrationOwner, ToolSourceId,
};

const AUTH: &str = "pr-b-e2e-test";
const DEADLINE: Duration = Duration::from_secs(20);

fn script_model() -> ModelRef {
    fixtures::model_ref()
}

struct Server {
    address: SocketAddr,
    stop: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    sends: Arc<AtomicUsize>,
}

/// 打开生产装配；硬杀后实例锁释放有短暂延迟，按有界重试等待锁可用。
async fn open_with_retry(directory: &std::path::Path) -> LocalService {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match LocalService::open_with_profile(
            directory,
            "127.0.0.1:0".parse().expect("addr"),
            AUTH,
            &Profile::default(),
        )
        .await
        {
            Ok(service) => return service,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "open service failed: {error}"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// 启动真实生产装配和脚本模型，可在 serving 前注册工具。
async fn start(
    directory: &std::path::Path,
    rounds: Vec<Vec<model_access_contracts::inference::Chunk>>,
    tools: Vec<ToolDefinition>,
) -> Server {
    start_observed(directory, rounds, tools, None).await
}

async fn start_observed(
    directory: &std::path::Path,
    rounds: Vec<Vec<model_access_contracts::inference::Chunk>>,
    tools: Vec<ToolDefinition>,
    observer: Option<fixtures::ModelObserver>,
) -> Server {
    serve_observed(open_with_retry(directory).await, rounds, tools, observer).await
}

async fn serve_observed(
    mut service: LocalService,
    rounds: Vec<Vec<model_access_contracts::inference::Chunk>>,
    tools: Vec<ToolDefinition>,
    observer: Option<fixtures::ModelObserver>,
) -> Server {
    if !tools.is_empty() {
        let runtime = service.tool_runtime().expect("tool runtime mounted");
        let scope = runtime.authority.root_scope();
        for tool in tools {
            runtime
                .service
                .register(
                    &scope,
                    tool,
                    ToolRegistrationOptions::new(
                        ToolRegistrationOwner::new(),
                        ToolSourceId::new("test/pr-b-e2e").expect("source id"),
                    ),
                )
                .expect("register tool");
        }
    }
    let (model_port, sends) = fixtures::scripted_model_port_observed(rounds, observer);
    service
        .mount_plugin(
            PluginId::from(
                agent_runtime_contracts::agent_kernel::AgentKernelModelPortService::NAME,
            ),
            ScriptedModelPortPlugin,
            model_port,
        )
        .await
        .expect("mount scripted model port");
    let address = service.local_addr().expect("local addr");
    let gateway = service.artifact_gateway();
    let route = LoopbackModelProvider::new(
        "127.0.0.1:9".parse().expect("addr"),
        "model-a",
        Some("key-a"),
    )
    .expect("loopback provider")
    .with_dispatch_fingerprint(None);
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    };
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    Server {
        address,
        stop,
        server,
        sends,
    }
}

async fn http_raw(address: SocketAddr, request: String) -> Result<(u16, Vec<u8>), String> {
    timeout(Duration::from_secs(10), async {
        let mut socket = TcpStream::connect(address)
            .await
            .map_err(|e| format!("connect: {e}"))?;
        socket
            .write_all(request.as_bytes())
            .await
            .map_err(|e| format!("write: {e}"))?;
        let mut response = Vec::new();
        socket
            .read_to_end(&mut response)
            .await
            .map_err(|e| format!("read: {e}"))?;
        let split = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| "header terminator missing".to_owned())?;
        let headers = String::from_utf8_lossy(&response[..split]).into_owned();
        let status: u16 = headers
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| format!("status line missing: {headers:?}"))?;
        Ok((status, response[split + 4..].to_vec()))
    })
    .await
    .map_err(|_| "http timeout".to_owned())?
}

fn query_value(directory: &std::path::Path) -> String {
    directory
        .to_string_lossy()
        .replace('\\', "/")
        .replace(':', "%3A")
        .replace(' ', "%20")
}

fn get(address: SocketAddr, path: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    )
}

fn post(address: SocketAddr, path: &str, body: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

async fn create_session(
    address: SocketAddr,
    session: &str,
    directory: &std::path::Path,
    mode: &str,
) {
    let encoded = query_value(directory);
    let body = json!({ "sessionId": session, "permission_mode": mode }).to_string();
    let request = format!(
        "POST /api/v2/session?directory={encoded} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let (status, body) = http_raw(address, request).await.expect("create session");
    assert!(
        status == 200 || status == 201,
        "create session failed: {status} {}",
        String::from_utf8_lossy(&body)
    );
}

async fn prompt(address: SocketAddr, session: &str, text: &str) -> (u16, Value) {
    prompt_with_id(address, session, text, None).await
}

async fn prompt_with_id(
    address: SocketAddr,
    session: &str,
    text: &str,
    message_id: Option<&str>,
) -> (u16, Value) {
    let model = script_model();
    let mut body = json!({
        "parts": [{ "type": "text", "text": text }],
        "model": { "providerID": model.provider_id.unwrap_or_default(), "modelID": model.model_id },
    });
    if let Some(message_id) = message_id {
        body["messageID"] = json!(message_id);
    }
    let (status, body) = http_raw(
        address,
        post(
            address,
            &format!("/api/v2/session/{session}/prompt_async"),
            &body.to_string(),
        ),
    )
    .await
    .expect("prompt response");
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn session_status(address: SocketAddr, session: &str) -> String {
    let (status, body) = http_raw(address, get(address, "/api/v2/session/status"))
        .await
        .expect("status");
    assert_eq!(status, 200);
    let map: Value = serde_json::from_slice(&body).expect("status json");
    map[session]["type"].as_str().unwrap_or("absent").to_owned()
}

async fn wait_idle(address: SocketAddr, session: &str) {
    wait_status(address, session, "idle").await;
}

async fn wait_status(address: SocketAddr, session: &str, target: &str) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let state = session_status(address, session).await;
        if state == target {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session did not reach {target}: {state}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn open_stream(address: SocketAddr, directory: &std::path::Path) -> BufReader<TcpStream> {
    timeout(DEADLINE, async {
        loop {
            if let Ok(Ok(mut stream)) = timeout(Duration::from_millis(500), TcpStream::connect(address)).await {
                let _ = stream.set_nodelay(true);
                let request = format!(
                    "GET /api/v2/event?workspace={} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nAccept: text/event-stream\r\n\r\n",
                    query_value(directory)
                );
                if stream.write_all(request.as_bytes()).await.is_ok() {
                    let mut reader = BufReader::new(stream);
                    let mut first_line = String::new();
                    let mut ok = false;
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line).await { Ok(0) | Err(_) => break, Ok(_) => {} }
                        if first_line.is_empty() { first_line = line.clone(); ok = first_line.contains("200"); }
                        if line == "\r\n" { break; }
                    }
                    if ok { return reader; }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("event stream did not open")
}

/// 读取事件流直到静默窗口结束，收集全部 (event, data) 帧。
async fn collect_events(
    reader: &mut BufReader<TcpStream>,
    window: Duration,
) -> Vec<(String, Value)> {
    let mut events = Vec::new();
    let mut event = String::new();
    let mut data: Vec<String> = Vec::new();
    let result = timeout(window, async {
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
            let line = line.trim_end_matches(['\r', '\n']).to_owned();
            if let Some(name) = line.strip_prefix("event: ") {
                event = name.trim().to_owned();
            } else if let Some(value) = line.strip_prefix("data: ") {
                data.push(value.to_owned());
            }
            if line.is_empty() {
                if !data.is_empty() {
                    let body = data.join("\n");
                    let value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    events.push((event.clone(), value));
                }
                event.clear();
                data.clear();
            }
        }
    })
    .await;
    let _ = result;
    events
}

/// 读取事件流直到出现指定类型，返回其 data 载荷。
async fn next_event(reader: &mut BufReader<TcpStream>, expected: &str) -> Value {
    let found = timeout(DEADLINE, async {
        let mut event = String::new();
        let mut data: Vec<String> = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                return None;
            }
            let line = line.trim_end_matches(['\r', '\n']).to_owned();
            if let Some(name) = line.strip_prefix("event: ") {
                event = name.trim().to_owned();
            } else if let Some(value) = line.strip_prefix("data: ") {
                data.push(value.to_owned());
            }
            if line.is_empty() {
                let frame = (!data.is_empty()).then(|| (event.clone(), data.join("\n")));
                event.clear();
                data.clear();
                if let Some((name, body)) = frame
                    && name == expected
                {
                    return Some(body);
                }
            }
        }
    })
    .await;
    let body = found
        .unwrap_or_else(|_| panic!("timed out waiting for {expected}"))
        .unwrap_or_else(|| panic!("stream closed before {expected}"));
    serde_json::from_str(&body).expect("event json")
}

async fn reply_permission(
    address: SocketAddr,
    directory: &std::path::Path,
    id: &str,
    reply: &str,
) -> (u16, Value) {
    let body = json!({ "reply": reply, "message": "e2e" }).to_string();
    let request = format!(
        "POST /api/v2/permission/{id}/reply?workspace={} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        query_value(directory),
        body.len()
    );
    let (status, body) = http_raw(address, request).await.expect("reply");
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn mutating_probe(counter: Arc<AtomicUsize>) -> ToolDefinition {
    fixtures::counting_tool(
        "KernelProbe",
        counter,
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    )
    .with_effect(tool_execution_contracts::ToolEffect::Mutating)
}

async fn readiness(address: SocketAddr) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if matches!(
            http_raw(address, get(address, "/api/v2/session/status")).await,
            Ok((200, _))
        ) {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "server not ready");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn stop(server: Server) {
    let _ = server.stop.send(());
    timeout(Duration::from_secs(15), server.server)
        .await
        .expect("server timeout")
        .expect("join")
        .expect("serve");
}

/// 场景 1：纯文本。公开受理回执＋最终状态＋SSE 观察。
#[tokio::test]
async fn sdv_e2e_plain_text() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "aaaaaaaa-1111-2222-3333-444444444444";
    let server = start(dir.path(), vec![text_round("hello from kernel")], vec![]).await;
    let server_handle = server.server;
    let address = server.address;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if matches!(
            http_raw(address, get(address, "/api/v2/session/status")).await,
            Ok((200, _))
        ) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "server not ready");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, receipt) = prompt(address, session, "hi").await;
    assert_eq!(status, 202, "receipt: {receipt}");
    assert_eq!(receipt["status"], "started");
    assert_eq!(receipt["session_id"], session);
    assert_eq!(receipt["workspace_id"], "workspace-local");
    let prompt_id = receipt["prompt_id"].as_str().expect("prompt id");
    assert!(
        prompt_id.starts_with("run-"),
        "facade kernel run id: {prompt_id}"
    );
    let mut keys: Vec<&str> = receipt
        .as_object()
        .expect("object")
        .keys()
        .map(|k| k.as_str())
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "message_id",
            "prompt_id",
            "session_id",
            "status",
            "workspace_id"
        ]
    );
    wait_idle(address, session).await;
    let events = collect_events(&mut stream, Duration::from_millis(800)).await;
    eprintln!(
        "[plain_text] sends={} events={:?}",
        server.sends.load(Ordering::SeqCst),
        events
    );
    assert_eq!(
        server.sends.load(Ordering::SeqCst),
        1,
        "exactly one model send"
    );
    // TUI acknowledges the prompt before reconciling live events and history.
    let input_id = receipt["message_id"].as_str().expect("message id");
    assert!(!input_id.is_empty());
    for kind in ["message.created", "message.updated"] {
        let ids: Vec<_> = events
            .iter()
            .filter(|(name, event)| name == kind && event["properties"]["info"]["role"] == "user")
            .map(|(_, event)| event["properties"]["info"]["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [input_id],
            "{kind} must reconcile the acknowledged row"
        );
    }
    assert!(events.iter().any(|(name, event)| {
        name == "message.part.updated" && event["properties"]["part"]["messageID"] == input_id
    }));
    assert!(events.iter().any(|(name, event)| {
        name == "message.updated" && event["properties"]["info"]["parentID"] == input_id
    }));
    // 缺口①修复后：内核 session.completed 必须到达本会话工作区流（workspace 绑定），
    // 且 runID 与受理回执的内核 Run 一致（会话经 workspace 作用域归属）。
    let completed = events
        .iter()
        .find(|(name, _)| name == "session.completed")
        .expect("kernel session.completed must reach the workspace stream");
    assert_eq!(
        completed.1["properties"]["runID"], prompt_id,
        "session.completed binds the kernel run"
    );
    assert_eq!(completed.1["properties"]["reason"], "completed");
    // 停服务（复用 stop 需要 Server；这里手动收束）。
    let _ = server.stop.send(());
    timeout(Duration::from_secs(15), server_handle)
        .await
        .expect("timeout")
        .expect("join")
        .expect("serve");
}

#[tokio::test]
async fn sdv_e2e_truncated_tool_call_reports_error_without_execution() {
    use model_access_contracts::inference::{Chunk, StopReason};
    let dir = tempfile::tempdir().unwrap();
    let session = "aaaaaaaa-1111-2222-3333-444444444445";
    let counter = Arc::new(AtomicUsize::new(0));
    let tool = fixtures::counting_tool(
        "KernelProbe",
        counter.clone(),
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    );
    let mut round = tool_round("partial", &[("call-1", "KernelProbe", json!({}))]);
    let Some(Chunk::Finish(Ok(reply))) = round.last_mut() else {
        panic!("fixture")
    };
    reply.finish = StopReason::MaxTokens;
    let server = start(dir.path(), vec![round], vec![tool]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "bypassPermissions").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, _) = prompt(address, session, "start").await;
    assert_eq!(status, 202);
    wait_idle(address, session).await;
    let events = collect_events(&mut stream, Duration::from_millis(800)).await;
    let mut terminal = events
        .iter()
        .filter(|(name, _)| matches!(name.as_str(), "session.error" | "session.completed"));
    let (kind, event) = terminal.next().expect("visible failure");
    assert_eq!(kind, "session.error");
    assert_eq!(event["properties"]["sessionID"], session);
    assert_eq!(event["properties"]["final"], true);
    let (kind, event) = terminal.next().expect("terminal");
    assert_eq!(kind, "session.completed");
    assert_eq!(event["properties"]["reason"], "failed");
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert_eq!(server.sends.load(Ordering::SeqCst), 1);
    stop(server).await;
}

/// 场景 2：工具允许（bypassPermissions）。真实工具运行时执行计数工具，终态一致。
#[tokio::test]
async fn sdv_e2e_tool_allowed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "bbbbbbbb-1111-2222-3333-444444444444";
    let counter = Arc::new(AtomicUsize::new(0));
    let tool = fixtures::counting_tool(
        "KernelProbe",
        counter.clone(),
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    );
    let rounds = vec![
        tool_round("using tool", &[("call-1", "KernelProbe", json!({}))]),
        text_round("done"),
    ];
    let server = start(dir.path(), rounds, vec![tool]).await;
    let address = server.address;
    let server_handle = server.server;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if matches!(
            http_raw(address, get(address, "/api/v2/session/status")).await,
            Ok((200, _))
        ) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "server not ready");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    create_session(address, session, dir.path(), "bypassPermissions").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, receipt) = prompt(address, session, "use the tool").await;
    assert_eq!(status, 202, "receipt: {receipt}");
    assert!(
        receipt["prompt_id"]
            .as_str()
            .expect("id")
            .starts_with("run-")
    );
    wait_idle(address, session).await;
    let events = collect_events(&mut stream, Duration::from_millis(800)).await;
    eprintln!(
        "[tool_allowed] sends={} counter={} events={:?}",
        server.sends.load(Ordering::SeqCst),
        counter.load(Ordering::SeqCst),
        events
    );
    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "tool executed exactly once"
    );
    assert_eq!(server.sends.load(Ordering::SeqCst), 2, "two model rounds");
    let parts: Vec<_> = events
        .iter()
        .filter_map(|(_, event)| event.pointer("/properties/part"))
        .filter(|part| part["type"] == "tool" && part["callID"] == "call-1")
        .collect();
    assert_eq!(
        parts
            .iter()
            .map(|part| part["state"]["status"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["pending", "running", "completed"]
    );
    assert!(parts.iter().all(|part| part["tool"] == "KernelProbe"
        && part["sessionID"] == session
        && part["id"] == parts[0]["id"]
        && part["messageID"] == parts[0]["messageID"]));
    let (status, body) = http_raw(
        address,
        get(address, &format!("/api/v2/session/{session}/message")),
    )
    .await
    .unwrap();
    assert_eq!(status, 200);
    let history: Value = serde_json::from_slice(&body).unwrap();
    let cards: Vec<_> = history["data"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["parts"].as_array().unwrap())
        .filter(|part| part["type"] == "tool")
        .collect();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["id"], parts[0]["id"]);
    assert_eq!(cards[0]["state"]["status"], "completed");
    assert!(
        events.iter().any(|(name, _)| name == "session.completed"),
        "kernel session.completed must reach the workspace stream: {events:?}"
    );
    let _ = server.stop.send(());
    timeout(Duration::from_secs(15), server_handle)
        .await
        .expect("timeout")
        .expect("join")
        .expect("serve");
}

/// 场景 3：用户拒绝。default 模式触发原权限审批，permission.asked 带会话绑定，
/// 拒绝后工具零执行，permission.replied 与终态一致。
#[tokio::test]
async fn sdv_e2e_user_rejects() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "cccccccc-1111-2222-3333-444444444444";
    let counter = Arc::new(AtomicUsize::new(0));
    let rounds = vec![
        tool_round("will ask", &[("call-1", "KernelProbe", json!({"x": 1}))]),
        text_round("after reject"),
    ];
    let server = start(dir.path(), rounds, vec![mutating_probe(counter.clone())]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, receipt) = prompt(address, session, "do it").await;
    assert_eq!(status, 202, "receipt: {receipt}");
    let asked = next_event(&mut stream, "permission.asked").await;
    let props = &asked["properties"];
    assert_eq!(
        props["sessionID"], session,
        "asked must bind the session: {asked}"
    );
    assert_eq!(props["permission"], "KernelProbe");
    let id = props["id"].as_str().expect("ask id").to_owned();
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "tool must not run before reply"
    );
    let (status, _) = reply_permission(address, dir.path(), &id, "reject").await;
    assert_eq!(status, 200);
    let replied = next_event(&mut stream, "permission.replied").await;
    assert_eq!(replied["properties"]["requestID"], id);
    assert_eq!(replied["properties"]["reply"], "reject");
    wait_idle(address, session).await;
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "rejected tool never executes"
    );
    stop(server).await;
}

/// 场景 4：用户批准。once 批准后工具恰好执行一次，终态完成。
#[tokio::test]
async fn sdv_e2e_user_approves() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "dddddddd-1111-2222-3333-444444444444";
    let counter = Arc::new(AtomicUsize::new(0));
    let rounds = vec![
        tool_round("will ask", &[("call-1", "KernelProbe", json!({"x": 1}))]),
        text_round("after approve"),
    ];
    let server = start(dir.path(), rounds, vec![mutating_probe(counter.clone())]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, receipt) = prompt(address, session, "do it").await;
    assert_eq!(status, 202, "receipt: {receipt}");
    let asked = next_event(&mut stream, "permission.asked").await;
    assert_eq!(asked["properties"]["sessionID"], session);
    let id = asked["properties"]["id"]
        .as_str()
        .expect("ask id")
        .to_owned();
    let (status, _) = reply_permission(address, dir.path(), &id, "once").await;
    assert_eq!(status, 200);
    let replied = next_event(&mut stream, "permission.replied").await;
    assert_eq!(replied["properties"]["requestID"], id);
    assert_eq!(replied["properties"]["reply"], "once");
    wait_idle(address, session).await;
    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "approved tool executes exactly once"
    );
    stop(server).await;
}

/// 场景 5：参数变化重新拒绝。首次 once 批准只覆盖原参数；参数变化后的第二次调用
/// 重新询问（新审批 id），拒绝后仅首次执行生效。
#[tokio::test]
async fn sdv_e2e_param_change_reasks_and_rejects() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "eeeeeeee-1111-2222-3333-444444444444";
    let counter = Arc::new(AtomicUsize::new(0));
    let rounds = vec![
        tool_round("first", &[("call-1", "KernelProbe", json!({"x": 1}))]),
        tool_round("second", &[("call-2", "KernelProbe", json!({"x": 2}))]),
        text_round("done"),
    ];
    let server = start(dir.path(), rounds, vec![mutating_probe(counter.clone())]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, _) = prompt(address, session, "two calls").await;
    assert_eq!(status, 202);
    let asked1 = next_event(&mut stream, "permission.asked").await;
    assert_eq!(asked1["properties"]["sessionID"], session);
    let id1 = asked1["properties"]["id"].as_str().expect("id1").to_owned();
    let (status, _) = reply_permission(address, dir.path(), &id1, "always").await;
    assert_eq!(status, 400, "unsupported Always must not fall back to Once");
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "unsupported choice must not execute"
    );
    let (list_status, body) = http_raw(address, get(address, "/api/v2/permission"))
        .await
        .expect("pending after unsupported choice");
    assert_eq!(list_status, 200);
    let pending: Value = serde_json::from_slice(&body).expect("pending list");
    assert!(
        pending
            .as_array()
            .expect("pending array")
            .iter()
            .any(|entry| entry["id"] == id1),
        "unsupported choice must preserve Pending"
    );
    let (status, _) = reply_permission(address, dir.path(), &id1, "once").await;
    assert_eq!(status, 200);
    let effective = next_event(&mut stream, "permission.replied").await;
    assert_eq!(
        effective["properties"]["reply"], "once",
        "an explicit Once reply must report Once"
    );
    // 参数变化后的第二次调用必须重新询问，不复用首次批准。
    let asked2 = next_event(&mut stream, "permission.asked").await;
    let id2 = asked2["properties"]["id"].as_str().expect("id2").to_owned();
    assert_ne!(id1, id2, "parameter change must create a new approval");
    assert_eq!(asked2["properties"]["sessionID"], session);
    let (status, _) = reply_permission(address, dir.path(), &id2, "reject").await;
    assert_eq!(status, 200);
    let _ = next_event(&mut stream, "permission.replied").await;
    wait_idle(address, session).await;
    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "only the first (approved) call executes"
    );
    stop(server).await;
}

// ---- 门控脚本模型（活体取消观测）----

use codeagent_plugin_cac_llm::model_port::{AdapterOptions, ModelPortAdapter, ModelRuntimeBinder};
use model_access_contracts::inference::{
    AdapterCall, Chunk, ChunkStream, CodecHandle, CoreError, LlmRuntimeApi, ModelContextWindow,
    ModelInfo, ModelTargetOptions, PrepareCallOptions, PreparedCall, PreparedCallBackend,
    PreparedCompletion, ProtocolCodec, ProtocolProfile, RetryHint, RuntimeFuture,
};

struct GatedState {
    rounds: std::sync::Mutex<std::collections::VecDeque<Vec<Chunk>>>,
    sends: Arc<AtomicUsize>,
    gate: Arc<tokio::sync::Notify>,
}

struct GatedBinder(Arc<GatedState>);
impl ModelRuntimeBinder for GatedBinder {
    fn bind<'a>(
        &'a self,
        _c: core_contracts::CallContext,
        _t: ModelTargetOptions,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(GatedRuntime(self.0.clone())))
    }
}
struct GatedRuntime(Arc<GatedState>);
impl LlmRuntimeApi for GatedRuntime {
    fn prepare_call(
        &self,
        _o: Option<PrepareCallOptions>,
        _s: Option<core_contracts::CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        let state = self.0.clone();
        Box::pin(async move {
            Ok(PreparedCall::new(
                ModelInfo {
                    model: fixtures::model_ref(),
                    capabilities: Default::default(),
                },
                RetryHint {
                    max_attempts: std::num::NonZeroU32::MIN,
                },
                None,
                GatedBackend(state),
            ))
        })
    }
    fn model_context_window(
        &self,
        _t: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            Ok(ModelContextWindow {
                model: fixtures::model_ref(),
                context_window: 8192,
                max_input_tokens: Some(6000),
                max_output_tokens: Some(2048),
            })
        })
    }
    fn register_codec(
        &self,
        _p: ProtocolProfile,
        _c: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        Err(CoreError::Unavailable {
            code: "UNSUPPORTED",
        })
    }
}
struct GatedBackend(Arc<GatedState>);
impl PreparedCallBackend for GatedBackend {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        self.0.sends.fetch_add(1, Ordering::SeqCst);
        let round = self
            .0
            .rounds
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .unwrap_or_default();
        let gate = self.0.gate.clone();
        let signal = input.signal;
        Box::pin(async_stream::stream! {
            let mut finish = None;
            for chunk in round {
                if matches!(chunk, Chunk::Finish(_)) { finish = Some(chunk); } else { yield chunk; }
            }
            tokio::select! {
                _ = gate.notified() => { if let Some(c) = finish { yield c; } }
                _ = signal.cancelled() => {
                    yield Chunk::Finish(Err(model_access_contracts::inference::CallFailure::from(core_contracts::ErrorCategory::Cancelled)));
                }
            }
        })
    }
    fn complete(&self, input: AdapterCall) -> PreparedCompletion<'_> {
        Box::pin(async move {
            use futures_util::StreamExt;
            let mut stream = self.stream(input);
            while let Some(chunk) = stream.next().await {
                if let Chunk::Finish(result) = chunk {
                    return result;
                }
            }
            Err(model_access_contracts::inference::CallFailure::from(
                core_contracts::ErrorCategory::Validation,
            ))
        })
    }
}

fn gated_model_port(
    rounds: Vec<Vec<Chunk>>,
) -> (
    Arc<agent_runtime_contracts::agent_kernel::AgentKernelModelPortService>,
    Arc<AtomicUsize>,
    Arc<tokio::sync::Notify>,
) {
    let state = Arc::new(GatedState {
        rounds: std::sync::Mutex::new(rounds.into_iter().collect()),
        sends: Arc::new(AtomicUsize::new(0)),
        gate: Arc::new(tokio::sync::Notify::new()),
    });
    let sends = state.sends.clone();
    let gate = state.gate.clone();
    let adapter = ModelPortAdapter::new(Arc::new(GatedBinder(state)), AdapterOptions::default());
    let service = Arc::new(
        agent_runtime_contracts::agent_kernel::AgentKernelModelPortService {
            api: Box::new(adapter),
        },
    );
    (service, sends, gate)
}

/// 与 start 相同，但使用门控模型（驱动停留在模型流中供活体取消）。
async fn start_gated(
    directory: &std::path::Path,
    rounds: Vec<Vec<Chunk>>,
) -> (Server, Arc<tokio::sync::Notify>) {
    let mut service = LocalService::open_with_profile(
        directory,
        "127.0.0.1:0".parse().expect("addr"),
        AUTH,
        &Profile::default(),
    )
    .await
    .expect("open service");
    let (model_port, sends, gate) = gated_model_port(rounds);
    service
        .mount_plugin(
            PluginId::from(
                agent_runtime_contracts::agent_kernel::AgentKernelModelPortService::NAME,
            ),
            ScriptedModelPortPlugin,
            model_port,
        )
        .await
        .expect("mount gated model port");
    let address = service.local_addr().expect("local addr");
    let gateway = service.artifact_gateway();
    let route = LoopbackModelProvider::new(
        "127.0.0.1:9".parse().expect("addr"),
        "model-a",
        Some("key-a"),
    )
    .expect("loopback")
    .with_dispatch_fingerprint(None);
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    };
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    (
        Server {
            address,
            stop,
            server,
            sends,
        },
        gate,
    )
}

/// 场景 6：取消。门控模型使 Run 活体停留，abort 受理后经取消信号收束为终态。
#[tokio::test]
async fn sdv_e2e_cancel() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "ffffffff-1111-2222-3333-444444444444";
    let (server, _gate) = start_gated(dir.path(), vec![text_round("streaming")]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let (status, receipt) = prompt(address, session, "hold").await;
    assert_eq!(status, 202, "receipt: {receipt}");
    // 等待模型流实际开始（物理发送计数≥1），Run 停留在门控中等候放行或取消。
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        if server.sends.load(Ordering::SeqCst) >= 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model stream did not start"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(session_status(address, session).await, "busy");
    let (status, body) = http_raw(
        address,
        post(address, &format!("/api/v2/session/{session}/abort"), ""),
    )
    .await
    .expect("abort");
    assert_eq!(status, 200);
    assert_eq!(body, b"true", "abort must be accepted while run is active");
    wait_idle(address, session).await;
    assert_eq!(server.sends.load(Ordering::SeqCst), 1);
    // 门控从未放行：Run 只能经取消收束，不可能正常完成。
    stop(server).await;
}

/// 重开 RunStore 读取一个 Run 的快照与事实（重启恢复的耐久证据）。
/// turn_id 经耐久 run 记录定位（恢复扫描只列未终态 Run，终态 Run 用历史读取）。
async fn reopen_run(
    dir: &std::path::Path,
    run_id: &str,
) -> (
    agent_runtime_contracts::agent_kernel::RunSnapshot,
    Vec<core_contracts::agent_kernel::FactEnvelope>,
) {
    use agent_runtime_contracts::agent_kernel::{LoadRun, RunStore};
    let db = dir.join("db").join("agent-kernel.sqlite");
    let turn_id: String = {
        let conn = rusqlite::Connection::open(&db).expect("raw conn");
        conn.query_row(
            "SELECT turn_id FROM kernel_run_record WHERE run_id = ?1",
            rusqlite::params![run_id],
            |r| r.get(0),
        )
        .unwrap_or_else(|_| panic!("run record must survive restart: {run_id}"))
    };
    let store = codeagent_plugin_agent_kernel::SqliteRunStore::open(&db).expect("reopen run store");
    let turn = core_contracts::TurnId::new(turn_id);
    let run = core_contracts::agent_kernel::RunId::new(run_id.to_owned());
    let snapshot = store
        .load(LoadRun {
            turn_id: turn.clone(),
            run_id: run.clone(),
        })
        .await
        .expect("load run");
    let history = store
        .history(agent_runtime_contracts::agent_kernel::HistoryQuery {
            turn_id: turn,
            run_id: Some(run),
            after_commit_seq: None,
            limit: 1000,
        })
        .await
        .expect("history");
    (snapshot, history.facts)
}

fn transcript_file(directory: &std::path::Path, session: &str) -> std::path::PathBuf {
    std::fs::read_dir(directory.join(".cac").join("projects"))
        .expect("projects directory")
        .map(|entry| entry.unwrap().path().join(format!("{session}.v2.jsonl")))
        .find(|path| path.is_file())
        .expect("session transcript")
}

fn transcript_source(line: &str) -> Option<String> {
    let line: Value = serde_json::from_str(line).expect("a complete JSONL record");
    line.get("source_fact_id")
        .or_else(|| line.pointer("/message/metadata/source_fact_id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

async fn wait_for_transcript_source(path: &std::path::Path, fact_ids: &[String]) {
    timeout(DEADLINE, async {
        loop {
            let raw = std::fs::read_to_string(path).expect("transcript");
            let sources: Vec<_> = raw.lines().filter_map(transcript_source).collect();
            if sources == fact_ids {
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("one transcript record per source fact, in commit order");
}

#[tokio::test]
async fn sdv_kernel_cutover_restores_steer_attachment_once_without_running_it() {
    use agent_runtime_contracts::execution_and_scheduling::{
        AgentOptions, Prompt, RunAgentRequest,
    };
    use core_contracts::SessionId;
    use rusqlite::{Connection, params};

    let dir = tempfile::tempdir().unwrap();
    let session = "b11b34aa-a912-4102-baa4-dfe2373dd321";
    let marker = "steer-attachment-from-retired-runtime";
    let server = start(dir.path(), vec![text_round("session created")], Vec::new()).await;
    readiness(server.address).await;
    create_session(server.address, session, dir.path(), "default").await;
    assert_eq!(
        prompt(server.address, session, "original prompt").await.0,
        202
    );
    wait_idle(server.address, session).await;
    stop(server).await;

    let db_path = dir.path().join("execution-recovery.db");
    let workspace =
        core_runtime_services::event_scopes::normalize_workspace(&dir.path().to_string_lossy())
            .unwrap();
    let mut request = RunAgentRequest::new(
        SessionId::new(session),
        Prompt::text(marker),
        AgentOptions::new("agent".into(), "assistant"),
    );
    request.steer = Some(true);
    let payload = serde_json::to_vec(&request).unwrap();
    {
        let db = Connection::open(&db_path).unwrap();
        db.execute(
            "INSERT INTO inputs(session,submission,attempt,boot,phase,workspace,payload,delivered)
             VALUES(?,'legacy-steer',1,'retired-boot','consumed',?,?,1)",
            params![session, workspace, payload],
        )
        .unwrap();
    }

    let transcript = transcript_file(dir.path(), session);
    for restart in 0..2 {
        if restart == 1 {
            // Simulate a crash after the JSONL append and before the journal acknowledgement.
            let db = Connection::open(&db_path).unwrap();
            assert_eq!(
                db.execute(
                    "UPDATE inputs SET phase='needs_review',boot='retired-boot'
                     WHERE submission='legacy-steer' AND phase='finished'",
                    [],
                )
                .unwrap(),
                1
            );
        }
        let server = start(dir.path(), Vec::new(), Vec::new()).await;
        readiness(server.address).await;
        timeout(DEADLINE, async {
            loop {
                let restored = std::fs::read_to_string(&transcript).unwrap();
                let count = restored
                    .lines()
                    .filter(|line| line.contains(marker))
                    .count();
                assert!(count <= 1, "legacy attachment duplicated");
                if count == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("restore archived attachment");
        assert_eq!(server.sends.load(Ordering::SeqCst), 0);
        stop(server).await;
    }

    let db = Connection::open(&db_path).unwrap();
    let archived: (String, String, Vec<u8>) = db
        .query_row(
            "SELECT i.phase,h.original_phase,h.payload FROM inputs AS i
             JOIN legacy_recovery_archive AS h USING(session,submission,attempt)
             WHERE i.submission='legacy-steer'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(archived, ("finished".into(), "consumed".into(), payload));
}

/// 场景 7a：重启恢复——已完成 Run 的耐久事实跨硬杀存活（重开 RunStore 续读）。
#[tokio::test]
async fn sdv_e2e_restart_completed_facts_survive() {
    use agent_runtime_contracts::agent_kernel::RunState;
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "11111111-aaaa-bbbb-cccc-444444444444";
    let counter = Arc::new(AtomicUsize::new(0));
    let rounds = vec![
        tool_round("will ask", &[("call-1", "KernelProbe", json!({"x": 1}))]),
        text_round("done"),
    ];
    let server = start(dir.path(), rounds, vec![mutating_probe(counter.clone())]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    let message_id = "msg-restart-durable-input";
    let (status, receipt) = prompt_with_id(address, session, "do it", Some(message_id)).await;
    assert_eq!(status, 202, "receipt: {receipt}");
    assert_eq!(receipt["message_id"], message_id);
    let run_id = receipt["prompt_id"].as_str().expect("run id").to_owned();
    let asked = next_event(&mut stream, "permission.asked").await;
    let id = asked["properties"]["id"]
        .as_str()
        .expect("ask id")
        .to_owned();
    let (status, _) = reply_permission(address, dir.path(), &id, "once").await;
    assert_eq!(status, 200);
    wait_idle(address, session).await;
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    // Shut down all writers before the fixture edits either durable store.
    drop(stream);
    stop(server).await;
    let (snapshot, facts) = reopen_run(dir.path(), &run_id).await;
    assert!(
        matches!(snapshot.state, RunState::Terminated(_)),
        "completed run stays terminal: {:?}",
        snapshot.state
    );
    let kinds: Vec<_> = facts.iter().map(|f| f.fact.kind()).collect();
    assert!(matches!(
        &facts[0].fact,
        core_contracts::agent_kernel::DurableFact::RunAdmitted {
            confirmed_input: Some(input),
            ..
        } if input.conversation_id.as_str() == session && input.input_id.as_str() == message_id && input.revision.0 > 0
    ));
    assert!(
        kinds.contains(&core_contracts::agent_kernel::FactKind::ModelResponseCommitted),
        "reply fact survives: {kinds:?}"
    );
    assert!(
        kinds.contains(&core_contracts::agent_kernel::FactKind::ToolOutcomeCommitted),
        "tool outcome survives: {kinds:?}"
    );
    assert!(
        kinds.contains(&core_contracts::agent_kernel::FactKind::RunTerminal),
        "terminal survives: {kinds:?}"
    );
    eprintln!(
        "[restart_completed] state={:?} facts={:?}",
        snapshot.state, kinds
    );

    let projected: Vec<_> = facts
        .iter()
        .filter(|fact| {
            matches!(
                fact.fact.kind(),
                core_contracts::agent_kernel::FactKind::ModelResponseCommitted
                    | core_contracts::agent_kernel::FactKind::ToolOutcomeCommitted
            )
        })
        .map(|fact| fact.fact_id.as_str().to_owned())
        .collect();
    let transcript = transcript_file(dir.path(), session);
    wait_for_transcript_source(&transcript, &projected).await;

    // Model the two export failure windows. The last fact is still only in
    // RunStore. Earlier facts reached JSONL but lost the export checkpoint.
    let raw = std::fs::read_to_string(&transcript).unwrap();
    let last = projected.last().unwrap();
    let kept: Vec<_> = raw
        .lines()
        .filter(|line| transcript_source(line).as_ref() != Some(last))
        .collect();
    assert_eq!(kept.len() + 1, raw.lines().count());
    std::fs::write(&transcript, kept.join("\n") + "\n").unwrap();
    let db = rusqlite::Connection::open(dir.path().join("db/agent-kernel.sqlite")).unwrap();
    let turn = &facts[0].turn_id;
    assert_eq!(
        db.execute(
            "UPDATE kernel_transcript_export_checkpoint SET exported_through = 0 WHERE turn_id = ?1",
            [turn.as_str()],
        )
        .unwrap(),
        1,
    );
    drop(db);

    // Restart in a fresh process so the JSONL backend's shared in-memory
    // receipt table cannot conceal the simulated loss of the last append.
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    let child = child
        .args([
            "--exact",
            "sdv_e2e_transcript_export_recovery_worker",
            "--ignored",
        ])
        .env("AGENTCORE_TEST_EXPORT_RECOVERY_DIR", dir.path())
        .kill_on_drop(true)
        .output();
    let result = timeout(DEADLINE + Duration::from_secs(10), child)
        .await
        .expect("recovery subprocess timed out")
        .expect("start recovery subprocess");
    assert!(
        result.status.success(),
        "recovery failed: {} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr),
    );
    wait_for_transcript_source(&transcript, &projected).await;

    // 重开服务：同一数据目录可继续接纳新输入（耐久存储不阻断新 Run）。
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observer: fixtures::ModelObserver = {
        let observed = Arc::clone(&observed);
        Arc::new(move |call| {
            use model_access_contracts::inference::{ContentBlock, MessageContent};
            let text: Vec<String> = call
                .messages
                .iter()
                .flat_map(|message| match &message.content {
                    MessageContent::Text(text) => vec![text.clone()],
                    MessageContent::Blocks(blocks) => blocks
                        .iter()
                        .filter_map(|block| {
                            match block {
                                ContentBlock::Text { text, .. } => Some(text.clone()),
                                // Tool results are now native blocks; project their
                                // text so the "result appears once" assertion holds.
                                ContentBlock::ToolResult {
                                    content,
                                    tool_use_id,
                                    ..
                                } => content
                                    .as_ref()
                                    .and_then(|content| match content {
                                        MessageContent::Text(text) => Some(text.clone()),
                                        MessageContent::Blocks(blocks) => {
                                            blocks.iter().find_map(|block| {
                                                if let ContentBlock::Text { text, .. } = block {
                                                    Some(text.clone())
                                                } else {
                                                    None
                                                }
                                            })
                                        }
                                    })
                                    .map(|text| format!("call {tool_use_id}: {text}")),
                                _ => None,
                            }
                        })
                        .collect(),
                })
                .collect();
            observed.lock().unwrap().push(text);
        })
    };
    let server_b = start_observed(
        dir.path(),
        vec![
            tool_round(
                "will ask again",
                &[("call-2", "KernelProbe", json!({"x": 2}))],
            ),
            text_round("next run done"),
        ],
        vec![mutating_probe(counter.clone())],
        Some(observer),
    )
    .await;
    readiness(server_b.address).await;
    let store = codeagent_plugin_agent_kernel::SqliteRunStore::open(
        dir.path().join("db/agent-kernel.sqlite"),
    )
    .unwrap();
    assert_eq!(
        store.transcript_export_checkpoint(turn).unwrap(),
        facts.last().unwrap().commit_seq,
    );
    assert_eq!(server_b.sends.load(Ordering::SeqCst), 0);
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    let mut stream_b = open_stream(server_b.address, dir.path()).await;
    let (status, receipt_b) = prompt(server_b.address, session, "again").await;
    assert_eq!(status, 202, "reopen service accepts new input: {receipt_b}");
    assert_ne!(receipt_b["prompt_id"], run_id);
    let asked_b = next_event(&mut stream_b, "permission.asked").await;
    let approval_b = asked_b["properties"]["id"].as_str().expect("next ask id");

    let (status, replayed) =
        prompt_with_id(server_b.address, session, "do it", Some(message_id)).await;
    assert_eq!(status, 202, "same input replays after restart: {replayed}");
    assert_eq!(replayed["prompt_id"], run_id);

    let (status, conflict) =
        prompt_with_id(server_b.address, session, "changed", Some(message_id)).await;
    assert_eq!(
        status, 409,
        "same message ID with different body: {conflict}"
    );
    assert_eq!(server_b.sends.load(Ordering::SeqCst), 1);
    let (status, _) = reply_permission(server_b.address, dir.path(), approval_b, "once").await;
    assert_eq!(status, 200);
    wait_idle(server_b.address, session).await;
    assert_eq!(server_b.sends.load(Ordering::SeqCst), 2);
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    {
        let calls = observed.lock().unwrap();
        assert_eq!(calls.len(), 2);
        for call in &*calls {
            for text in ["do it", "done", "again"] {
                assert_eq!(call.iter().filter(|item| item.as_str() == text).count(), 1);
            }
            assert_eq!(
                call.iter()
                    .filter(|item| item.starts_with("call call-1:"))
                    .count(),
                1
            );
        }
        assert!(!calls[0].iter().any(|item| item.starts_with("call call-2:")));
        assert_eq!(
            calls[1]
                .iter()
                .filter(|item| item.starts_with("call call-2:"))
                .count(),
            1
        );
    }
    drop(stream_b);
    stop(server_b).await;
}

#[tokio::test]
#[ignore = "subprocess fixture for the transcript export recovery test"]
async fn sdv_e2e_transcript_export_recovery_worker() {
    let directory = std::path::PathBuf::from(
        std::env::var_os("AGENTCORE_TEST_EXPORT_RECOVERY_DIR").expect("data directory"),
    );
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let server = start(&directory, vec![], vec![mutating_probe(tool_calls.clone())]).await;
    readiness(server.address).await;
    let store = codeagent_plugin_agent_kernel::SqliteRunStore::open(
        directory.join("db/agent-kernel.sqlite"),
    )
    .unwrap();
    timeout(DEADLINE, async {
        while !store
            .pending_transcript_exports(None, 1)
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("export checkpoint catches up to committed facts");
    assert_eq!(server.sends.load(Ordering::SeqCst), 0);
    assert_eq!(tool_calls.load(Ordering::SeqCst), 0);
    stop(server).await;
}

/// A real child process is needed: aborting a server task runs Cordis retirement
/// and intentionally cancels active Runs, which does not model process death.
struct CrashWorker(std::process::Child);
impl Drop for CrashWorker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
#[ignore = "subprocess helper invoked by sdv_e2e_restart_pending_approval"]
async fn sdv_e2e_pending_crash_worker() {
    let directory = std::path::PathBuf::from(
        std::env::var_os("AGENTCORE_PENDING_CRASH_DIR").expect("worker directory"),
    );
    let marker = directory.join("tool-executed");
    let executor: tool_execution_contracts::ToolExecutor = Arc::new(move |_| {
        let marker = marker.clone();
        Box::pin(async move {
            std::fs::write(marker, b"executed").expect("side effect marker");
            Ok(tool_execution_contracts::ToolBodyOutput::Produced(
                tool_execution_contracts::ToolRawOutput::new(json!("ok")),
            ))
        })
    });
    let tool = ToolDefinition::new(
        fixtures::tool_name("KernelProbe"),
        "Arbitrary registered tool",
        json!({"type":"object"}),
        vec![],
        Some(Arc::new(|_| {
            Ok(tool_execution_contracts::ToolExecutionMode::Exclusive)
        })),
        executor,
        Arc::new(|_| Ok(tool_execution_contracts::ToolResult::text("ok"))),
    )
    .unwrap()
    .with_effect(tool_execution_contracts::ToolEffect::Mutating);
    let server = start(
        &directory,
        vec![
            tool_round("will ask", &[("call-1", "KernelProbe", json!({"x": 1}))]),
            text_round("done"),
        ],
        vec![tool],
    )
    .await;
    readiness(server.address).await;
    std::fs::write(directory.join("worker-address"), server.address.to_string())
        .expect("worker ready");
    std::future::pending::<()>().await;
    drop(server);
}

/// 场景 7b：重启恢复——等待人工审批时硬杀，核对审批记录是否持久、重启后能否续答。
///
/// 未答复的审批必须先持久化再停泊；重启后公开列表和答复仍使用原编号。
/// 丢失进程内准备凭据时维持回执对账规则，不盲目重新执行工具。
#[tokio::test]
async fn sdv_e2e_restart_pending_approval() {
    restart_pending_approval("once").await;
}

#[tokio::test]
async fn sdv_e2e_restart_pending_rejection() {
    restart_pending_approval("reject").await;
}

async fn restart_pending_approval(reply: &str) {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "22222222-aaaa-bbbb-cccc-444444444444";
    let counter = Arc::new(AtomicUsize::new(0));
    let log = std::fs::File::create(dir.path().join("crash-worker.log")).expect("child log");
    let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "sdv_e2e_pending_crash_worker",
            "--ignored",
            "--nocapture",
        ])
        .env("AGENTCORE_PENDING_CRASH_DIR", dir.path())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("spawn crash worker");
    let mut worker = CrashWorker(child);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    let address: SocketAddr = loop {
        if let Ok(address) = std::fs::read_to_string(dir.path().join("worker-address")) {
            if let Ok(address) = address.parse() {
                break address;
            }
        }
        assert!(
            worker.0.try_wait().unwrap().is_none(),
            "crash worker exited before readiness"
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "worker did not become ready"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, receipt) = prompt(address, session, "do it").await;
    assert_eq!(status, 202, "receipt: {receipt}");
    let run_id = receipt["prompt_id"].as_str().expect("run id").to_owned();
    let asked = next_event(&mut stream, "permission.asked").await;
    let approval_id = asked["properties"]["id"]
        .as_str()
        .expect("ask id")
        .to_owned();
    assert_eq!(counter.load(Ordering::SeqCst), 0);

    // 用户尚未答复：此刻 Run 必须停在等待审批，且不得已开门、不得已执行。
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "unanswered approval must not execute the tool"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (before_kill, facts_before) = reopen_run(dir.path(), &run_id).await;
    let kinds_before: Vec<_> = facts_before.iter().map(|f| f.fact.kind()).collect();
    use agent_runtime_contracts::agent_kernel::RunState;
    use core_contracts::agent_kernel::FactKind;
    assert!(
        kinds_before.contains(&FactKind::ApprovalPending)
            || kinds_before.contains(&FactKind::WaitingExternal),
        "unanswered approval must be parked on durable facts, got {kinds_before:?} ({:?})",
        before_kill.state
    );
    assert!(
        !kinds_before.contains(&FactKind::ExecutionPermitted),
        "the commit gate must not issue a permit before the approval is answered, got {kinds_before:?}"
    );
    assert!(
        !matches!(before_kill.state, RunState::Terminated(_)),
        "an unanswered approval must not reach a terminal state, got {:?}",
        before_kill.state
    );

    // Terminate the process without running retirement/cancellation callbacks.
    worker.0.kill().expect("kill worker");
    worker.0.wait().expect("join worker");
    drop(stream);
    assert!(
        !dir.path().join("tool-executed").exists(),
        "unanswered tool never entered in child process"
    );
    let (snapshot, facts) = reopen_run(dir.path(), &run_id).await;
    let kinds: Vec<_> = facts.iter().map(|f| f.fact.kind()).collect();
    eprintln!(
        "[restart_pending] state={:?} facts={:?}",
        snapshot.state, kinds
    );

    // 重开服务：等待审批的记录须跨硬杀存活。
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "no side effect across a hard kill"
    );

    // 重开服务，观察公开恢复：会话投影与审批续答能力。
    let server_b = start(
        dir.path(),
        vec![text_round("recovered")],
        vec![mutating_probe(counter.clone())],
    )
    .await;
    readiness(server_b.address).await;
    let (list_status, list_body) = http_raw(
        server_b.address,
        get(server_b.address, "/api/v2/permission"),
    )
    .await
    .expect("pending list");
    assert_eq!(list_status, 200);
    let pending: Value = serde_json::from_slice(&list_body).expect("pending json");
    let recovered = pending
        .as_array()
        .expect("pending array")
        .iter()
        .find(|item| item["id"] == approval_id)
        .expect("durable pending approval must remain visible");
    assert_eq!(recovered["sessionID"], session);
    assert_eq!(recovered["permission"], "KernelProbe");
    let state_after = session_status(server_b.address, session).await;
    let (reply_status, reply_body) =
        reply_permission(server_b.address, dir.path(), &approval_id, reply).await;
    assert_eq!(reply_status, 200, "durable approval reply: {reply_body}");
    assert_eq!(reply_body, json!(true));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let counter_after = counter.load(Ordering::SeqCst);
    eprintln!(
        "[restart_pending] reopen: status={state_after} reply={reply_status} {reply_body} counter_after={counter_after}"
    );
    assert_eq!(
        counter_after, 0,
        "a reply after restart must not execute a tool the user never approved before the crash"
    );
    let (_, after_reply) = reopen_run(dir.path(), &run_id).await;
    assert!(
        after_reply.iter().any(|fact| match &fact.fact {
            core_contracts::agent_kernel::DurableFact::ApprovalResolved {
                approval_id: id,
                resolution,
            } if id.as_str() == approval_id => match resolution {
                core_contracts::agent_kernel::ApprovalResolution::Approved(_) => reply == "once",
                core_contracts::agent_kernel::ApprovalResolution::Denied => reply == "reject",
                _ => false,
            },
            _ => false,
        }),
        "answer must be durable after restart"
    );
    if reply == "reject" {
        assert!(
            !after_reply
                .iter()
                .any(|fact| fact.fact.kind() == FactKind::ExecutionPermitted),
            "rejection never opens the gate"
        );
    }
    let (_, listed) = http_raw(
        server_b.address,
        get(server_b.address, "/api/v2/permission"),
    )
    .await
    .unwrap();
    assert!(
        !serde_json::from_slice::<Value>(&listed)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == approval_id)
    );
    let (reversed, _) = reply_permission(
        server_b.address,
        dir.path(),
        &approval_id,
        if reply == "once" { "reject" } else { "once" },
    )
    .await;
    assert_ne!(reversed, 200, "an approved answer cannot be reversed");
    stop(server_b).await;
}

// ---- 历史感知脚本模型（并发多会话隔离）----

/// 按每个 Run 自己的历史决定回复：无工具结果→按提示标记发起对应工具询问；
/// 已有工具结果→收尾文本。并发会话各自独立推进，不共享全局轮次。
struct HistoryAwareState {
    sends: Arc<AtomicUsize>,
    call_seq: Arc<AtomicUsize>,
}
struct HistoryAwareBinder(Arc<HistoryAwareState>);
impl ModelRuntimeBinder for HistoryAwareBinder {
    fn bind<'a>(
        &'a self,
        _c: core_contracts::CallContext,
        _t: ModelTargetOptions,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(HistoryAwareRuntime(self.0.clone())))
    }
}
struct HistoryAwareRuntime(Arc<HistoryAwareState>);
impl LlmRuntimeApi for HistoryAwareRuntime {
    fn prepare_call(
        &self,
        _o: Option<PrepareCallOptions>,
        _s: Option<core_contracts::CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        let state = self.0.clone();
        Box::pin(async move {
            Ok(PreparedCall::new(
                ModelInfo {
                    model: fixtures::model_ref(),
                    capabilities: Default::default(),
                },
                RetryHint {
                    max_attempts: std::num::NonZeroU32::MIN,
                },
                None,
                HistoryAwareBackend(state),
            ))
        })
    }
    fn model_context_window(
        &self,
        _t: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            Ok(ModelContextWindow {
                model: fixtures::model_ref(),
                context_window: 8192,
                max_input_tokens: Some(6000),
                max_output_tokens: Some(2048),
            })
        })
    }
    fn register_codec(
        &self,
        _p: ProtocolProfile,
        _c: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        Err(CoreError::Unavailable {
            code: "UNSUPPORTED",
        })
    }
}
struct HistoryAwareBackend(Arc<HistoryAwareState>);
impl PreparedCallBackend for HistoryAwareBackend {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        self.0.sends.fetch_add(1, Ordering::SeqCst);
        use model_access_contracts::inference::{ContentBlock, MessageContent};
        let mut has_tool_result = false;
        let mut full_text = String::new();
        for m in &input.messages {
            match &m.content {
                MessageContent::Text(t) => {
                    full_text.push_str(t);
                    full_text.push('\n');
                }
                MessageContent::Blocks(blocks) => {
                    for b in blocks {
                        has_tool_result |= matches!(b, ContentBlock::ToolResult { .. });
                        if let ContentBlock::Text { text, .. } = b {
                            full_text.push_str(text);
                            full_text.push('\n');
                        }
                    }
                }
            }
        }
        let round = if has_tool_result {
            text_round("done")
        } else {
            let tool = if full_text.contains("beta") {
                "ProbeBeta"
            } else {
                "ProbeAlpha"
            };
            let seq = self.0.call_seq.fetch_add(1, Ordering::SeqCst);
            tool_round("asking", &[(&format!("call-{seq}"), tool, json!({}))])
        };
        Box::pin(futures_util::stream::iter(round))
    }
    fn complete(&self, input: AdapterCall) -> PreparedCompletion<'_> {
        Box::pin(async move {
            use futures_util::StreamExt;
            let mut stream = self.stream(input);
            while let Some(chunk) = stream.next().await {
                if let Chunk::Finish(result) = chunk {
                    return result;
                }
            }
            Err(model_access_contracts::inference::CallFailure::from(
                core_contracts::ErrorCategory::Validation,
            ))
        })
    }
}

async fn start_history_aware(directory: &std::path::Path, tools: Vec<ToolDefinition>) -> Server {
    let mut service = LocalService::open_with_profile(
        directory,
        "127.0.0.1:0".parse().expect("addr"),
        AUTH,
        &Profile::default(),
    )
    .await
    .expect("open service");
    let runtime = service.tool_runtime().expect("tool runtime");
    let scope = runtime.authority.root_scope();
    for tool in tools {
        runtime
            .service
            .register(
                &scope,
                tool,
                ToolRegistrationOptions::new(
                    ToolRegistrationOwner::new(),
                    ToolSourceId::new("test/pr-b-conc").expect("source"),
                ),
            )
            .expect("register tool");
    }
    let state = Arc::new(HistoryAwareState {
        sends: Arc::new(AtomicUsize::new(0)),
        call_seq: Arc::new(AtomicUsize::new(0)),
    });
    let sends = state.sends.clone();
    let adapter = ModelPortAdapter::new(
        Arc::new(HistoryAwareBinder(state)),
        AdapterOptions::default(),
    );
    let model_port = Arc::new(
        agent_runtime_contracts::agent_kernel::AgentKernelModelPortService {
            api: Box::new(adapter),
        },
    );
    service
        .mount_plugin(
            PluginId::from(
                agent_runtime_contracts::agent_kernel::AgentKernelModelPortService::NAME,
            ),
            ScriptedModelPortPlugin,
            model_port,
        )
        .await
        .expect("mount history-aware model");
    let address = service.local_addr().expect("addr");
    let gateway = service.artifact_gateway();
    let route = LoopbackModelProvider::new(
        "127.0.0.1:9".parse().expect("addr"),
        "model-a",
        Some("key-a"),
    )
    .expect("loopback")
    .with_dispatch_fingerprint(None);
    let config = CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
            model_id: "model-a".into(),
        },
        providers: [ProviderRegistration {
            id: "first".into(),
            name: "first".into(),
            models: [("model-a".into(), route)].into(),
        }]
        .into(),
    };
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    Server {
        address,
        stop,
        server,
        sends,
    }
}

/// 场景 8（并发）：两个会话两个工作区并发触发审批，SSE 按 session/workspace 隔离不串扰。
#[tokio::test]
async fn sdv_e2e_concurrent_sessions_no_crosstalk() {
    let data = tempfile::tempdir().expect("tempdir");
    let dir_a = data.path().join("ws-alpha");
    let dir_b = data.path().join("ws-beta");
    std::fs::create_dir_all(&dir_a).expect("dir a");
    std::fs::create_dir_all(&dir_b).expect("dir b");
    let session_a = "33333333-aaaa-bbbb-cccc-444444444444";
    let session_b = "44444444-aaaa-bbbb-cccc-444444444444";
    let counter_a = Arc::new(AtomicUsize::new(0));
    let counter_b = Arc::new(AtomicUsize::new(0));
    let tool_a = fixtures::counting_tool(
        "ProbeAlpha",
        counter_a.clone(),
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    )
    .with_effect(tool_execution_contracts::ToolEffect::Mutating);
    let tool_b = fixtures::counting_tool(
        "ProbeBeta",
        counter_b.clone(),
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    )
    .with_effect(tool_execution_contracts::ToolEffect::Mutating);
    let server = start_history_aware(data.path(), vec![tool_a, tool_b]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session_a, &dir_a, "bypassPermissions").await;
    create_session(address, session_b, &dir_b, "bypassPermissions").await;
    let mut stream_a = open_stream(address, &dir_a).await;
    let mut stream_b = open_stream(address, &dir_b).await;
    // 并发受理两个会话的输入（bypass 模式工具直接执行，聚焦执行与事件隔离）。
    let (status_a, receipt_a) = prompt(address, session_a, "alpha task").await;
    let (status_b, receipt_b) = prompt(address, session_b, "beta task").await;
    assert_eq!(status_a, 202, "{receipt_a}");
    assert_eq!(status_b, 202, "{receipt_b}");
    assert_eq!(receipt_a["session_id"], session_a);
    assert_eq!(receipt_b["session_id"], session_b);
    assert_ne!(receipt_a["prompt_id"], receipt_b["prompt_id"]);
    wait_idle(address, session_a).await;
    wait_idle(address, session_b).await;
    assert_eq!(
        counter_a.load(Ordering::SeqCst),
        1,
        "session A tool ran once"
    );
    assert_eq!(
        counter_b.load(Ordering::SeqCst),
        1,
        "session B tool ran once"
    );
    // 各自工作区流里不出现对方会话的事件（短窗口收集核对）。
    let rest_a = collect_events(&mut stream_a, Duration::from_millis(400)).await;
    let rest_b = collect_events(&mut stream_b, Duration::from_millis(400)).await;
    for (_, ev) in &rest_a {
        if let Some(sid) = ev["properties"]["sessionID"].as_str() {
            assert_eq!(sid, session_a, "stream A leaked session B event: {ev}");
        }
    }
    for (_, ev) in &rest_b {
        if let Some(sid) = ev["properties"]["sessionID"].as_str() {
            assert_eq!(sid, session_b, "stream B leaked session A event: {ev}");
        }
    }
    stop(server).await;
}

/// 读取指定类型事件，返回 (journal 游标 id, data 载荷)。
async fn next_event_with_id(
    reader: &mut BufReader<TcpStream>,
    expected: &str,
) -> (Option<String>, Value) {
    let found = timeout(DEADLINE, async {
        let mut event = String::new();
        let mut data: Vec<String> = Vec::new();
        let mut id: Option<String> = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                return None;
            }
            let line = line.trim_end_matches(['\r', '\n']).to_owned();
            if let Some(name) = line.strip_prefix("event: ") {
                event = name.trim().to_owned();
            } else if let Some(value) = line.strip_prefix("data: ") {
                data.push(value.to_owned());
            } else if let Some(value) = line.strip_prefix("id: ") {
                id = Some(value.trim().to_owned());
            }
            if line.is_empty() {
                let frame =
                    (!data.is_empty()).then(|| (event.clone(), data.join("\n"), id.clone()));
                event.clear();
                data.clear();
                id = None;
                if let Some((name, body, cursor)) = frame
                    && name == expected
                {
                    return Some((cursor, body));
                }
            }
        }
    })
    .await;
    let (cursor, body) = found
        .unwrap_or_else(|_| panic!("timed out waiting for {expected}"))
        .unwrap_or_else(|| panic!("stream closed before {expected}"));
    (cursor, serde_json::from_str(&body).expect("event json"))
}

/// 场景 9：客户端公开响应与 SSE 顺序。HTTP 受理回执先于 SSE 业务事件；
/// permission.asked 的 journal 游标先于 permission.replied；终态与最后事件一致。
#[tokio::test]
async fn sdv_e2e_public_response_and_sse_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "55555555-aaaa-bbbb-cccc-444444444444";
    let counter = Arc::new(AtomicUsize::new(0));
    let rounds = vec![
        tool_round("will ask", &[("call-1", "KernelProbe", json!({"x": 1}))]),
        text_round("done"),
    ];
    let server = start(dir.path(), rounds, vec![mutating_probe(counter.clone())]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    // 先取连接帧作为基线（生产 SSE 关闭游标帧，顺序按到达次序核对）。
    let _ = next_event_with_id(&mut stream, "server.connected").await;
    // HTTP 受理回执（公开响应）必须先于任何 SSE 业务事件被客户端收到。
    let (status, receipt) = prompt(address, session, "order").await;
    assert_eq!(status, 202, "receipt: {receipt}");
    // 随后才收到 permission.asked（受理在前，询问在后）。
    let (_asked_cursor, asked) = next_event_with_id(&mut stream, "permission.asked").await;
    assert_eq!(asked["properties"]["sessionID"], session);
    let id = asked["properties"]["id"].as_str().expect("id").to_owned();
    let (status, _) = reply_permission(address, dir.path(), &id, "once").await;
    assert_eq!(status, 200);
    // permission.replied 在 asked 之后到达（同一请求 id）。
    let (_replied_cursor, replied) = next_event_with_id(&mut stream, "permission.replied").await;
    assert_eq!(replied["properties"]["requestID"], id);
    assert_eq!(replied["properties"]["reply"], "once");
    wait_idle(address, session).await;
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    // 终态 idle 与审批已 replied（工具执行）一致。
    assert_eq!(session_status(address, session).await, "idle");
    stop(server).await;
}

/// 场景 3（黄金字节）：facade opt-in 的公开响应与 v2 逐字节同构（复用 PR-7 黄金值）。
#[tokio::test]
async fn sdv_e2e_public_payload_golden_bytes() {
    use core_wire::ErrorResponse;
    use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "66666666-aaaa-bbbb-cccc-444444444444";
    let server = start(dir.path(), vec![text_round("ok")], vec![]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    // 错误载荷逐字节钉死（与 PR-7 黄金值同构）。
    let (status, body) = http_raw(
        address,
        post(
            address,
            &format!("/api/v2/session/{session}/prompt_async"),
            "{",
        ),
    )
    .await
    .expect("invalid json");
    assert_eq!(status, 400);
    let golden = ErrorResponse::new("validation", "invalid JSON request body", false);
    assert_eq!(body, serde_json::to_vec(&golden).expect("serialize"));
    let (status, body) = http_raw(
        address,
        post(
            address,
            &format!("/api/v2/session/{session}/prompt_async"),
            r#"{"parts":[]}"#,
        ),
    )
    .await
    .expect("empty parts");
    assert_eq!(status, 400);
    let golden = ErrorResponse::new("validation", "prompt parts must not be empty", false);
    assert_eq!(body, serde_json::to_vec(&golden).expect("serialize"));
    // 未鉴别（无 Bearer，合法 body）→ 401 黄金字节。
    let valid_body = r#"{"parts":[{"type":"text","text":"hi"}]}"#;
    let no_auth = format!(
        "POST /api/v2/session/{session}/prompt_async HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{valid_body}",
        valid_body.len()
    );
    let (status, body) = http_raw(address, no_auth).await.expect("unauthenticated");
    assert_eq!(status, 401);
    let golden =
        ErrorResponse::new("permission_denied", "Bearer token required", false).with_status(401u16);
    assert_eq!(body, serde_json::to_vec(&golden).expect("serialize"));
    // 受理回执：服务端原始字节必须与同一公开 DTO 的规范序列化逐字节一致。
    let model = script_model();
    let prompt_body = json!({
        "parts": [{ "type": "text", "text": "golden" }],
        "model": { "providerID": model.provider_id.unwrap_or_default(), "modelID": model.model_id },
    })
    .to_string();
    let (status, raw) = http_raw(
        address,
        post(
            address,
            &format!("/api/v2/session/{session}/prompt_async"),
            &prompt_body,
        ),
    )
    .await
    .expect("prompt");
    assert_eq!(status, 202);
    let receipt: Value = serde_json::from_slice(&raw).expect("receipt json");
    let reconstructed = AcceptedPromptResponse {
        session_id: receipt["session_id"].as_str().expect("session").to_owned(),
        prompt_id: receipt["prompt_id"].as_str().expect("prompt").to_owned(),
        message_id: receipt["message_id"].as_str().expect("message").to_owned(),
        status: AcceptedPromptResponseStatus::Started,
        workspace_id: receipt["workspace_id"]
            .as_str()
            .expect("workspace")
            .to_owned(),
        command_uuid: None,
    };
    let canonical = serde_json::to_vec(&reconstructed).expect("serialize");
    assert_eq!(
        raw, canonical,
        "facade receipt bytes must equal canonical DTO bytes"
    );
    wait_idle(address, session).await;
    stop(server).await;
}

/// 场景 8a：团队——经内核路径调用真实 TeamCreate 工具。当前钉住装配顺序缺口（见用例内注释）。
#[tokio::test]
async fn sdv_e2e_team_create() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "77777777-aaaa-bbbb-cccc-444444444444";
    let rounds = vec![
        tool_round(
            "create team",
            &[("call-1", "TeamCreate", json!({"name": "e2e-team"}))],
        ),
        text_round("team created"),
    ];
    let server = start(dir.path(), rounds, vec![]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "bypassPermissions").await;
    let (status, receipt) = prompt(address, session, "make a team").await;
    assert_eq!(status, 202, "receipt: {receipt}");
    let run_id = receipt["prompt_id"].as_str().expect("run id").to_owned();
    wait_idle(address, session).await;
    assert_eq!(server.sends.load(Ordering::SeqCst), 2, "two model rounds");
    // 缺口②修复后：协同工具在注册后经新代次重冻纳入内核固定 Run 目录，
    // prepare_and_gate 成功（不再「not member」拒绝），TeamCreate 真实建队成功。
    let (_snap, facts) = reopen_run(dir.path(), &run_id).await;
    assert!(
        facts
            .iter()
            .any(|f| f.fact.kind() == core_contracts::agent_kernel::FactKind::CallPrepared),
        "coordination tool must pass prepare_and_gate: {facts:?}"
    );
    let outcome = facts
        .iter()
        .find_map(|f| match &f.fact {
            core_contracts::agent_kernel::DurableFact::ToolOutcomeCommitted { outcome, .. } => {
                Some(outcome.clone())
            }
            _ => None,
        })
        .expect("tool outcome committed");
    assert!(
        matches!(
            outcome,
            core_contracts::agent_kernel::ToolOutcome::Succeeded(_)
        ),
        "TeamCreate must succeed after catalog refreeze: {outcome:?}"
    );
    stop(server).await;
}

/// 第二个工具等待审批时，首个调用不得遗失已消费的许可。
#[tokio::test]
async fn sdv_e2e_mixed_batch_waits_before_consuming_permits() {
    let dir = tempfile::tempdir().unwrap();
    let session = "88888888-aaaa-bbbb-cccc-444444444448";
    let counter = Arc::new(AtomicUsize::new(0));
    let rounds = vec![
        tool_round(
            "",
            &[
                (
                    "read-first",
                    "Read",
                    json!({"file_path":dir.path().join("sample.txt")}),
                ),
                ("write-next", "KernelProbe", json!({"x":1})),
            ],
        ),
        text_round("done"),
    ];
    std::fs::write(dir.path().join("sample.txt"), "file-value-324").unwrap();
    let server = start(dir.path(), rounds, vec![mutating_probe(counter.clone())]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, receipt) = prompt(address, session, "mixed batch").await;
    assert_eq!(status, 202);
    let id = receipt["prompt_id"].as_str().unwrap();
    let asked = next_event(&mut stream, "permission.asked").await;
    assert_eq!(asked["properties"]["permission"], "KernelProbe");
    let (_, pending) = reopen_run(dir.path(), id).await;
    use core_contracts::agent_kernel::{DurableFact, ToolOutcome};
    assert!(
        !pending
            .iter()
            .any(|f| matches!(f.fact, DurableFact::ExecutionPermitted { .. }))
    );
    assert_eq!(
        reply_permission(
            address,
            dir.path(),
            asked["properties"]["id"].as_str().unwrap(),
            "once"
        )
        .await
        .0,
        200
    );
    wait_idle(address, session).await;
    let (_, facts) = reopen_run(dir.path(), id).await;
    assert!(facts.iter().any(|f| matches!(&f.fact, DurableFact::ToolOutcomeCommitted { call_id, outcome: ToolOutcome::Succeeded(data), .. } if call_id.as_str() == "read-first" && data.content.as_str().is_some_and(|s| s.contains("file-value-324")))));
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    assert_eq!(server.sends.load(Ordering::SeqCst), 2);
    stop(server).await;
}

/// A single model response may request ten independent child agents.
#[tokio::test]
async fn sdv_e2e_ten_agents_one_batch() {
    let dir = tempfile::tempdir().unwrap();
    let session = "88888888-aaaa-bbbb-cccc-444444444449";
    let ids: Vec<_> = (0..10).map(|i| format!("player-{i}")).collect();
    let calls: Vec<_> = ids.iter().map(|id| (id.as_str(), "Agent", json!({"description":id, "prompt":id, "run_in_background":false, "subagent_type":"general-purpose"}))).collect();
    let mut rounds = vec![tool_round("", &calls)];
    rounds.extend((0..10).map(|_| text_round("player done")));
    rounds.push(text_round("game done"));
    let server = start(dir.path(), rounds, vec![]).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, receipt) = prompt(address, session, "ten players").await;
    assert_eq!(status, 202);
    let mut approvals = std::collections::BTreeSet::new();
    for _ in 0..10 {
        let asked = next_event(&mut stream, "permission.asked").await;
        assert_eq!(asked["properties"]["permission"], "Agent");
        let id = asked["properties"]["id"].as_str().unwrap();
        assert!(approvals.insert(id.to_owned()));
        assert_eq!(
            reply_permission(address, dir.path(), id, "once").await.0,
            200
        );
    }
    wait_idle(address, session).await;
    let (_, facts) = reopen_run(dir.path(), receipt["prompt_id"].as_str().unwrap()).await;
    use core_contracts::agent_kernel::{DurableFact, ToolOutcome};
    let outcomes: Vec<_> = facts
        .iter()
        .filter_map(|f| match &f.fact {
            DurableFact::ToolOutcomeCommitted { outcome, .. } => Some(outcome),
            _ => None,
        })
        .collect();
    assert_eq!(outcomes.len(), 10);
    assert!(outcomes.iter().all(|result|matches!(result,ToolOutcome::Succeeded(data) if data.content.as_str().is_some_and(|s|s.contains("player done")))), "{outcomes:?}");
    assert_eq!(server.sends.load(Ordering::SeqCst), 12);
    stop(server).await;
}

/// 场景 8b：经 Agent 工具启动子代理并把结果交回父代理。
#[tokio::test]
async fn sdv_e2e_subagent_dispatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = "88888888-aaaa-bbbb-cccc-444444444444";
    let rounds = vec![
        tool_round(
            "dispatch subagent",
            &[(
                "call-1",
                "Agent",
                json!({
                    "description": "sub task", "prompt": "do the sub task", "run_in_background": false
                }),
            )],
        ),
        text_round("sub done"),
        text_round("parent done"),
    ];
    let received = Arc::new(AtomicUsize::new(0));
    let seen = received.clone();
    let observer: fixtures::ModelObserver = Arc::new(move |call| {
        use model_access_contracts::inference::{ContentBlock, MessageContent};
        for message in &call.messages {
            if let MessageContent::Blocks(blocks) = &message.content {
                for block in blocks {
                    if let ContentBlock::ToolResult {
                        tool_use_id,
                        content: Some(MessageContent::Text(body)),
                        ..
                    } = block
                        && tool_use_id == "call-1"
                        && body.contains("sub done")
                    {
                        seen.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        }
    });
    let server = start_observed(dir.path(), rounds, vec![], Some(observer)).await;
    let address = server.address;
    readiness(address).await;
    create_session(address, session, dir.path(), "default").await;
    let mut stream = open_stream(address, dir.path()).await;
    let (status, receipt) = prompt(address, session, "dispatch a subagent").await;
    assert_eq!(status, 202, "receipt: {receipt}");
    let run_id = receipt["prompt_id"].as_str().expect("run id").to_owned();
    let asked = next_event(&mut stream, "permission.asked").await;
    assert_eq!(asked["properties"]["permission"], "Agent");
    assert_eq!(asked["properties"]["sessionID"], session);
    assert_eq!(server.sends.load(Ordering::SeqCst), 1);
    let id = asked["properties"]["id"].as_str().expect("ask id");
    let (status, _) = reply_permission(address, dir.path(), id, "once").await;
    assert_eq!(status, 200);
    wait_idle(address, session).await;
    let (_snap, facts) = reopen_run(dir.path(), &run_id).await;
    let kinds: Vec<_> = facts.iter().map(|f| f.fact.kind()).collect();
    assert!(
        kinds.contains(&core_contracts::agent_kernel::FactKind::CallPrepared),
        "Agent tool must pass prepare_and_gate (no longer 'not member'): {kinds:?}"
    );
    assert!(
        kinds.contains(&core_contracts::agent_kernel::FactKind::ExecutionPermitted),
        "Agent tool must be permitted after prepare: {kinds:?}"
    );
    let outcome = facts
        .iter()
        .find_map(|f| match &f.fact {
            core_contracts::agent_kernel::DurableFact::ToolOutcomeCommitted { outcome, .. } => {
                Some(outcome.clone())
            }
            _ => None,
        })
        .expect("tool outcome committed");
    assert!(
        matches!(
            outcome,
            core_contracts::agent_kernel::ToolOutcome::Succeeded(_)
        ),
        "Agent dispatch must complete: {outcome:?}"
    );
    assert_eq!(
        server.sends.load(Ordering::SeqCst),
        3,
        "parent, child, parent"
    );
    assert_eq!(
        received.load(Ordering::SeqCst),
        1,
        "parent receives the child result once"
    );
    stop(server).await;
}
