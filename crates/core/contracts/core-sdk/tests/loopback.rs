//! 使用真实回环连接验证 SDK 和现有 Axum 路由之间的契约。

use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, EventMapping, Notification, NotificationScope, SseEventBusConfig,
    SseEventBusPlugin,
};
use codeagent_plugin_session_management::storage::{SqliteStore, set_fact_emitter};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_bootstrap::ServerState;
use core_contracts::sse_event::SessionFact;
use core_contracts::{CreateSession, EventCursor, ResumeTurn, SessionId, SubmitTurn, TurnState};
use core_sdk::{Client, ClientError, SubscriptionTransport};
use std::{
    net::SocketAddr,
    process::{Command, Output},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};

struct TestServer {
    address: SocketAddr,
    store: SqliteStore,
    state: ServerState,
    task: JoinHandle<()>,
    _runtime: Runtime,
    _emitter_lock: tokio::sync::OwnedMutexGuard<()>,
}

struct FixtureFact;

impl cordis_plugin_sdk::Event for FixtureFact {
    const NAME: &'static str = "test.sdk.session_fact";
    type Args = SessionFact;
    type Output = ();
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
        set_fact_emitter(Arc::new(|_| {}));
    }
}

impl TestServer {
    async fn start() -> Self {
        // The production fact emitter is process-wide; fixtures own it exclusively.
        static EMITTER_LOCK: std::sync::OnceLock<Arc<tokio::sync::Mutex<()>>> =
            std::sync::OnceLock::new();
        let emitter_lock = EMITTER_LOCK
            .get_or_init(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
            .lock_owned()
            .await;
        let store = SqliteStore::open_in_memory().unwrap();
        let mut state = ServerState::with_storage(store.clone());
        state.auth_token = Some("test-device-token".into());
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        let bus = context
            .spawn(
                PreparedPlugin::prepare(
                    SseEventBusPlugin,
                    SseEventBusConfig {
                        mappings: vec![
                            EventMapping::<FixtureFact>::new("sdk_fixture_fact", None, |fact| {
                                Some(Notification {
                                    event_type: "session.event",
                                    scope: NotificationScope::Session {
                                        session_id: fact.session_id.clone(),
                                        routing: fact.routing.clone(),
                                    },
                                    parent_session_id: fact.parent_session_id.clone(),
                                    payload: fact.payload.clone(),
                                })
                            })
                            .into(),
                        ],
                        options: EventBusOptions::default(),
                        source: Some(Arc::new(store.clone())),
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();
        bus.ready().await.unwrap();
        let emitter_context = context.clone();
        set_fact_emitter(Arc::new(move |fact| {
            emitter_context.emit::<FixtureFact>(fact.clone()).unwrap();
        }));
        state.bind_sse_event_bus(
            context
                .reflect()
                .get(cordis_plugin_sdk::ServiceVisibility::Published)
                .unwrap()
                .unwrap(),
        );
        let router = core_bootstrap::router(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            address,
            store,
            state,
            task,
            _runtime: runtime,
            _emitter_lock: emitter_lock,
        }
    }

    async fn create(&self, request_id: &str) -> (Client, SessionId) {
        let client = Client::connect(self.address, Some("test-device-token"))
            .await
            .unwrap();
        let session = client
            .create_session(&CreateSession {
                request_id: request_id.into(),
                idempotency_key: "create-key".into(),
                workspace_id: "workspace-local".into(),
                title: "回环测试".into(),
                config_profile: "config-default".into(),
            })
            .await
            .unwrap();
        (client, session.session_id.into())
    }
}

#[tokio::test]
async fn resume_turn_preserves_a_real_persisted_receipt_after_the_turn_changes() {
    let server = TestServer::start().await;
    let (client, session) = server.create("session-with-suspended-turn").await;
    let turn = client
        .submit_turn(&SubmitTurn::new(
            "start".into(),
            "start-key".into(),
            session.clone(),
            "input".into(),
        ))
        .await
        .unwrap();
    let turn_id = turn.turn_id.as_str().into();
    let suspended = server
        .state
        .persist_turn_state(&turn_id, turn.state_version, TurnState::Suspended)
        .unwrap();
    let command = ResumeTurn {
        request_id: "resume".into(),
        idempotency_key: "resume-key".into(),
        turn_id: turn_id.clone(),
        state_version: suspended.state_version,
    };
    let original = client.resume_turn(&command).await.unwrap();
    assert_eq!(original.turn_id, turn.turn_id);
    assert_eq!(original.state, "Running");
    assert_eq!(original.state_version, suspended.state_version + 2);
    let final_state = server
        .state
        .persist_turn_state(&turn_id, original.state_version, TurnState::Failed)
        .unwrap();
    assert!(final_state.state_version > original.state_version);
    let head = server.store.event_head(session.as_str()).unwrap();
    assert_eq!(client.resume_turn(&command).await.unwrap(), original);
    let changed = ResumeTurn {
        state_version: final_state.state_version,
        ..command
    };
    assert!(matches!(client.resume_turn(&changed).await,
        Err(ClientError::Api(problem)) if problem.status == 409));
    assert_eq!(server.store.event_head(session.as_str()).unwrap(), head);
}

#[tokio::test]
async fn reads_the_text_linked_by_a_real_completion_event() {
    let server = TestServer::start().await;
    let (client, session) = server.create("assistant-output").await;
    let turn = client
        .submit_turn(&SubmitTurn::new(
            "r".into(),
            "k".into(),
            session.clone(),
            "input".into(),
        ))
        .await
        .unwrap();
    server
        .state
        .finish_turn_with_output(
            &turn.turn_id.as_str().into(),
            turn.state_version,
            "答复\n下一行",
        )
        .unwrap();
    let page = client.read_events(&session, None, 10).await.unwrap();
    let event = page
        .events
        .iter()
        .find(|event| event.event_type == "TurnCompleted")
        .unwrap();
    let message_id = event.payload.as_ref().unwrap()["output_message_id"]
        .as_str()
        .unwrap();
    let message = client.get_message(&session, message_id).await.unwrap();
    assert_eq!(message.turn_id, turn.turn_id);
    assert_eq!(message.text, "答复\n下一行");
    assert!(!format!("{message:?}").contains("答复"));
    let output = cli(
        server.address,
        &["session", "message", session.as_str(), message_id],
    )
    .await;
    assert!(output.status.success(), "{:?}", output.stderr);
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["text"], "答复\n下一行");
}

#[tokio::test]
async fn writes_keep_the_supplied_idempotency_key_and_map_problem_details() {
    let server = TestServer::start().await;
    let (client, session) = server.create("with space/路径?").await;
    let mut command = SubmitTurn::new(
        "submit-request".into(),
        "submit-key".into(),
        session.clone(),
        "hello".into(),
    );
    let receipt = client.submit_turn(&command).await.unwrap();
    let repeated = client.submit_turn(&command).await.unwrap();
    assert_eq!(receipt.turn_id, repeated.turn_id);
    command.input = "different".into();
    let error = client.submit_turn(&command).await.unwrap_err();
    let ClientError::Api(problem) = error else {
        panic!("{error:?}")
    };
    assert_eq!(problem.status, 409);
    assert_eq!(problem.code, "conflict");
    assert_eq!(problem.request_id.as_deref(), Some("submit-request"));

    let anonymous = Client::connect(server.address, None).await.unwrap();
    let error = anonymous.get_snapshot(&session).await.unwrap_err();
    assert!(matches!(error, ClientError::Api(problem) if problem.status == 401));
}

#[tokio::test]
async fn http_and_both_live_transports_share_durable_event_identity() {
    let server = TestServer::start().await;
    let (client, session) = server.create("subscriptions").await;
    let before = client.get_snapshot(&session).await.unwrap();
    assert_eq!(before.last_sequence, 0);
    let cursor = EventCursor::new(session.clone(), before.last_sequence).unwrap();
    let mut sse = client
        .subscribe_events(&session, SubscriptionTransport::Sse, Some(&cursor))
        .await
        .unwrap()
        .subscription;
    let mut ws = client
        .subscribe_events(&session, SubscriptionTransport::WebSocket, Some(&cursor))
        .await
        .unwrap()
        .subscription;
    client
        .submit_turn(&SubmitTurn::new(
            "req".into(),
            "key".into(),
            session.clone(),
            "hello".into(),
        ))
        .await
        .unwrap();

    let sse_event = tokio::time::timeout(Duration::from_secs(4), sse.next_event())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let ws_event = tokio::time::timeout(Duration::from_secs(4), ws.next_event())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let page = client
        .read_events(&session, Some(&cursor), 1)
        .await
        .unwrap();
    assert_eq!(page.events[0], sse_event);
    assert_eq!(sse_event, ws_event);
    assert_eq!(sse_event.event_type, "TurnAccepted");
    assert_eq!(sse.cursor().sequence(), 1);
    assert_eq!(ws.cursor().sequence(), 1);
    assert!(
        client
            .read_events(&session, page.next_cursor.as_ref(), 1)
            .await
            .unwrap()
            .events
            .is_empty()
    );
}

#[tokio::test]
async fn sse_resume_rebases_on_the_bus_snapshot_and_delivers_later_events() {
    let server = TestServer::start().await;
    let (client, session) = server.create("resume").await;
    let future_cursor = EventCursor::new(session.clone(), 99).unwrap();
    client
        .submit_turn(&SubmitTurn::new(
            "before".into(),
            "before-key".into(),
            session.clone(),
            "before".into(),
        ))
        .await
        .unwrap();
    let before = client.read_events(&session, None, 10).await.unwrap();
    let last_sequence = before.next_cursor.unwrap().sequence();
    assert!(last_sequence > 0);
    let mut resumed = client
        .resume_events(&session, SubscriptionTransport::Sse, Some(&future_cursor))
        .await
        .unwrap();
    assert!(resumed.reset_projection);
    assert_eq!(resumed.snapshot.last_sequence, last_sequence);
    let boundary = resumed.subscription.cursor().clone();
    assert_eq!(boundary.sequence(), last_sequence);

    client
        .submit_turn(&SubmitTurn::new(
            "after".into(),
            "after-key".into(),
            session.clone(),
            "after".into(),
        ))
        .await
        .unwrap();
    let next_page = client
        .read_events(&session, Some(&boundary), 1)
        .await
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(4), resumed.subscription.next_event())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(event, next_page.events[0]);
}

#[tokio::test]
async fn rejects_non_loopback_before_contacting_remote_endpoint() {
    let address: SocketAddr = "192.0.2.24:9".parse().unwrap();
    assert!(matches!(
        Client::connect(address, None).await,
        Err(ClientError::NonLoopback)
    ));
}

async fn cli(address: SocketAddr, args: &[&str]) -> Output {
    let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(args)
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", "test-device-token")
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn command_line_client_creates_submits_and_reads_events_through_real_http() {
    let server = TestServer::start().await;
    let created = cli(
        server.address,
        &[
            "session",
            "create",
            "cli-request",
            "cli-key",
            "workspace-local",
            "CLI",
            "config-default",
        ],
    )
    .await;
    assert!(created.status.success(), "{:?}", created.stderr);
    let session: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    assert_eq!(session["session_id"], "session-cli-request");
    let submitted = cli(
        server.address,
        &[
            "turn",
            "submit",
            "session-cli-request",
            "turn-request",
            "turn-key",
            "hello",
        ],
    )
    .await;
    assert!(submitted.status.success(), "{:?}", submitted.stderr);
    let output = cli(
        server.address,
        &["session", "events", "session-cli-request"],
    )
    .await;
    assert!(output.status.success(), "{:?}", output.stderr);
    let mut events =
        serde_json::Deserializer::from_slice(&output.stdout).into_iter::<serde_json::Value>();
    assert_eq!(
        events.next().unwrap().unwrap()["event_type"],
        "TurnAccepted"
    );
}

#[tokio::test]
async fn invalid_cli_command_is_rejected_without_connecting() {
    let output = cli("127.0.0.1:0".parse().unwrap(), &["not-a-command"]).await;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid command"));
}
