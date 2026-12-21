use super::*;
use core_runtime_services::event_scopes::SessionVisibility;
use crate::tests::sse_bus_support as support;
use axum::{body::Body, http::Request};
use core_contracts::sse_event::EventAppendInput;
use serde_json::Value;
use tower::ServiceExt;

fn workspace(name: &str) -> String {
    std::env::temp_dir()
        .join(format!("sse-http-{name}"))
        .to_string_lossy()
        .into_owned()
}

fn query(workspace: &str) -> String {
    form_urlencoded::Serializer::new(String::new())
        .append_pair("workspace", workspace)
        .finish()
}

#[tokio::test]
async fn event_subscriptions_expose_connected_and_two_heartbeats_by_data_type() {
    use core_wire::events::server::{EventServerConnected, EventServerHeartbeat};
    use std::time::Duration;

    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let (_host, app) = support::router(state).await;
    for version in ["v1", "v2"] {
        let path = format!("/api/{version}/event?{}", query(&workspace(version)));
        let mut body = support::open(&app, &path, None, None).await;
        let (cursor, data) = support::next_event(&mut body, "server.connected").await;
        assert!(cursor.is_none());
        let connected: EventServerConnected = serde_json::from_value(data).unwrap();
        assert!(connected.properties["epoch"].is_string());
        assert!(connected.id.starts_with("evt_connected_"));
        for _ in 0..2 {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(15)).await;
            tokio::time::resume();
            let (cursor, data) = support::next_event(&mut body, "server.heartbeat").await;
            assert!(cursor.is_none());
            let heartbeat: EventServerHeartbeat = serde_json::from_value(data).unwrap();
            assert_eq!(heartbeat.properties.interval_ms, 15_000.0);
            assert!(heartbeat.id.starts_with("evt_heartbeat_"));
        }
    }
}

#[tokio::test]
async fn default_http_stream_keeps_legacy_frames_and_process_events_out_of_workspace() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let scopes = state.event_scopes().unwrap();
    let origin = workspace("legacy");
    let binding = scopes
        .0
        .bind_session("legacy-session", &origin, 1, SessionVisibility::Public)
        .unwrap();
    let (_host, app) = support::router(state).await;
    let mut instance = support::open(
        &app,
        &format!("/api/v2/event?{}", query(&origin)),
        None,
        None,
    )
    .await;
    let mut global = support::open(&app, "/api/v2/global/event", None, None).await;
    let (cursor, connected) = support::next_event(&mut instance, "server.connected").await;
    assert!(cursor.is_none());
    assert_eq!(connected["type"], "server.connected");
    assert!(connected["properties"]["epoch"].is_string());
    support::next_event(&mut global, "server.connected").await;
    // 模拟旧式无信封记录的写入：进程绑定的 origin.session 为 None，会话外层由
    // journal 读侧合成，进程事件不进工作区视图。
    scopes
        .0
        .process()
        .publish_input(
            "legacy-process".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new("server.reloaded", None, serde_json::json!({})),
        )
        .await
        .unwrap();
    let (cursor, process) = support::next_event(&mut global, "server.reloaded").await;
    assert!(cursor.is_none());
    assert!(process["directory"].is_null());
    assert!(process.get("workspace").is_none());
    binding
        .publish_input(
            "legacy-data".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new(
                "message.part.updated",
                binding.origin().session.clone(),
                serde_json::json!({"text": "hello"}),
            ),
        )
        .await
        .unwrap();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), instance.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = std::str::from_utf8(&frame).unwrap();
    assert!(text.contains("event: message.part.updated\n"), "{text}");
    assert!(!text.lines().any(|line| line.starts_with("id:")), "{text}");
    let (_, wrapped) = support::next_event(&mut global, "message.part.updated").await;
    assert!(wrapped["directory"].is_string());
    assert!(wrapped.get("workspace").is_none());
}

#[tokio::test]
async fn global_config_updates_reach_the_global_stream_and_every_workspace_view() {
    use codeagent_plugin_configuration_and_feature_flags::{
        SettingsPlugin, settings::SettingsPaths,
    };
    use codeagent_plugin_http_server::HttpServerPlugin;
    use configuration_and_feature_flags_contracts::services::SettingsProvider;
    use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
    use serde_json::json;

    let home = tempfile::tempdir().unwrap();
    let user_dir = home.path().join("config");
    std::fs::create_dir(&user_dir).unwrap();
    let mut state = ServerState::with_auth_token("launcher");
    let mut runtime = support::mount(&mut state).await;
    runtime
        .mount_service::<_, HttpServerService>(
            HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap()).unwrap(),
            (),
        )
        .await
        .unwrap();
    runtime
        .mount_service::<_, SettingsProvider>(
            SettingsPlugin,
            Some(SettingsPaths {
                home_dir: home.path().to_owned(),
                user_dir,
                additional_dir: None,
            }),
        )
        .await
        .unwrap();
    let journal = state.sse_event_bus().unwrap().journal();
    // The shared SSE fixture mounts the event reader and authenticates the stream.
    let (_host, events) = support::router(state).await;
    let app = runtime
        .context()
        .get::<HttpServerService>()
        .unwrap()
        .call(|http, _| http.0.clone().with_plugin_routes(axum::Router::new()))
        .unwrap();
    let mut global = support::open(
        &events,
        "/api/v2/global/event",
        None,
        Some("Bearer launcher"),
    )
    .await;
    support::next_event(&mut global, "server.connected").await;
    let before = journal.position();
    let patch = |verbose: Value| {
        app.clone().oneshot(
            Request::patch("/api/v2/global/config")
                .extension(RequestPrincipal::Launcher)
                .header("content-type", "application/json")
                .body(Body::from(json!({"verbose": verbose}).to_string()))
                .unwrap(),
        )
    };

    let response = patch(json!(true)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let receipt: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(receipt["verbose"], true);
    let (cursor, first) = support::next_event(&mut global, "global.config.updated").await;
    assert!(cursor.is_none());
    assert_eq!(first.get("directory"), Some(&Value::Null));
    assert_eq!(first["payload"]["type"], "global.config.updated");
    assert!(first["payload"]["id"].is_string());
    let properties = &first["payload"]["properties"];
    assert_eq!(properties["info"], receipt);
    assert_eq!(properties["patch"], json!({"verbose": true}));

    // 以外部改动产生的下一条事件验证同值和拒绝的写入没有触发通知，避免依赖固定等待时间。
    assert_eq!(patch(json!(true)).await.unwrap().status(), StatusCode::OK);
    assert!(
        patch(json!("invalid"))
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    let path = home.path().join(".cac.json");
    let mut disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(disk["verbose"], true);
    disk["verbose"] = json!(false);
    std::fs::write(path, disk.to_string()).unwrap();
    let (_, second) = support::next_event(&mut global, "global.config.updated").await;
    let properties = &second["payload"]["properties"];
    assert_eq!(properties["info"]["verbose"], false);
    assert_eq!(properties["patch"], json!({"verbose": false}));
    assert_ne!(first["payload"]["id"], second["payload"]["id"]);

    let key = normalize_workspace(&workspace("config")).unwrap();
    let count = |view| {
        journal
            .read(&view, before, 64)
            .unwrap()
            .records
            .into_iter()
            .filter(|record| record.public_event().unwrap().r#type == "global.config.updated")
            .count()
    };
    assert_eq!(count(EventView::global(None)), 2);

    // Fits the HTTP request limit, but the journal cannot store two copies of this value.
    let large = "a".repeat(1024 * 1024);
    let response = app
        .clone()
        .oneshot(
            Request::patch("/api/v1/global/config")
                .extension(RequestPrincipal::Launcher)
                .header("content-type", "application/json")
                .body(Body::from(json!({"theme": &large}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, refresh) = support::next_event(&mut global, "global.config.updated").await;
    assert_eq!(
        refresh["payload"]["properties"],
        json!({"info":{},"patch":{}})
    );
    let read = app
        .clone()
        .oneshot(
            Request::get("/api/v2/global/config")
                .extension(RequestPrincipal::Launcher)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let snapshot: Value = serde_json::from_slice(
        &axum::body::to_bytes(read.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(snapshot["theme"].as_str().map(str::len), Some(large.len()));
    // 统一信封路径（全局发）：全局流一条；带发布方信封的进程级记录落
    // `global_delivery`，每个工作区视图（含按工作区过滤的全局视图）也各见一份。
    assert_eq!(count(EventView::global(None)), 3);
    assert_eq!(count(EventView::global(Some(key.clone()))), 3);
    assert_eq!(count(EventView::workspace(key)), 3);
    drop(global);
    runtime.shutdown().await.unwrap();
}

/// SSE 夹具未启动完整 Agent Runtime，单独挂载生产插件的公开事件映射。
struct RuntimeEventMappings;

impl cordis_rs::Plugin for RuntimeEventMappings {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    /// 使用独立名称，避免与业务插件冲突。
    fn name(&self) -> &str {
        "test.runtime-event-mappings"
    }

    /// 仅使用生产映射，无需额外配置。
    fn prepare(&self, (): ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }

    /// 要求总线已提供公开事件注册服务。
    fn inject(&self, _: &()) -> cordis_rs::InjectSpec {
        cordis_rs::InjectSpec::none()
            .require::<core_runtime_services::public_events::PublicEventMappingService>()
    }

    /// 按 Agent Runtime 的激活方式订阅领域事件。
    async fn apply(&self, ctx: cordis_rs::PluginRunContext, _: &()) -> std::io::Result<()> {
        use core_runtime_services::public_events::PublicEventMappingService;

        ctx.service_snapshot::<PublicEventMappingService>()
            .map_err(std::io::Error::other)?
            .register(&ctx, codeagent_plugin_agent_runtime::plugin::public_event_mappings())
    }
}

/// 验证模型分片和完整内容块经过公开映射后到达工作区流。
#[tokio::test]
async fn typed_model_chunks_reach_the_workspace_stream_without_business_publish_calls() {
    use agent_runtime_contracts::execution_and_scheduling::RunId;
    use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
    use cordis_plugin_sdk::Event as _;
    use core_contracts::{SessionId, TurnId};

    let mut state = ServerState::default();
    let runtime = support::mount(&mut state).await;
    let mappings = runtime.context().plugin(RuntimeEventMappings, ()).await.unwrap();
    mappings.ready().await.unwrap();
    let scopes = state.event_scopes().unwrap();
    let origin = workspace("typed");
    scopes
        .0
        .bind_session("typed-session", &origin, 1, SessionVisibility::Public)
        .unwrap();
    let (_host, app) = support::router(state).await;
    let mut instance = support::open(
        &app,
        &format!("/api/v2/event?{}", query(&origin)),
        None,
        None,
    )
    .await;
    support::next_event(&mut instance, "server.connected").await;
    // 业务侧只发布类型化领域事件；落盘由总线接收侧监听完成。
    runtime
        .context()
        .emit::<ev::LlmChunkReceivedEvent>(
            ev::EventEnvelope::new(
                "00000000-0000-7000-8000-0000000000aa",
                ev::LlmChunkReceivedEvent::NAME,
                "2026-12-14T00:00:00.000Z",
                ev::LlmChunkReceived {
                    session_id: SessionId::from("typed-session"),
                    run_id: RunId::new("r"),
                    turn_id: TurnId::from("t"),
                    message_id: "msg-1".into(),
                    part_id: "prt_0".into(),
                    field: ev::LlmChunkField::Text,
                    chunk: "你".into(),
                    display_delta: None,
                },
            )
            .with_visibility(ev::LlmChunkReceivedEvent::VISIBILITY)
            .with_session_id("typed-session")
            .with_source(ev::SOURCE),
        )
        .unwrap();
    let (_, delta) = support::next_event(&mut instance, "message.part.delta").await;
    assert_eq!(delta["properties"]["delta"], "你");
    assert_eq!(delta["properties"]["sessionID"], "typed-session");
    assert_eq!(delta["properties"]["messageID"], "msg-1");
    assert_eq!(delta["properties"]["field"], "text");
    // 内容块：同一个会话的公开块事件也由接收侧落盘。
    runtime
        .context()
        .emit::<ev::LlmBlockReceivedEvent>(
            ev::EventEnvelope::new(
                "00000000-0000-7000-8000-0000000000ab",
                ev::LlmBlockReceivedEvent::NAME,
                "2026-12-14T00:00:00.001Z",
                ev::LlmBlockReceived {
                    session_id: SessionId::from("typed-session"),
                    run_id: RunId::new("r"),
                    turn_id: TurnId::from("t"),
                    block: ev::LlmBlock {
                        message_id: "msg-1".into(),
                        part_id: "prt_0".into(),
                        started_at_ms: 1,
                        ended_at_ms: Some(2),
                        content: ev::LlmBlockContent::Text {
                            text: "你好".into(),
                        },
                    },
                },
            )
            .with_visibility(ev::LlmBlockReceivedEvent::VISIBILITY)
            .with_session_id("typed-session")
            .with_source(ev::SOURCE),
        )
        .unwrap();
    let (_, part) = support::next_event(&mut instance, "message.part.updated").await;
    assert_eq!(part["properties"]["part"]["text"], "你好");
    assert_eq!(part["properties"]["sessionID"], "typed-session");
}

#[tokio::test]
async fn request_headers_do_not_switch_the_server_output_format() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let (_host, app) = support::router(state).await;
    for protocol in ["journal-v1", "unknown"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v2/event?{}", query(&workspace("protocol"))))
                    .header("x-codeagent-sse-protocol", protocol)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        let (cursor, connected) = support::next_event(&mut body, "server.connected").await;
        assert!(cursor.is_none());
        assert_eq!(connected["type"], "server.connected");
        assert!(connected["properties"]["epoch"].is_string());
    }
}

#[tokio::test]
async fn device_read_cannot_open_global_stream_and_revocation_closes_workspace_stream() {
    use crate::device_credentials::{TokenScope, create_credentials};
    use futures_util::StreamExt;
    let store =
        codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap();
    let devices = create_credentials(store).unwrap();
    devices
        .register_device("sse-reader", "local-user", "fixture")
        .unwrap();
    let token = devices
        .issue_token(
            "sse-reader",
            &[TokenScope::Read],
            std::time::Duration::from_secs(60),
        )
        .unwrap();
    let bearer = format!("Bearer {}", token.expose_secret());
    let mut state = ServerState::default();
    state.auth_token = Some("launcher".into());
    state.devices = Some(devices.clone());
    let _runtime = support::mount(&mut state).await;
    let bus = state.sse_event_bus().unwrap();
    let (_host, app) = support::router(state).await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v2/global/event")
                .header("authorization", &bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let mut body = support::open(
        &app,
        &format!("/api/v2/event?{}", query(&workspace("auth"))),
        None,
        Some(&bearer),
    )
    .await;
    support::next_event(&mut body, "server.connected").await;
    assert_eq!(bus.observation().active_streams, 1);
    assert!(devices.revoke_token(&token.token_id).unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while body.next().await.is_some() {}
    })
    .await
    .unwrap();
    drop(body);
    assert_eq!(bus.observation().active_streams, 0);
}

#[tokio::test]
async fn connection_limit_rejects_new_stream_and_releases_capacity() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let bus = state.sse_event_bus().unwrap();
    let mut registrations: Vec<_> = (0..64)
        .map(|_| bus.stream_registration().unwrap())
        .collect();
    let (_host, app) = support::router(state).await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v2/event?{}", query(&workspace("limit"))))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    registrations.pop();
    let body = support::open(
        &app,
        &format!("/api/v2/event?{}", query(&workspace("limit"))),
        None,
        None,
    )
    .await;
    assert_eq!(bus.observation().active_streams, 64);
    drop(body);
    drop(registrations);
    assert_eq!(bus.observation().active_streams, 0);
}

#[tokio::test]
async fn endpoints_reject_ambiguous_routing_and_missing_workspace() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let (_host, app) = support::router(state).await;
    for path in [
        "/api/v2/event",
        "/api/v1/event?directory=relative",
        "/api/v1/event?workspace=C:/work&directory=C:/work",
        "/api/v2/event?workspace=C:/work&directory=C:/other",
        "/api/v2/event?directory=C:/work&session_id=old",
        "/api/v2/global/event?directory=C:/work",
        "/api/v2/event?workspace=relative",
        "/api/v2/global/event?session_id=old",
    ] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
    }
}

#[tokio::test]
async fn explicit_replay_keeps_the_fixed_server_format_and_validates_cursor_views() {
    let mut state = ServerState::default();
    let _runtime = support::mount(&mut state).await;
    let bus = state.sse_event_bus().unwrap();
    let scopes = state.event_scopes().unwrap();
    let origin = workspace("one");
    let binding = scopes
        .0
        .bind_session("native-session", &origin, 1, SessionVisibility::Public)
        .unwrap();
    let other = scopes
        .0
        .bind_session("other-session", &workspace("two"), 1, SessionVisibility::Public)
        .unwrap();
    let key = core_runtime_services::event_scopes::normalize_workspace(&origin).unwrap();
    let journal = bus.journal();
    let instance_cursor = journal.cursor(&EventView::workspace(key.clone()), 0);
    let global_cursor = journal.cursor(&EventView::global(None), 0);
    let mut first_position = 0;
    for (index, binding) in [(1, &binding), (2, &other), (3, &binding)] {
        binding
            .publish_input(
                format!("delta-{index}"),
                time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
                EventAppendInput::new(
                    "message.part.updated",
                    binding.origin().session.clone(),
                    serde_json::json!({"text": index.to_string()}),
                ),
            )
            .await
            .unwrap();
        if index == 1 {
            first_position = journal.position();
        }
    }
    let (_host, app) = support::router(state).await;
    let mut instance = support::open(
        &app,
        &format!("/api/v2/event?{}", query(&origin)),
        Some(&instance_cursor),
        None,
    )
    .await;
    let mut global = support::open(&app, "/api/v2/global/event", Some(&global_cursor), None).await;
    support::next_event(&mut instance, "server.connected").await;
    support::next_event(&mut global, "server.connected").await;
    let (instance_position, first) =
        support::next_event(&mut instance, "message.part.updated").await;
    let (global_position, wrapped) = support::next_event(&mut global, "message.part.updated").await;
    assert_eq!(wrapped["directory"], key);
    assert!(wrapped.get("workspace").is_none());
    assert_eq!(wrapped["payload"], first);
    assert!(instance_position.is_none());
    assert!(global_position.is_none());
    assert!(first["id"].is_string());
    assert_eq!(first["properties"]["sessionID"], "native-session");
    for version in ["v1", "v2"] {
        let alias = form_urlencoded::Serializer::new(String::new())
            .append_pair("directory", &origin)
            .finish();
        let mut alias_stream = support::open(
            &app,
            &format!("/api/{version}/event?{alias}"),
            Some(&instance_cursor),
            None,
        )
        .await;
        let (_, connected) = support::next_event(&mut alias_stream, "server.connected").await;
        assert_eq!(connected["type"], "server.connected");
        assert!(connected["properties"]["epoch"].is_string());
        let (alias_position, alias_event) =
            support::next_event(&mut alias_stream, "message.part.updated").await;
        assert_eq!(alias_event, first);
        assert_eq!(alias_position, instance_position);
    }
    let (_, last) = support::next_event(&mut instance, "message.part.updated").await;
    assert_eq!(last["properties"]["text"], "3");
    for expected in ["2", "3"] {
        let (_, event) = support::next_event(&mut global, "message.part.updated").await;
        assert_eq!(event["payload"]["properties"]["text"], expected);
    }
    drop(instance);
    // Legacy frames carry no SSE ID. An explicit position can still resume the
    // workspace view, and the header takes precedence over the old URL cursor.
    let resume = journal.cursor(&EventView::workspace(key), first_position);
    let url = format!("/api/v2/event?{}&cursor={instance_cursor}", query(&origin));
    let mut reconnected = support::open(&app, &url, Some(&resume), None).await;
    support::next_event(&mut reconnected, "server.connected").await;
    let (id, resumed) = support::next_event(&mut reconnected, "message.part.updated").await;
    assert!(id.is_none());
    assert_eq!(resumed, last);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v2/event?{}", query(&origin)))
                .header("last-event-id", global_cursor)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let problem: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(problem["code"], "event_cursor_mismatch");
}
