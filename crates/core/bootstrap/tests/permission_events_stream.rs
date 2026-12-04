//! 通过真实服务端验证：审批插件发出的 permission.asked / permission.replied 会经事件通道推送给客户端，
//! 客户端收到询问后可以通过 SDK 接口回复，工具随后继续执行。
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::LocalService;
use core_contracts::{CallContext, ModelRef, ToolCallId};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolBodyOutput, ToolCall, ToolCallContext, ToolCatalog,
    ToolDefinition, ToolExecutor, ToolGateway, ToolName, ToolOutcome, ToolPreparation,
    ToolRawOutput, ToolRegistrationOptions, ToolRegistrationOwner, ToolResult, ToolSourceId,
};

const AUTH: &str = "local-permission-events-test";
const SESSION: &str = "permission-events-session";
const DEADLINE: Duration = Duration::from_secs(10);

/// SDV for the permission notifications on the client event stream.
/// # Brief
/// A tool without an allow rule produces permission.asked on the event stream with the SDK fields; a
/// Once reply through the SDK endpoint produces permission.replied and the tool then completes.
#[tokio::test]
async fn sdv_permission_notifications_reach_the_event_stream() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let runtime = service.tool_runtime().expect("the server mounts the tool runtime");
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
    let (status, body) = create_session(address).await;
    assert_eq!(status, 201, "{body}");
    let mut stream = open_stream(address).await;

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
    let (status, body) = reply(address, &id).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, true, "{body}");

    let replied = next_event(&mut stream, "permission.replied").await;
    assert_eq!(replied["properties"]["requestID"], id);
    assert_eq!(replied["properties"]["reply"], "once");
    assert_eq!(replied["properties"]["effectiveReply"], "once");

    let result = timeout(DEADLINE, invoking).await.unwrap().unwrap();
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(_))),
        "{:?}",
        result.outcome()
    );
    stop.send(()).unwrap();
    timeout(DEADLINE, server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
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
            provider_id: "first".into(),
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

/// 打开客户端事件流；服务尚未开始监听时重试。
async fn open_stream(address: SocketAddr) -> BufReader<TcpStream> {
    timeout(DEADLINE, async {
        loop {
            if let Ok(Ok(mut stream)) =
                timeout(Duration::from_millis(500), TcpStream::connect(address)).await
            {
                let _ = stream.set_nodelay(true);
                let request = format!(
                    "GET /api/v1/event HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nAccept: text/event-stream\r\n\r\n"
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
async fn reply(address: SocketAddr, id: &str) -> (u16, Value) {
    let body = json!({"reply": "once", "message": "ok"}).to_string();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST /api/v1/permission/{id}/reply HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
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
async fn create_session(address: SocketAddr) -> (u16, Value) {
    let body = json!({"session_id": SESSION}).to_string();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST /api/v1/sessions HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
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
