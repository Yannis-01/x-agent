//! V2 对话经模型目录中的回环 provider 完成 Turn，并验证工作区事件投递；为迁移到 V2 入口的夹具提供事件源。

use axum::{Json, Router, routing::post};
use futures_util::StreamExt;
use core_bootstrap::{AssemblyRequest, RunningCore, ShutdownReason, assemble};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::Mutex,
    time::timeout,
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

const TOKEN: &str = "v2-loopback-test-token";
const PROVIDER: &str = "fixture";
const MODEL: &str = "fixture-model";
const DEADLINE: Duration = Duration::from_secs(10);

static SERIAL: Mutex<()> = Mutex::const_new(());

struct Harness {
    calls: Arc<AtomicUsize>,
    _config: tempfile::TempDir,
}

/// 每个测试使用独立的模型夹具与配置目录；环境变量只在 [`SERIAL`] 保护下写入。
async fn harness() -> Harness {
    let model_socket = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let model_addr = model_socket.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let model = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(input): Json<Value>| {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                assert_eq!(input["model"], MODEL);
                Json(json!({
                    "choices": [{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"hello from model"}}],
                    "usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}
                }))
            }
        }),
    );
    // 每个测试有自己的运行时；模型夹具必须在进程级线程上常驻。
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move { axum::serve(model_socket, model).await.unwrap() });
    });
    let config = tempfile::tempdir().unwrap();
    std::fs::write(
        config.path().join("settings.json"),
        json!({
            "enterprise": {
                "providers": {
                    PROVIDER: {
                        "name": "Loopback fixture",
                        "apiBaseUrl": format!("http://{model_addr}/v1"),
                        "apiKey": "fixture-key",
                        "mainModel": MODEL,
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    // 环境变量在串行测试开始前写入，没有并发读取者。
    unsafe {
        std::env::set_var("CODEAGENT3_CONFIG_DIR", config.path());
        std::env::set_var("CODEAGENT_ALLOW_INSECURE_MODEL_HTTP", "1");
    }
    Harness {
        calls,
        _config: config,
    }
}

async fn start(path: &Path, session: &str) -> (RunningCore, SocketAddr, String, String) {
    let core = assemble(
        AssemblyRequest::new(path, loopback(), TOKEN).with_settings_models(),
    )
    .await
    .unwrap();
    let addr = core.local_addr().unwrap();
    let auth = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let workspace = path.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace_text = workspace.to_string_lossy().into_owned();
    let registered = request(
        addr,
        "POST",
        "/api/v1/workspaces",
        &auth,
        &json!({ "cwd": workspace_text }).to_string(),
    )
    .await;
    assert!(registered.starts_with("HTTP/1.1 200"), "{registered}");
    let workspace_id = body(&registered)["id"].as_str().unwrap().to_owned();
    let create_path = format!(
        "/api/v1/session?directory={}",
        percent_encode(&workspace_text)
    );
    let created = request(
        addr,
        "POST",
        &create_path,
        &auth,
        &json!({ "sessionId": session, "workspaceId": workspace_id }).to_string(),
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    (core, addr, auth, workspace_text)
}

async fn prompt(addr: SocketAddr, auth: &str, session: &str) -> String {
    let body = json!({
        "model": {"providerID": PROVIDER, "modelID": MODEL},
        "parts": [{"type": "text", "text": "hello"}],
    })
    .to_string();
    let accepted = request(
        addr,
        "POST",
        &format!("/api/v2/session/{session}/prompt_async"),
        auth,
        &body,
    )
    .await;
    assert!(accepted.starts_with("HTTP/1.1 20"), "{accepted}");
    accepted
}

#[tokio::test]
async fn v2_prompt_completes_through_a_catalog_loopback_model() {
    let _serial = SERIAL.lock().await;
    let harness = harness().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let session = "00000000-0000-4000-8000-00000000dd01";
    let (core, addr, auth, _workspace) = start(&path, session).await;
    let before = harness.calls.load(Ordering::SeqCst);
    prompt(addr, &auth, session).await;
    let observed = timeout(DEADLINE, async {
        while harness.calls.load(Ordering::SeqCst) == before {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    core.shutdown(ShutdownReason::Requested).await.unwrap();
    assert!(observed, "catalog loopback model must receive the V2 turn");
    assert_eq!(harness.calls.load(Ordering::SeqCst), before + 1);
}

#[tokio::test]
async fn v2_events_reach_the_workspace_stream_and_release_the_connection() {
    const SESSION: &str = "00000000-0000-4000-8000-00000000dd02";
    let _serial = SERIAL.lock().await;
    let _harness = harness().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let (core, addr, auth, workspace) = start(&path, SESSION).await;
    let stream = format!(
        "/api/v1/event?workspace={}",
        percent_encode(&workspace)
    );
    let mut sse = start_sse(addr, &stream, &auth).await;
    prompt(addr, &auth, SESSION).await;
    let mut seen = Vec::new();
    let delivered = timeout(DEADLINE, async {
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(sse.read_line(&mut line).await.unwrap(), 0);
            if let Some(json) = line.strip_prefix("data: ") {
                seen.push(json.to_owned());
                if json.contains(SESSION) {
                    break;
                }
            }
        }
    })
    .await
    .is_ok();
    assert!(
        delivered,
        "V2 turn must publish a session event to the workspace stream; seen={seen:?}"
    );
    assert_delivery(addr, &auth, [1, 0, 0]).await;
    drop(sse);
    assert_delivery(addr, &auth, [0, 0, 0]).await;
    core.shutdown(ShutdownReason::Requested).await.unwrap();
}

async fn assert_delivery(addr: SocketAddr, headers: &str, active: [u64; 3]) {
    let transports = ["sse", "native_websocket", "browser_websocket"];
    let mut expected = json!({});
    for (transport, count) in transports.into_iter().zip(active) {
        expected[transport] = json!({
            "active_connections": count,
            "sampled_connections": if transport == "sse" { 0 } else { count },
            "pending_durable_events": 0,
            "max_pending_durable_events": 0
        });
    }
    let mut observed = Value::Null;
    let settled = timeout(DEADLINE, async {
        loop {
            let response = request(addr, "GET", "/api/v1/status", headers, "").await;
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            observed = body(&response)["observations"]["event_delivery"].clone();
            if observed == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(settled.is_ok(), "observation {observed} did not settle to {expected}");
}

#[tokio::test]
async fn v2_events_reach_the_native_websocket_and_release_the_connection() {
    const SESSION: &str = "00000000-0000-4000-8000-00000000dd03";
    let _serial = SERIAL.lock().await;
    let _harness = harness().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let (core, addr, auth, _workspace) = start(&path, SESSION).await;
    let mut request = format!("ws://{addr}/api/v1/sessions/{SESSION}/events/ws")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {TOKEN}").parse().unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    prompt(addr, &auth, SESSION).await;
    let mut frames = Vec::new();
    let delivered = timeout(DEADLINE, async {
        while let Some(Ok(Message::Text(frame))) = socket.next().await {
            frames.push(frame.as_str().to_owned());
            let event: Value = serde_json::from_str(frame.as_str()).unwrap();
            if event["session_id"] == SESSION && event["sequence"].as_u64().is_some_and(|n| n > 0) {
                break;
            }
        }
    })
    .await;
    assert!(
        delivered.is_ok(),
        "V2 turn must reach the native websocket; frames={frames:?}"
    );
    assert_delivery(addr, &auth, [0, 1, 0]).await;
    drop(socket);
    assert_delivery(addr, &auth, [0, 0, 0]).await;
    core.shutdown(ShutdownReason::Requested).await.unwrap();
}

async fn start_sse(addr: SocketAddr, path: &str, headers: &str) -> BufReader<TcpStream> {
    let mut socket = BufReader::new(TcpStream::connect(addr).await.unwrap());
    socket
        .get_mut()
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n{headers}\r\n").as_bytes())
        .await
        .unwrap();
    timeout(DEADLINE, async {
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    })
    .await
    .unwrap();
    socket
}

async fn request(addr: SocketAddr, method: &str, uri: &str, headers: &str, body: &str) -> String {
    let mut io = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{method} {uri} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    );
    io.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(10), io.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response
}

fn body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}
