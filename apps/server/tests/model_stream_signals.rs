//! 真实模型流经本机服务转发 Token，持久游标从 SQLite 读取。

#[path = "model_stream_signals/capacity.rs"]
mod capacity;
#[cfg(feature = "container-tests")]
#[path = "model_stream_signals/container.rs"]
mod container;
#[path = "model_stream_signals/explicit_subscription.rs"]
mod explicit_subscription;
#[path = "model_stream_signals/model.rs"]
mod model;
#[path = "model_stream_signals/provider_metrics.rs"]
mod provider_metrics;
#[path = "model_stream_signals/turn_capacity.rs"]
mod turn_capacity;
#[path = "model_stream_signals/wire.rs"]
mod wire;

use codeagent_plugin_model_providers::LoopbackModelProvider;
use core_bootstrap::{LocalService, device_credentials::TokenScope};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, time::Duration};
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};
use wire::{Cursor, Sse, ws, ws_frame, ws_handshake};

const LAUNCHER: &str = "test-model-streaming-launcher";
const SESSION: &str = "model-stream";
const OTHER_SESSION: &str = "unrelated-stream";
const FOREIGN_SESSION: &str = "foreign-stream";
const DEADLINE: Duration = Duration::from_secs(8);

#[tokio::test]
async fn the_capacity_fixture_size_does_not_limit_live_event_connections() {
    let data = tempfile::tempdir().unwrap();
    let model = model::Model::start().await;
    let service = start_service(data.path(), model.address).await;
    let address = service.addr;
    let job = service.serve();
    create_session(address, SESSION).await;

    let connections = futures_util::future::join_all(
        (0..33).map(|_| Sse::open(address, SESSION, LAUNCHER, 0, None)),
    )
    .await;
    assert_eq!(connections.len(), 33);
    drop(connections);
    job.stop().await;
}

#[tokio::test]
async fn streaming_tokens_precede_durable_completion_and_reconnect_only_replays_facts() {
    let data = tempfile::tempdir().unwrap();
    seed_foreign_session(data.path());
    let mut model = model::Model::start().await;
    let service = start_service(data.path(), model.address).await;
    let credentials = service.local.device_credentials().unwrap();
    let local = issue_reader(&credentials, "owner-reader", "local-user");
    let foreign = issue_reader(&credentials, "foreign-reader", "foreign-user");
    let reader = local.expose_secret();
    let addr = service.addr;
    let job = service.serve();
    create_session(addr, SESSION).await;
    create_session(addr, OTHER_SESSION).await;

    // 单用户入口先拒绝其他主体。符合入口要求的设备也只能读自己的 Session。
    for (session, secret, status) in [
        (SESSION, foreign.expose_secret(), 401),
        (FOREIGN_SESSION, reader, 404),
    ] {
        assert_eq!(Sse::status(addr, session, secret).await, status);
        let Err(tokio_tungstenite::tungstenite::Error::Http(rejection)) =
            ws_handshake(addr, session, secret, 0).await
        else {
            panic!("{session} 越权升级到 WebSocket");
        };
        assert_eq!(rejection.status(), status);
    }

    let other_head = history(addr, OTHER_SESSION, reader).await.len() as u64;
    let mut other_sse = Sse::open(addr, OTHER_SESSION, reader, other_head, None).await;
    let mut other_ws = ws(addr, OTHER_SESSION, reader, other_head).await;
    let mut sse = Sse::open(addr, SESSION, reader, 0, None).await;
    let mut socket = ws(addr, SESSION, LAUNCHER, 0).await;
    let mut surviving_socket = ws(addr, SESSION, reader, 0).await;
    let turn = submit(addr).await;
    model.entered().await;
    let version = active_turn_version(data.path(), &turn);
    let prelude = history(addr, SESSION, reader).await;
    assert!(!prelude.is_empty());
    let prelude_head = prelude.last().unwrap()["sequence"].as_u64().unwrap();
    let mut sse_cursor = Cursor::new(SESSION, 0);
    let mut ws_cursor = Cursor::new(SESSION, 0);
    let mut surviving_cursor = Cursor::new(SESSION, 0);
    while sse_cursor.sequence < prelude_head {
        sse_cursor.observe(&sse.next().await);
    }
    while ws_cursor.sequence < prelude_head {
        ws_cursor.observe(&ws_frame(&mut socket).await);
    }
    while surviving_cursor.sequence < prelude_head {
        surviving_cursor.observe(&ws_frame(&mut surviving_socket).await);
    }

    model.token("第一段").await;
    sse.next()
        .await
        .assert_token(SESSION, &turn, "第一段", 1, 1, version);
    ws_frame(&mut socket)
        .await
        .assert_token(SESSION, &turn, "第一段", 1, 1, version);
    ws_frame(&mut surviving_socket)
        .await
        .assert_token(SESSION, &turn, "第一段", 1, 1, version);
    assert_eq!(history(addr, SESSION, reader).await, prelude);
    assert!(assistant_text(data.path(), &turn).is_none());

    drop(sse);
    drop(socket);
    let snap = wire::get_json(
        addr,
        &format!("/api/v1/sessions/{SESSION}/snapshot"),
        reader,
    )
    .await;
    let snapshot_sequence = snap["last_sequence"].as_u64().unwrap();
    assert!(snapshot_sequence <= prelude_head);
    assert!(!snap.to_string().contains("第一段"));
    // 周期快照可以追平提交头。这里显式使用较旧的 URL 游标，验证
    // Last-Event-ID 仍以客户端实际读完的位置续订，避免依赖后台调度时序。
    let stale_sequence = snapshot_sequence.min(sse_cursor.sequence.saturating_sub(1));
    assert!(stale_sequence < sse_cursor.sequence);
    let mut sse = Sse::open(
        addr,
        SESSION,
        reader,
        stale_sequence,
        Some(sse_cursor.sequence),
    )
    .await;
    let mut socket = ws(addr, SESSION, LAUNCHER, ws_cursor.sequence).await;
    model.token("第二段").await;
    sse.next()
        .await
        .assert_token(SESSION, &turn, "第二段", 1, 2, version);
    ws_frame(&mut socket)
        .await
        .assert_token(SESSION, &turn, "第二段", 1, 2, version);
    ws_frame(&mut surviving_socket)
        .await
        .assert_token(SESSION, &turn, "第二段", 2, 2, version);

    model.finish().await;
    let sse_completed = loop {
        let frame = sse.next().await;
        sse_cursor.observe(&frame);
        if frame.body["event_type"] == "TurnCompleted" {
            break frame.body;
        }
    };
    let ws_completed = loop {
        let frame = ws_frame(&mut socket).await;
        ws_cursor.observe(&frame);
        if frame.body["event_type"] == "TurnCompleted" {
            break frame.body;
        }
    };
    assert_eq!(sse_completed, ws_completed);
    let stored = history(addr, SESSION, reader).await;
    assert_eq!(&stored[..prelude.len()], prelude.as_slice());
    assert!(stored.iter().any(|event| event == &sse_completed));
    assert_eq!(
        assistant_text(data.path(), &turn).as_deref(),
        Some("第一段第二段")
    );
    let db = Connection::open(data.path().join("db/codeagent.sqlite")).unwrap();
    let usage: (u64, u64) = db
        .query_row(
            "SELECT json_extract(budget_snapshot_json, '$.usage.input_tokens'),
                json_extract(budget_snapshot_json, '$.usage.output_tokens')
         FROM turns WHERE turn_id=?1",
            [&turn],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(usage, (7, 3));
    let quiet = Duration::from_millis(700);
    let (other_http, other_socket) = tokio::join!(
        timeout(quiet, other_sse.next()),
        timeout(quiet, ws_frame(&mut other_ws))
    );
    assert!(
        other_http.is_err() && other_socket.is_err(),
        "同账号的另一 Session 不能收到这次 Token"
    );
    drop((sse, socket, surviving_socket, other_sse, other_ws));
    job.stop().await;
}

#[tokio::test]
async fn interrupted_model_stream_never_persists_partial_assistant_text_as_a_fact() {
    let data = tempfile::tempdir().unwrap();
    let mut model = model::Model::start().await;
    let service = start_service(data.path(), model.address).await;
    let addr = service.addr;
    let job = service.serve();
    create_session(addr, SESSION).await;
    let mut sse = Sse::open(addr, SESSION, LAUNCHER, 0, None).await;
    let turn = submit(addr).await;
    model.entered().await;
    let version = active_turn_version(data.path(), &turn);
    model.token("中断前预览").await;
    let mut cursor = Cursor::new(SESSION, 0);
    loop {
        let frame = sse.next().await;
        if frame.body["event_type"] == "Token" {
            frame.assert_token(SESSION, &turn, "中断前预览", 1, 1, version);
            break;
        }
        cursor.observe(&frame);
    }
    model.disconnect();
    loop {
        let frame = sse.next().await;
        cursor.observe(&frame);
        assert_ne!(frame.body["event_type"], "TurnCompleted");
        if frame.body["event_type"] == "TurnFailed" {
            break;
        }
    }
    let facts = history(addr, SESSION, LAUNCHER).await;
    assert!(
        !serde_json::to_string(&facts)
            .unwrap()
            .contains("中断前预览")
    );
    assert!(assistant_text(data.path(), &turn).is_none());
    drop(sse);
    job.stop().await;
}

struct PreparedService {
    local: LocalService,
    provider: LoopbackModelProvider,
    addr: SocketAddr,
}

struct RunningService {
    stop: oneshot::Sender<()>,
    job: JoinHandle<std::io::Result<()>>,
}

impl PreparedService {
    fn serve(self) -> RunningService {
        let gateway = self.local.artifact_gateway();
        let (stop, stopped) = oneshot::channel();
        let job = tokio::spawn(self.local.serve_with_loopback_model(
            self.provider,
            gateway,
            None,
            async {
                let _ = stopped.await;
            },
        ));
        RunningService { stop, job }
    }
}

impl RunningService {
    async fn stop(self) {
        self.stop.send(()).unwrap();
        timeout(DEADLINE, self.job).await.unwrap().unwrap().unwrap();
    }
}

async fn start_service(data: &Path, model: SocketAddr) -> PreparedService {
    let local = LocalService::open(data, "127.0.0.1:0".parse().unwrap(), LAUNCHER)
        .await
        .unwrap();
    let addr = local.local_addr().unwrap();
    let provider = LoopbackModelProvider::new(model, "test-stream", None)
        .unwrap()
        .with_streaming();
    PreparedService {
        local,
        provider,
        addr,
    }
}

fn issue_reader(
    credentials: &core_bootstrap::device_credentials::DeviceCredentials,
    device: &str,
    owner: &str,
) -> core_bootstrap::device_credentials::IssuedToken {
    credentials
        .register_device(device, owner, "fixture-registration")
        .unwrap();
    credentials
        .issue_token(device, &[TokenScope::Read], Duration::from_secs(60))
        .unwrap()
}

fn seed_foreign_session(data: &Path) {
    const AT: &str = "2026-11-22T00:00:00Z";
    std::fs::create_dir(data.join("db")).unwrap();
    let database = codeagent_plugin_session_management::storage::SqliteStore::open(
        data.join("db/codeagent.sqlite"),
    )
    .unwrap();
    database
        .create_workspace("foreign-space", "foreign-user", ".", "policy", AT)
        .unwrap();
    database
        .create_session(
            FOREIGN_SESSION,
            "foreign-space",
            "config",
            "2099-01-01T00:00:00Z",
            AT,
        )
        .unwrap();
}

async fn create_session(addr: SocketAddr, id: &str) {
    wire::post(
        addr,
        "/api/v1/sessions",
        LAUNCHER,
        json!({"session_id":id}),
        201,
    )
    .await;
}

async fn submit(addr: SocketAddr) -> String {
    wire::post(addr, &format!("/api/v1/sessions/{SESSION}/turns"), LAUNCHER,
        json!({"request_id":"submit-stream","idempotency_key":"submit-stream","input":"hello","client_capabilities":[]}), 202)
        .await["turn_id"].as_str().unwrap().to_owned()
}

async fn history(addr: SocketAddr, session: &str, token: &str) -> Vec<Value> {
    let response = wire::get_json(addr, &format!("/api/v1/sessions/{session}/events"), token).await;
    assert_eq!(response["has_more"], false);
    let events = response["events"].as_array().unwrap();
    let mut cursor = Cursor::new(session, 0);
    for event in events {
        cursor.observe_body(event);
    }
    events.clone()
}

fn assistant_text(data: &Path, turn: &str) -> Option<String> {
    use rusqlite::OptionalExtension;
    let db = Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    let text: Option<String> = db
        .query_row(
            "SELECT content_json FROM messages WHERE turn_id=?1 AND role='assistant'",
            [turn],
            |row| row.get(0),
        )
        .optional()
        .unwrap();
    text.map(|encoded| serde_json::from_str(&encoded).unwrap())
}

fn active_turn_version(data: &Path, turn: &str) -> u64 {
    let db = Connection::open(data.join("db/codeagent.sqlite")).unwrap();
    db.query_row(
        "SELECT state_version FROM turns WHERE turn_id=?1 AND state='Running'",
        [turn],
        |row| row.get(0),
    )
    .unwrap()
}
