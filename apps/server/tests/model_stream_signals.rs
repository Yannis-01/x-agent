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
        (0..33).map(|_| Sse::open(address, SESSION, LAUNCHER, None)),
    )
    .await;
    assert_eq!(connections.len(), 33);
    drop(connections);
    job.stop().await;
}

#[tokio::test]
async fn streaming_tokens_precede_durable_completion_and_reconnect_uses_snapshot() {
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
    let mut other_sse = Sse::open(addr, OTHER_SESSION, reader, None).await;
    let mut other_ws = ws(addr, OTHER_SESSION, reader, other_head).await;
    let mut sse = Sse::open(addr, SESSION, reader, None).await;
    let snapshot_path = format!("/api/v1/event/snapshot?session_id={SESSION}");
    let before_submit = wire::get_json(addr, &snapshot_path, reader).await;
    let previous_notification = before_submit["last_event_id"].as_str().unwrap();
    let mut socket = ws(addr, SESSION, LAUNCHER, 0).await;
    let mut surviving_socket = ws(addr, SESSION, reader, 0).await;
    let turn = submit(addr).await;
    model.entered().await;
    let version = active_turn_version(data.path(), &turn);
    let prelude = history(addr, SESSION, reader).await;
    assert!(!prelude.is_empty());
    let prelude_head = prelude.last().unwrap()["sequence"].as_u64().unwrap();
    let mut ws_cursor = Cursor::new(SESSION, 0);
    let mut surviving_cursor = Cursor::new(SESSION, 0);
    assert_bus_facts(&mut sse, &prelude).await;
    while ws_cursor.sequence < prelude_head {
        ws_cursor.observe(&ws_frame(&mut socket).await);
    }
    while surviving_cursor.sequence < prelude_head {
        surviving_cursor.observe(&ws_frame(&mut surviving_socket).await);
    }

    model.token("第一段").await;
    sse.next_for_session()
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
    let snap = wire::get_json(addr, &snapshot_path, reader).await;
    let sessions = snap["state"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["session_id"], SESSION);
    assert_eq!(sessions[0]["snapshot"]["last_sequence"], prelude_head);
    assert!(
        snap["last_event_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(!snap.to_string().contains("第一段"));
    // 即使带上旧诊断 ID，重连流也只消费后续通知，历史状态来自快照。
    let mut sse = Sse::open(addr, SESSION, reader, Some(previous_notification)).await;
    let mut socket = ws(addr, SESSION, LAUNCHER, ws_cursor.sequence).await;
    model.token("第二段").await;
    sse.next_for_session()
        .await
        .assert_token(SESSION, &turn, "第二段", 2, 2, version);
    ws_frame(&mut socket)
        .await
        .assert_token(SESSION, &turn, "第二段", 1, 2, version);
    ws_frame(&mut surviving_socket)
        .await
        .assert_token(SESSION, &turn, "第二段", 2, 2, version);

    model.finish().await;
    let sse_completed = loop {
        let frame = sse.next_for_session().await;
        if frame.event_type() == Some("TurnCompleted") {
            assert_eq!(frame.kind, "task.completed");
            break frame;
        }
        assert_ne!(frame.kind, "message.part.delta", "重连后不能重放旧 Token");
    };
    let ws_completed = loop {
        let frame = ws_frame(&mut socket).await;
        ws_cursor.observe(&frame);
        if frame.body["event_type"] == "TurnCompleted" {
            break frame.body;
        }
    };
    sse_completed.assert_fact(&ws_completed);
    let stored = history(addr, SESSION, reader).await;
    assert_eq!(&stored[..prelude.len()], prelude.as_slice());
    assert!(stored.iter().any(|event| event == &ws_completed));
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
    // 实例流仍可收到同目录的其他会话持久事实。只有订阅目标能收到实时 Token。
    loop {
        let fact = other_sse.next().await;
        assert_ne!(
            fact.kind, "message.part.delta",
            "另一会话不能收到这次 Token"
        );
        if fact.event_type() == Some("TurnCompleted") && fact.turn_id() == Some(turn.as_str()) {
            fact.assert_fact(&ws_completed);
            break;
        }
    }
    let quiet = Duration::from_millis(700);
    let (other_http, other_socket) = tokio::join!(
        timeout(quiet, async {
            loop {
                assert_ne!(other_sse.next().await.kind, "message.part.delta");
            }
        }),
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
    let mut sse = Sse::open(addr, SESSION, LAUNCHER, None).await;
    let turn = submit(addr).await;
    model.entered().await;
    let version = active_turn_version(data.path(), &turn);
    model.token("中断前预览").await;
    loop {
        let frame = sse.next_for_session().await;
        if frame.kind == "message.part.delta" {
            frame.assert_token(SESSION, &turn, "中断前预览", 1, 1, version);
            break;
        }
    }
    model.disconnect();
    let failed = loop {
        let frame = sse.next_for_session().await;
        assert_ne!(frame.event_type(), Some("TurnCompleted"));
        if frame.event_type() == Some("TurnFailed") {
            assert_eq!(frame.kind, "task.failed");
            break frame;
        }
    };
    let facts = history(addr, SESSION, LAUNCHER).await;
    let failure = facts
        .iter()
        .find(|event| event["event_type"] == "TurnFailed")
        .unwrap();
    failed.assert_fact(failure);
    assert!(
        !serde_json::to_string(&facts)
            .unwrap()
            .contains("中断前预览")
    );
    assert!(assistant_text(data.path(), &turn).is_none());
    drop(sse);
    job.stop().await;
}

async fn assert_bus_facts(sse: &mut Sse, facts: &[Value]) {
    let mut ids = Vec::with_capacity(facts.len());
    let mut pending: std::collections::BTreeMap<_, _> = facts
        .iter()
        .map(|fact| (fact["event_id"].as_str().unwrap(), fact))
        .collect();
    while !pending.is_empty() {
        let frame = sse.next_for_session().await;
        assert_ne!(frame.kind, "message.part.delta", "持久事实前不应读到 Token");
        let Some(source) = frame.properties()["eventID"].as_str() else {
            continue;
        };
        let fact = pending
            .remove(source)
            .expect("收到意外或重复的会话事实通知");
        frame.assert_fact(fact);
        let id = frame.notification_id().to_owned();
        assert!(!ids.contains(&id));
        ids.push(id);
    }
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
