//! V2 对话经模型目录中的回环 provider 完成一次 Turn，为迁移到 V2 入口的夹具提供事件源。

use axum::{Json, Router, routing::post};
use core_bootstrap::{AssemblyRequest, ShutdownReason, assemble};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const TOKEN: &str = "v2-loopback-test-token";
const PROVIDER: &str = "fixture";
const MODEL: &str = "fixture-model";
const SESSION: &str = "00000000-0000-4000-8000-00000000dd01";

#[tokio::test]
async fn v2_prompt_completes_through_a_catalog_loopback_model() {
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
    let upstream = tokio::spawn(async move { axum::serve(model_socket, model).await.unwrap() });

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let config = path.join(".cac");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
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
    // 本二进制只包含这一个测试，环境变量在运行时启动前写入，没有并发读取者。
    unsafe {
        std::env::set_var("CODEAGENT3_CONFIG_DIR", &config);
        std::env::set_var("CODEAGENT_ALLOW_INSECURE_MODEL_HTTP", "1");
    }

    let core = assemble(
        AssemblyRequest::new(&path, loopback(), TOKEN).with_settings_models(),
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
        &json!({ "sessionId": SESSION, "workspaceId": workspace_id }).to_string(),
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 200"), "{created}");
    let prompt = json!({
        "model": {"providerID": PROVIDER, "modelID": MODEL},
        "parts": [{"type": "text", "text": "hello"}],
    })
    .to_string();
    let accepted = request(
        addr,
        "POST",
        &format!("/api/v2/session/{SESSION}/prompt_async"),
        &auth,
        &prompt,
    )
    .await;
    assert!(accepted.starts_with("HTTP/1.1 20"), "{accepted}");
    let observed = timeout(Duration::from_secs(10), async {
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    let status = request(
        addr,
        "GET",
        &format!("/api/v2/session/status?session_id={SESSION}"),
        &auth,
        "",
    )
    .await;
    let catalog = request(addr, "GET", "/api/v2/config/providers", &auth, "").await;
    let providers = request(addr, "GET", "/api/v1/model-providers", &auth, "").await;
    core.shutdown(ShutdownReason::Requested).await.unwrap();
    upstream.abort();
    assert!(
        observed,
        "catalog loopback model must receive the V2 turn; accepted={accepted}; status={status}; catalog={catalog}; providers={providers}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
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
