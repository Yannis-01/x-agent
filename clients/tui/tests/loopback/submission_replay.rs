//! 响应丢失后，真实终端从新连接查询原已提交的回执。

use super::*;
use axum::{
    body::{Bytes, to_bytes},
    http::{Method, StatusCode},
};
use serde_json::Value;
use std::{
    io,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Notify;

#[tokio::test]
async fn terminal_reuses_the_original_submission_after_reconnection_and_commits_new_input_after_success()
 {
    let mut server = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    server.auth_token = Some("terminal-token".into());
    let commands = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&commands);
    let original = Arc::new(Mutex::new(None::<String>));
    let committed = Arc::clone(&original);
    let disconnect = Arc::new(Notify::new());
    let drop_first_stream = Arc::clone(&disconnect);
    let streams = Arc::new(AtomicUsize::new(0));
    let router = core_bootstrap::router(server).layer(middleware::from_fn(
        move |request: Request, next: middleware::Next| {
            let captured = Arc::clone(&captured);
            let committed = Arc::clone(&committed);
            let disconnect = Arc::clone(&drop_first_stream);
            let streams = Arc::clone(&streams);
            async move {
                if request.uri().path().ends_with("/events/stream") {
                    let first = streams.fetch_add(1, Ordering::SeqCst) == 0;
                    let response = next.run(request).await;
                    let (parts, _) = response.into_parts();
                    let open = futures_util::stream::iter([Ok::<_, io::Error>(
                        Bytes::from_static(b": open\n\n"),
                    )]);
                    let later = futures_util::stream::once(async move {
                        if first {
                            disconnect.notified().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                        Ok(Bytes::from_static(b": close\n\n"))
                    });
                    return Response::from_parts(parts, Body::from_stream(open.chain(later)));
                }
                if request.method() != Method::POST || !request.uri().path().ends_with("/turns") {
                    return next.run(request).await;
                }
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 4096).await.unwrap();
                let command: Value = serde_json::from_slice(&body).unwrap();
                let request_id = command["request_id"].as_str().unwrap().to_owned();
                let attempt = {
                    let mut captured = captured.lock().unwrap();
                    captured.push(command);
                    captured.len()
                };
                // 这些错误没有证明原提交的幂等键已属于另一个请求。
                let rejection = match attempt {
                    2 => Some((
                        StatusCode::UNAUTHORIZED,
                        "permission_denied",
                        Some(false),
                        request_id.as_str(),
                    )),
                    3 => Some((
                        StatusCode::FORBIDDEN,
                        "permission_denied",
                        Some(false),
                        request_id.as_str(),
                    )),
                    4 => Some((
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unavailable",
                        Some(true),
                        request_id.as_str(),
                    )),
                    5 => Some((
                        StatusCode::CONFLICT,
                        "conflict",
                        Some(true),
                        request_id.as_str(),
                    )),
                    6 => Some((
                        StatusCode::CONFLICT,
                        "conflict",
                        Some(false),
                        "another-request",
                    )),
                    7 => Some((StatusCode::CONFLICT, "conflict", None, request_id.as_str())),
                    8 => Some((
                        StatusCode::CONFLICT,
                        "version_conflict",
                        Some(false),
                        request_id.as_str(),
                    )),
                    _ => None,
                };
                if let Some((status, code, retryable, echoed)) = rejection {
                    let mut problem = serde_json::json!({"code":code,"request_id":echoed});
                    if let Some(retryable) = retryable {
                        problem["retryable"] = serde_json::json!(retryable);
                    }
                    return Response::builder()
                        .status(status)
                        .body(Body::from(problem.to_string()))
                        .unwrap();
                }
                let response = next.run(Request::from_parts(parts, Body::from(body))).await;
                if attempt != 1 {
                    return response;
                }
                assert_eq!(response.status(), StatusCode::ACCEPTED);
                let data = to_bytes(response.into_body(), 4096).await.unwrap();
                let receipt: Value = serde_json::from_slice(&data).unwrap();
                *committed.lock().unwrap() = Some(receipt["turn_id"].as_str().unwrap().into());
                // 接纳和幂等回执已提交，在客户端得到完整 JSON 之前丢失响应。
                Response::builder()
                    .status(StatusCode::ACCEPTED)
                    .body(Body::from("{"))
                    .unwrap()
            }
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::connect(address, Some("terminal-token"))
        .await
        .unwrap();
    let session = client
        .create_session(&CreateSession {
            request_id: "terminal-submit-replay".into(),
            idempotency_key: "terminal-submit-replay".into(),
            workspace_id: "workspace-local".into(),
            title: "提交回执".into(),
            config_profile: "config-default".into(),
        })
        .await
        .unwrap();
    let mut terminal = Terminal::start(address, &session.session_id);
    terminal.read("已订阅").await;
    terminal.send("同一份输入");
    terminal.read("命令失败").await;
    let original = original.lock().unwrap().clone().unwrap();
    disconnect.notify_one();
    terminal.read("已重新订阅").await;
    for _ in 0..7 {
        terminal.send("同一份输入");
        terminal.read("命令失败").await;
    }
    terminal.send("另一份输入");
    let independent = terminal.read("已提交").await;
    assert_ne!(
        independent.split_whitespace().nth(1),
        Some(original.as_str())
    );
    terminal.send("同一份输入");
    let replay = terminal.read("已提交").await;
    assert_eq!(replay.split_whitespace().nth(1), Some(original.as_str()));
    terminal.send("同一份输入");
    let fresh = terminal.read("已提交").await;
    assert_ne!(fresh, replay);
    let commands = commands.lock().unwrap();
    assert_eq!(commands.len(), 11);
    assert!(commands[1..8].iter().all(|command| command == &commands[0]));
    assert_eq!(commands[0], commands[9]);
    assert_ne!(
        commands[0]["idempotency_key"],
        commands[8]["idempotency_key"]
    );
    assert_ne!(
        commands[0]["idempotency_key"],
        commands[10]["idempotency_key"]
    );
    assert_ne!(commands[0]["request_id"], commands[10]["request_id"]);
    service.abort();
}

#[tokio::test]
async fn terminal_releases_only_the_key_that_the_server_confirms_belongs_to_another_submission() {
    let mut server = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    server.auth_token = Some("terminal-token".into());
    let commands = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = Arc::clone(&commands);
    let third = Arc::new(Notify::new());
    let third_arrival = Arc::clone(&third);
    let router = core_bootstrap::router(server).layer(middleware::from_fn(
        move |request: Request, next: middleware::Next| {
            let captured = Arc::clone(&captured);
            let third = Arc::clone(&third_arrival);
            async move {
                if request.method() != Method::POST || !request.uri().path().ends_with("/turns") {
                    return next.run(request).await;
                }
                let (mut parts, body) = request.into_parts();
                let body = to_bytes(body, 4096).await.unwrap();
                let mut command: Value = serde_json::from_slice(&body).unwrap();
                let attempt = {
                    let mut captured = captured.lock().unwrap();
                    captured.push(command.clone());
                    captured.len()
                };
                if attempt == 3 {
                    third.notify_one();
                }
                if attempt != 1 {
                    return next.run(Request::from_parts(parts, Body::from(body))).await;
                }
                // 先让相同键属于另一份请求，再模拟本终端未获得提交结果。
                command["input"] = serde_json::json!("另一份已接纳的输入");
                parts.headers.remove("content-length");
                let response = next
                    .run(Request::from_parts(parts, Body::from(command.to_string())))
                    .await;
                assert_eq!(response.status(), StatusCode::ACCEPTED);
                Response::builder()
                    .status(StatusCode::ACCEPTED)
                    .body(Body::from("{"))
                    .unwrap()
            }
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::connect(address, Some("terminal-token"))
        .await
        .unwrap();
    let session = client
        .create_session(&CreateSession {
            request_id: "terminal-submit-conflict".into(),
            idempotency_key: "terminal-submit-conflict".into(),
            workspace_id: "workspace-local".into(),
            title: "提交冲突".into(),
            config_profile: "config-default".into(),
        })
        .await
        .unwrap();
    let mut terminal = Terminal::start(address, &session.session_id);
    terminal.read("已订阅").await;
    terminal.send("待核对输入");
    terminal.read("命令失败").await;
    terminal.send("待核对输入");
    let refusal = terminal.read("命令失败").await;
    assert!(refusal.contains("HTTP 409"), "{refusal}");
    assert_eq!(commands.lock().unwrap().len(), 2);
    terminal.send("待核对输入");
    timeout(Duration::from_secs(5), third.notified())
        .await
        .unwrap();
    {
        let commands = commands.lock().unwrap();
        assert_eq!(commands[0], commands[1]);
        assert_ne!(
            commands[0]["idempotency_key"],
            commands[2]["idempotency_key"]
        );
        assert_ne!(commands[0]["request_id"], commands[2]["request_id"]);
    }
    terminal.read("已提交").await;
    service.abort();
}
