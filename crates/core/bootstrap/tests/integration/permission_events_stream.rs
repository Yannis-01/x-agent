//! 通过真实服务端的 v2 接口验证：审批插件发出的 permission.asked / permission.replied 会经事件通道推送给客户端，
//! 客户端收到询问后可以通过 SDK 接口回复，工具随后继续执行。
//! 额外工作目录的增删接口在成功后也会经事件通道推送 working_directories.updated。
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::LocalService;
use core_contracts::{CallContext, ModelRef, ToolCallId};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::Path,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolBodyOutput, ToolCall, ToolCallContext, ToolCatalog, ToolDefinition,
    ToolExecutor, ToolGateway, ToolName, ToolOutcome, ToolPreparation, ToolRawOutput,
    ToolRegistrationOptions, ToolRegistrationOwner, ToolResult, ToolSourceId,
};

const AUTH: &str = "local-permission-events-test";
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f3";
const DEADLINE: Duration = Duration::from_secs(10);

/// SDV for the permission notifications on the client event stream.
/// # Brief
/// A tool without an allow rule produces permission.asked on the event stream with the SDK fields; a
/// Once reply through the SDK endpoint produces permission.replied and the tool then completes.
#[tokio::test]
async fn sdv_permission_notifications_reach_the_event_stream() {
    exercise_decision(false, false).await;
}

#[tokio::test]
async fn opposite_clients_resolve_one_request_and_publish_only_the_winner() {
    exercise_decision(true, false).await;
}

#[tokio::test]
async fn an_earlier_ask_cannot_authorize_a_tool_after_the_session_switches_to_deny() {
    exercise_decision(false, true).await;
}

/// SDV for the pending list filtered by the session directory.
/// # Brief
/// A pending ask records its session's working directory, so the SDK list filtered by that directory
/// returns it. The same directory spelled with another case, with forward slashes or with the
/// Windows verbatim prefix must match too: the TUI always recovers pending approvals with this filter.
#[tokio::test]
async fn sdv_pending_list_matches_the_session_directory_in_any_spelling() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let runtime = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let scope = runtime.authority.root_scope();
    let access = ToolAccessPolicy::new(
        runtime
            .authority
            .caller("agent".into(), SESSION.into(), vec![])
            .unwrap(),
        scope.clone(),
        None,
        Default::default(),
    )
    .unwrap();
    runtime
        .service
        .register(
            &scope,
            ordinary_tool(),
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new("test/ordinary").unwrap(),
            ),
        )
        .unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(
        catalog("127.0.0.1:9".parse().unwrap()),
        gateway,
        async {
            let _ = stopped.await;
        },
    ));
    let (status, body) = create_session(address, directory.path()).await;
    assert_eq!(status, 200, "{body}");

    let invoking = {
        let service = runtime.service.clone();
        tokio::spawn(async move {
            let mut request = CallContext::new(
                "request".into(),
                "trace".into(),
                Instant::now() + Duration::from_secs(20),
                "subject".into(),
            );
            request.session_id = Some(SESSION.into());
            let context = ToolCallContext::new(request, access).unwrap();
            let call = ToolCall {
                call_id: ToolCallId::from("call-directory".to_owned()),
                name: ToolName::new("Ordinary").unwrap(),
                arguments: json!({}),
            };
            let prepared = match service.prepare(call, context).await.unwrap() {
                ToolPreparation::Ready(prepared) => prepared,
                ToolPreparation::Finished(result) => {
                    panic!("finished early: {:?}", result.outcome())
                }
            };
            service.invoke(prepared).await.unwrap()
        })
    };
    wait_for_pending(address).await;

    let plain = directory.path().to_string_lossy().replace('\\', "/");
    let spellings = [
        plain.clone(),
        plain.to_lowercase(),
        plain.replace('/', "\\"),
    ];
    for spelling in &spellings {
        let path = format!(
            "/api/v2/permission?directory={}",
            spelling.replace(':', "%3A").replace(' ', "%20")
        );
        let (status, pending) = sdk_call(address, "GET", &path, Value::Null).await;
        assert_eq!(status, 200, "{spelling}: {pending}");
        let found = pending
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["sessionID"] == SESSION));
        assert!(found, "the pending ask is hidden by filter {spelling}: {pending}");
    }
    let (status, other) = sdk_call(
        address,
        "GET",
        "/api/v2/permission?directory=C%3A%2Fdefinitely%2Felsewhere",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{other}");
    assert!(
        other
            .as_array()
            .is_some_and(|items| items.iter().all(|item| item["sessionID"] != SESSION)),
        "an unrelated directory must not match: {other}"
    );

    invoking.abort();
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 等到待审批列表里出现本会话的请求。
async fn wait_for_pending(address: SocketAddr) {
    timeout(DEADLINE, async {
        loop {
            let (status, pending) = sdk_call(address, "GET", "/api/v2/permission", Value::Null).await;
            assert_eq!(status, 200, "{pending}");
            if pending
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["sessionID"] == SESSION))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the ask never became pending");
}

async fn exercise_decision(race: bool, tighten: bool) {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let runtime = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let scope = runtime.authority.root_scope();
    let access = ToolAccessPolicy::new(
        runtime
            .authority
            .caller("agent".into(), SESSION.into(), vec![])
            .unwrap(),
        scope.clone(),
        None,
        Default::default(),
    )
    .unwrap();
    runtime
        .service
        .register(
            &scope,
            ordinary_tool(),
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new("test/ordinary").unwrap(),
            ),
        )
        .unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(
        catalog("127.0.0.1:9".parse().unwrap()),
        gateway,
        async {
            let _ = stopped.await;
        },
    ));
    // 先打开事件流，再触发询问。
    // 事件流按会话的所有者和目录过滤，所以先建立一个真实的会话。
    let (status, body) = create_session(address, directory.path()).await;
    assert_eq!(status, 200, "{body}");
    let mut stream = open_stream(address, directory.path()).await;

    let invoking = {
        let service = runtime.service.clone();
        tokio::spawn(async move {
            let mut request = CallContext::new(
                "request".into(),
                "trace".into(),
                Instant::now() + Duration::from_secs(20),
                "subject".into(),
            );
            request.session_id = Some(SESSION.into());
            let context = ToolCallContext::new(request, access).unwrap();
            let call = ToolCall {
                call_id: ToolCallId::from("call-1".to_owned()),
                name: ToolName::new("Ordinary").unwrap(),
                arguments: json!({}),
            };
            let prepared = match service.prepare(call, context).await.unwrap() {
                ToolPreparation::Ready(prepared) => prepared,
                ToolPreparation::Finished(result) => {
                    panic!("finished early: {:?}", result.outcome())
                }
            };
            service.invoke(prepared).await.unwrap()
        })
    };

    let asked = next_event(&mut stream, "permission.asked").await;
    let properties = &asked["properties"];
    assert_eq!(properties["sessionID"], SESSION);
    assert_eq!(properties["permission"], "Ordinary");
    assert!(properties["metadata"].is_object(), "{properties}");
    assert!(properties["id"].is_string(), "{properties}");
    assert!(!invoking.is_finished(), "the tool ran before the reply");

    let id = properties["id"].as_str().unwrap().to_owned();
    if tighten {
        let path = format!(
            "/api/v2/session/{SESSION}?directory={}",
            query_value(directory.path())
        );
        let (status, update) = sdk_call(
            address,
            "PATCH",
            &path,
            json!({"permission_mode": "dontAsk"}),
        )
        .await;
        assert_eq!(status, 200, "{update}");
        assert_eq!(update["permission_mode"], "dontAsk", "{update}");
        assert!(!invoking.is_finished());
    }
    let winner = if race {
        let (allow, reject) = tokio::join!(
            reply(address, directory.path(), &id, "once"),
            reply(address, directory.path(), &id, "reject"),
        );
        match (allow.0, reject.0) {
            (200, 409) => "once",
            (409, 200) => "reject",
            _ => panic!("unexpected results {allow:?} {reject:?}"),
        }
    } else {
        let (status, body) = reply(address, directory.path(), &id, "once").await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body, true, "{body}");
        "once"
    };

    let replied = next_event(&mut stream, "permission.replied").await;
    assert_eq!(replied["properties"]["requestID"], id);
    assert_eq!(replied["properties"]["reply"], winner);
    assert_eq!(replied["properties"]["effective_reply"], winner);

    let result = timeout(DEADLINE, invoking).await.unwrap().unwrap();
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(_))) == (winner == "once" && !tighten),
        "{:?}",
        result.outcome()
    );
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 一个没有允许规则的工具，执行前会被转为询问。
fn ordinary_tool() -> ToolDefinition {
    let executor: ToolExecutor = std::sync::Arc::new(|_execution| {
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!(
                {"echo": true}
            ))))
        })
    });
    ToolDefinition::new(
        ToolName::new("Ordinary").unwrap(),
        "An ordinary tool without an allow rule",
        json!({"type": "object"}),
        Vec::new(),
        None,
        executor,
        std::sync::Arc::new(|raw: &ToolRawOutput| {
            Ok(ToolResult {
                content: raw.value().to_string(),
                structured: Some(raw.value().clone()),
                is_error: false,
                truncated: false,
            })
        }),
    )
    .unwrap()
}

/// 服务启动需要的最小模型目录；这里不发起模型请求。
fn catalog(upstream: SocketAddr) -> CatalogConfig<LoopbackModelProvider> {
    let route = LoopbackModelProvider::new(upstream, "model-a", Some("key-a"))
        .unwrap()
        .with_dispatch_fingerprint(None);
    CatalogConfig {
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
    }
}

/// 把目录写成查询参数：统一用斜杠，转义冒号和空格。
fn query_value(directory: &Path) -> String {
    directory
        .to_string_lossy()
        .replace('\\', "/")
        .replace(':', "%3A")
        .replace(' ', "%20")
}
/// 打开客户端事件流；服务尚未开始监听时重试。
async fn open_stream(address: SocketAddr, directory: &Path) -> BufReader<TcpStream> {
    timeout(DEADLINE, async {
        loop {
            if let Ok(Ok(mut stream)) =
                timeout(Duration::from_millis(500), TcpStream::connect(address)).await
            {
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
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        if first_line.is_empty() {
                            first_line = line.clone();
                            ok = first_line.contains("200");
                        }
                        if line == "\r\n" {
                            break;
                        }
                    }
                    if ok {
                        return reader;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the event stream did not open")
}

/// 读取事件流，直到出现指定类型的事件；返回它的 data 内容。
async fn next_event(reader: &mut BufReader<TcpStream>, expected: &str) -> Value {
    let found = timeout(DEADLINE, async {
        let mut event = String::new();
        let mut data: Vec<String> = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap() == 0 {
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
        .unwrap_or_else(|| panic!("the stream closed before {expected}"));
    serde_json::from_str(&body).unwrap()
}

/// 通过 SDK 接口回复“允许一次”。
async fn reply(address: SocketAddr, directory: &Path, id: &str, choice: &str) -> (u16, Value) {
    let body = json!({"reply": choice, "message": "ok"}).to_string();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST /api/v2/permission/{id}/reply?workspace={} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        query_value(directory),
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8(response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

/// 建立一个会话；事件通道用它的所有者和目录做路由。
async fn create_session(address: SocketAddr, directory: &Path) -> (u16, Value) {
    let body = json!({"sessionId": SESSION, "permission_mode": "default"}).to_string();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST /api/v2/session?directory={} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        query_value(directory),
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8(response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

/// 通过 SDK 接口发送一个带 JSON 请求体的请求，返回状态码和响应正文。
async fn sdk_call(address: SocketAddr, method: &str, path: &str, body: Value) -> (u16, Value) {
    let body = body.to_string();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8(response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

/// SDV for the working_directories.updated notification on the client event stream.
/// # Brief
/// Adding and then removing a session's additional directory through the SDK route each produce
/// working_directories.updated with the session id, the full directory list and the persist flag;
/// removing a directory that is not there fails and produces nothing.
#[tokio::test]
async fn sdv_working_directories_updates_reach_the_event_stream() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(
        catalog("127.0.0.1:9".parse().unwrap()),
        gateway,
        async {
            let _ = stopped.await;
        },
    ));
    // 先建立会话并打开事件流，再触发目录变化。
    let (status, body) = create_session(address, directory.path()).await;
    assert_eq!(status, 200, "{body}");
    let mut stream = open_stream(address, directory.path()).await;
    let route = format!("/api/v2/session/{SESSION}/working-directory");
    let extra = directory.path().join("extra");
    std::fs::create_dir(&extra).unwrap();

    let (status, body) = sdk_call(
        address,
        "POST",
        &route,
        json!({"path": extra.to_string_lossy(), "persist": false}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let listed = body["directories"][0]["path"].as_str().unwrap().to_owned();
    let added = next_event(&mut stream, "working_directories.updated").await;
    let properties = &added["properties"];
    assert_eq!(properties["sessionID"], SESSION);
    assert_eq!(properties["persist"], false);
    assert!(properties.get("timestamp").is_none(), "{properties}");
    assert_eq!(
        properties["directories"],
        json!([{"path": listed, "source": "session"}]),
        "{properties}"
    );

    let (status, body) = sdk_call(
        address,
        "DELETE",
        &route,
        json!({"path": extra.to_string_lossy()}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let removed = next_event(&mut stream, "working_directories.updated").await;
    assert_eq!(removed["properties"]["sessionID"], SESSION);
    assert_eq!(removed["properties"]["persist"], false);
    assert_eq!(removed["properties"]["directories"], json!([]), "{removed}");

    // 删除不存在的目录返回 404，不会产生新的事件：随后的一次成功操作之前没有多出事件。
    let (status, _) = sdk_call(
        address,
        "DELETE",
        &route,
        json!({"path": extra.to_string_lossy()}),
    )
    .await;
    assert_eq!(status, 404);
    let (status, body) = sdk_call(
        address,
        "POST",
        &route,
        json!({"path": extra.to_string_lossy(), "persist": false}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let again = next_event(&mut stream, "working_directories.updated").await;
    assert_eq!(
        again["properties"]["directories"].as_array().unwrap().len(),
        1
    );
    stop.send(()).unwrap();
    let mut tail = Vec::new();
    timeout(DEADLINE, stream.read_to_end(&mut tail))
        .await
        .expect("the open SSE connection must close on shutdown")
        .unwrap();
    assert!(
        tail.ends_with(b"0\r\n\r\n"),
        "expected the final HTTP chunk"
    );
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}
