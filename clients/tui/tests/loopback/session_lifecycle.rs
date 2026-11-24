use super::*;
use agent_client_sdk::SessionLifecycleCommand;
use axum::{
    Json,
    body::{Bytes, to_bytes},
    http::StatusCode,
    response::IntoResponse,
};
use serde_json::{Value, json};
use std::{
    io,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Notify;

async fn setup(
    router: axum::Router,
) -> (SocketAddr, Client, SessionId, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::connect(address, Some("terminal-token"))
        .await
        .unwrap();
    let session = client
        .create_session(&CreateSession {
            request_id: "lifecycle-terminal".into(),
            idempotency_key: "lifecycle-terminal".into(),
            workspace_id: "workspace-local".into(),
            title: "会话生命周期".into(),
            config_profile: "config-default".into(),
        })
        .await
        .unwrap()
        .session_id
        .into();
    (address, client, session, service)
}

fn server() -> axum::Router {
    let mut server = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    server.auth_token = Some("terminal-token".into());
    agent_server::router(server)
}

#[tokio::test]
async fn terminal_archives_idempotently_and_blocks_turn_writes_until_restored() {
    let writes = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let recorded = writes.clone();
    let router = server().layer(middleware::from_fn(
        move |request: Request, next: middleware::Next| {
            let recorded = recorded.clone();
            async move {
                let path = request.uri().path().to_owned();
                if request.method() != axum::http::Method::POST || path == "/api/v1/sessions" {
                    return next.run(request).await;
                }
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 8192).await.unwrap();
                let first_archive = {
                    let mut writes = recorded.lock().unwrap();
                    let first = path.ends_with("/archive")
                        && !writes.iter().any(|(path, _)| path.ends_with("/archive"));
                    writes.push((path, serde_json::from_slice(&body).unwrap()));
                    first
                };
                if first_archive {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "code":"conflict", "detail":"test write lock", "retryable":true
                        })),
                    )
                        .into_response();
                }
                next.run(Request::from_parts(parts, Body::from(body))).await
            }
        },
    ));
    let (address, client, session, service) = setup(router).await;
    let mut terminal = Terminal::start(address, session.as_str());
    terminal.read("已订阅").await;
    terminal.send("/archive");
    terminal.read("命令失败").await;
    terminal.send("/archive");
    terminal.read("会话状态 Archived (版本 1)").await;
    terminal.send("这段内容不应提交");
    terminal.read("会话已归档").await;
    terminal.send("/resume existing-turn");
    terminal.read("会话已归档").await;
    terminal.send("/cancel existing-turn");
    terminal.read("会话已归档").await;
    terminal.send("/approval yes");
    terminal.read("会话已归档").await;
    assert_eq!(
        client.get_snapshot(&session).await.unwrap().state,
        "Archived"
    );
    terminal.send("/restore");
    terminal.read("会话状态 Active (版本 2)").await;
    terminal.send("恢复后的第一条请求");
    terminal.read("已提交").await;
    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 4);
    assert_eq!(writes[0], writes[1]);
    assert_eq!(writes[0].1["state_version"], 0);
    assert!(writes[2].0.ends_with("/restore"));
    assert_eq!(writes[2].1["state_version"], 1);
    assert_ne!(
        writes[2].1["idempotency_key"],
        writes[0].1["idempotency_key"]
    );
    assert!(writes[3].0.ends_with("/turns"));
    service.abort();
}

#[tokio::test]
async fn terminal_projects_external_archive_and_restore_facts() {
    let (address, client, session, service) = setup(server()).await;
    let mut terminal = Terminal::start(address, session.as_str());
    terminal.read("已订阅").await;
    client
        .archive_session(&session, &lifecycle("archive-external", 0))
        .await
        .unwrap();
    terminal.read("SessionArchived").await;
    terminal.send("/status");
    terminal.read("会话状态 Archived (版本 1)").await;
    terminal.send("本终端已经看到外部归档");
    terminal.read("会话已归档").await;
    client
        .restore_session(&session, &lifecycle("restore-external", 1))
        .await
        .unwrap();
    terminal.read("SessionRestored").await;
    terminal.send("/status");
    terminal.read("会话状态 Active (版本 2)").await;
    terminal.send("本终端现在可以提交");
    terminal.read("已提交").await;
    service.abort();
}

#[tokio::test]
async fn terminal_status_shows_verified_recovery_and_session_backup_evidence() {
    let requests = Arc::new(AtomicUsize::new(0));
    let reads = requests.clone();
    let router = server().layer(middleware::from_fn(
        move |request: Request, next: middleware::Next| {
            let reads = reads.clone();
            async move {
                let path = request.uri().path();
                if path == "/api/v1/status" {
                    return Json(json!({
                        "status": "ready", "active_sessions": 1,
                        "last_successful_full_backup_unix_seconds": 1_700_000_000_u64,
                        "backup_retention_days": 30,
                        "last_backup_recovery": {
                            "duration_millis": 1230,
                            "completed_at_unix_seconds": 1_700_000_000_u64,
                            "reached": "read_only_maintenance"
                        }
                    }))
                    .into_response();
                }
                if let Some(session) = path
                    .strip_prefix("/api/v1/sessions/")
                    .and_then(|path| path.strip_suffix("/backup"))
                {
                    assert_eq!(request.headers()["authorization"], "Bearer terminal-token");
                    let first = reads.fetch_add(1, Ordering::SeqCst) == 0;
                    return Json(json!({
                        "last_successful_full_backup_unix_seconds": 1_700_000_000_u64,
                        "recoverable_cursor": format!("{session}:2"),
                        "current_cursor": if first { Some(format!("{session}:4")) } else { None },
                        "possible_event_loss_window": first.then(|| json!({
                            "earliest_unix_millis": 1_700_000_000_123_u64,
                            "latest_unix_millis": 1_700_000_000_999_u64
                        }))
                    }))
                    .into_response();
                }
                next.run(request).await
            }
        },
    ));
    let (address, _client, session, service) = setup(router).await;
    let mut terminal = Terminal::start(address, session.as_str());
    terminal.read("已订阅").await;
    terminal.send("/status");
    terminal
        .read("最近已验证全量备份 2023-11-14T22:13:20Z")
        .await;
    terminal.read("自动备份保留 30 天").await;
    terminal.read("最近一次恢复到只读维护耗时 1230 毫秒").await;
    terminal.read("可恢复事件序号 2，主库事件序号 4").await;
    terminal
        .read("2023-11-14T22:13:20.123Z 至 2023-11-14T22:13:20.999Z")
        .await;
    terminal.send("/status");
    terminal.read("可恢复事件序号 2，主库事件序号未知").await;
    terminal.read("可能丢失的事件时间未知").await;
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    service.abort();
}

#[tokio::test]
async fn terminal_respects_latest_lifecycle_on_reconnect_before_replay() {
    let disconnect = Arc::new(Notify::new());
    let streams = Arc::new(AtomicUsize::new(0));
    let drop_first_stream = disconnect.clone();
    let subscriptions = streams.clone();
    let router = server().layer(middleware::from_fn(
        move |request: Request, next: middleware::Next| {
            let events = request.uri().path().ends_with("/events/stream");
            let disconnect = drop_first_stream.clone();
            let streams = subscriptions.clone();
            async move {
                let response = next.run(request).await;
                if !events || !response.status().is_success() {
                    return response;
                }
                let first = streams.fetch_add(1, Ordering::SeqCst) == 0;
                let (parts, _) = response.into_parts();
                // 暂缓回放，以验证重连快照先于已归档事件应用状态。
                let open = futures_util::stream::iter([Ok::<_, io::Error>(Bytes::from_static(
                    b": open\n\n",
                ))]);
                let later = futures_util::stream::once(async move {
                    if first {
                        disconnect.notified().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                    Ok(Bytes::from_static(b": closed\n\n"))
                });
                Response::from_parts(parts, Body::from_stream(open.chain(later)))
            }
        },
    ));
    let (address, client, session, service) = setup(router).await;
    let mut terminal = Terminal::start(address, session.as_str());
    terminal.read("已订阅").await;
    client
        .archive_session(&session, &lifecycle("archive-during-disconnect", 0))
        .await
        .unwrap();
    disconnect.notify_one();
    terminal.read("已重新订阅").await;
    terminal.send("重连后归档快照应阻止提交");
    terminal.read("会话已归档").await;
    terminal.send("/restore");
    terminal.read("会话状态 Active (版本 2)").await;
    assert_eq!(streams.load(Ordering::SeqCst), 2);
    service.abort();
}

fn lifecycle(id: &str, version: i64) -> SessionLifecycleCommand {
    SessionLifecycleCommand {
        request_id: id.into(),
        idempotency_key: id.into(),
        state_version: version,
    }
}
