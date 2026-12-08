//! 通过真实回环 HTTP 核对目录、会话选择和每次出站模型请求。

use agent_runtime_contracts::{
    execution_and_scheduling::{
        AgentId, AgentOptions, ModelRef as RunModelRef, Prompt, RunAgentRequest, RunDisposition,
        ToolPolicy,
    },
    services::execution_and_scheduling::AgentRuntimeService,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, header},
    routing::post,
};
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use context_management_contracts::session::service::SessionService;
use cordis_rs::{InjectSpec, Plugin, PluginRunContext, Service, ServiceRef};
use core_bootstrap::LocalService;
use core_contracts::{CallContext, ModelRef, SessionId};
use core_runtime_services::llm::{LlmRuntimeService, SessionModelFallback};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
    marker::PhantomData,
    net::SocketAddr,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Notify, mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

const AUTH: &str = "local-model-catalog-test";
const SESSION: &str = "/api/v1/sessions/catalog-session";
const TURNS: &str = "/api/v1/sessions/catalog-session/turns";
const DEFAULT_MODEL: &str = "/api/v1/preferences/default-model";
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct Upstream {
    requests: mpsc::UnboundedSender<(String, String, String)>,
    resume: Arc<Notify>,
}

async fn complete(
    State(upstream): State<Upstream>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Json<Value> {
    let input = request["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    let model = request["model"].as_str().unwrap();
    let bearer = headers[header::AUTHORIZATION].to_str().unwrap();
    upstream
        .requests
        .send((input.into(), model.into(), bearer.into()))
        .unwrap();
    if input == "hold-first" {
        upstream.resume.notified().await;
    }
    Json(json!({
        "choices": [{"message": {"role": "assistant", "content": "ack"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    }))
}

struct ServiceProbe<S>(PhantomData<fn() -> S>);

impl<S: Service> Plugin for ServiceProbe<S> {
    type Config = mpsc::UnboundedSender<ServiceRef<S>>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test-service-probe"
    }

    fn prepare(&self, sender: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(sender)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<S>()
    }

    async fn apply(&self, context: PluginRunContext, sender: &Self::Input) -> io::Result<()> {
        sender
            .send(context.get::<S>().map_err(io::Error::other)?)
            .map_err(io::Error::other)
    }
}

#[tokio::test]
async fn transcript_session_switch_is_used_by_prepare_call_without_model() {
    const ID: &str = "00000000-0000-4000-8000-000000000012";
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (publish, mut receive) = mpsc::unbounded_channel();
    service
        .mount_plugin(
            "test-model-probe".into(),
            ServiceProbe::<LlmRuntimeService>(PhantomData),
            publish,
        )
        .await
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let gateway = service.artifact_gateway();
    let server = tokio::spawn(service.serve_with_model_catalog(
        catalog_config(listener.local_addr().unwrap()),
        gateway,
        async {
            let _ = stopped.await;
        },
    ));

    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({"sessionId": ID})),
    )
    .await;
    assert_eq!(status, 200, "{created}");

    let detail_path = format!("/api/v2/session/{ID}");
    let (status, before_detail) = request(address, "GET", &detail_path, None).await;
    assert_eq!(status, 200, "{before_detail}");
    assert!(before_detail.get("model").is_none());

    let path = format!("/api/v1/sessions/{ID}/model");
    let (status, before) = request(address, "GET", &path, None).await;
    assert_eq!(status, 200, "{before}");
    assert_eq!(
        before["model_selection"],
        json!({"provider_id":"first","model_id":"model-a"})
    );

    let target = json!({"provider_id":"second","model_id":"model-b"});
    let (status, selected) = request(
        address,
        "PUT",
        &path,
        Some(json!({"selection":{"kind":"fixed","model":target}})),
    )
    .await;
    assert_eq!(status, 200, "{selected}");
    assert_eq!(selected["model_selection"], target);
    let (status, after) = request(address, "GET", &path, None).await;
    assert_eq!(status, 200, "{after}");
    assert_eq!(after, selected);

    let (status, detail) = request(address, "GET", &detail_path, None).await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(
        detail["model"],
        json!({"providerID":"second","id":"model-b"})
    );

    let main_database = directory.path().join("db").join("codeagent.sqlite");
    let db = rusqlite::Connection::open_with_flags(
        &main_database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let stored: (String, String, Option<String>) = db
        .query_row(
            "SELECT provider_id, model_id, model_name FROM transcript_session_model_selections
             WHERE session_id = ?1",
            [ID],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(stored, ("second".into(), "model-b".into(), None));
    let session_rows: i64 = db
        .query_row(
            "SELECT count(*) FROM sessions WHERE session_id = ?1",
            [ID],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(session_rows, 0);
    drop(db);

    let probe = timeout(DEADLINE, receive.recv()).await.unwrap().unwrap();
    let prepared_model = probe
        .call_async(|service, _| async move {
            let mut context = CallContext::new(
                "probe-request".into(),
                "probe-trace".into(),
                Instant::now() + DEADLINE,
                "test-model-probe".into(),
            );
            context.session_id = Some(ID.into());
            let api = service.bind(context.clone(), None).unwrap();
            SessionModelFallback::Initial
                .scope(&context, api.prepare_call(None, None))
                .await
                .unwrap()
                .model_info
                .model
        })
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(prepared_model).unwrap(), target);

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn native_prompt_persists_selection_and_binds_queued_and_restored_models() {
    const ID: &str = "00000000-0000-4000-8000-000000000013";
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_address = listener.local_addr().unwrap();
    let (requests, mut received) = mpsc::unbounded_channel();
    let resume = Arc::new(Notify::new());
    let upstream = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(Upstream {
            requests,
            resume: resume.clone(),
        });
    let upstream = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let mut service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let (publish, mut runtime) = mpsc::unbounded_channel();
    service
        .mount_plugin(
            "test-agent-runtime-probe".into(),
            ServiceProbe::<AgentRuntimeService>(PhantomData),
            publish,
        )
        .await
        .unwrap();
    let (address, stop, server) = serve_catalog(service, catalog_config(upstream_address));
    let (status, created) = request(
        address,
        "POST",
        "/api/v2/session",
        Some(json!({"sessionId": ID})),
    )
    .await;
    assert_eq!(status, 200, "{created}");

    let prompt_path = format!("/api/v2/session/{ID}/prompt_async");
    let selection_path = format!("/api/v1/sessions/{ID}/model");
    let first = json!({"providerID": "first", "modelID": "model-a"});
    let second = json!({"providerID": "second", "modelID": "model-b"});
    let (status, receipt) = request(
        address,
        "POST",
        &prompt_path,
        Some(json!({
            "parts": [{"type": "text", "text": "hold-first"}],
            "allowed_tools": [],
            "model": first,
        })),
    )
    .await;
    assert_eq!(status, 202, "{receipt}");
    expect_request(&mut received, "hold-first", "model-a", "key-a").await;

    let runtime = timeout(DEADLINE, runtime.recv()).await.unwrap().unwrap();
    let ordinary = runtime
        .call_async(|service, _| async move {
            let mut options = AgentOptions::new(AgentId::new(ID.to_owned()), "main");
            options.model = Some(RunModelRef::new("first", "model-a"));
            options.tool_policy = Some(ToolPolicy {
                allow: Some(vec![]),
                deny: vec![],
            });
            let mut request = RunAgentRequest::new(
                SessionId::from(ID),
                Prompt::text("ordinary-with-a"),
                options,
            );
            request.steer = Some(false);
            service.api.run_agent(request).await
        })
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ordinary.disposition,
        RunDisposition::Queued { .. }
    ));

    let (status, receipt) = request(
        address,
        "POST",
        &prompt_path,
        Some(json!({
            "parts": [{"type": "text", "text": "queued-with-a"}],
            "allowed_tools": [],
        })),
    )
    .await;
    assert_eq!(status, 202, "{receipt}");
    assert_eq!(receipt["status"], "queued");
    let (status, receipt) = request(
        address,
        "POST",
        &prompt_path,
        Some(json!({
            "parts": [{"type": "text", "text": "switch-to-b"}],
            "allowed_tools": [],
            "model": second,
        })),
    )
    .await;
    assert_eq!(status, 202, "{receipt}");
    assert_eq!(receipt["status"], "queued");

    let (status, rejected) = request(
        address,
        "POST",
        &prompt_path,
        Some(json!({
            "parts": [{"type": "text", "text": "reject"}],
            "allowed_tools": [],
            "model": first,
            "agent": "different-instance-options"
        })),
    )
    .await;
    assert_eq!(status, 409, "{rejected}");
    let (status, selection) = request(address, "GET", &selection_path, None).await;
    assert_eq!(status, 200, "{selection}");
    assert_eq!(
        selection["model_selection"],
        json!({"provider_id": "second", "model_id": "model-b"})
    );

    resume.notify_one();
    expect_request(&mut received, "ordinary-with-a", "model-a", "key-a").await;
    expect_request(&mut received, "queued-with-a", "model-a", "key-a").await;
    expect_request(&mut received, "switch-to-b", "model-b", "key-b").await;
    timeout(DEADLINE, async {
        loop {
            let (status, sessions) = request(address, "GET", "/api/v2/session/status", None).await;
            assert_eq!(status, 200, "{sessions}");
            if sessions[ID]["type"] == "idle" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let (address, stop, server) = start(directory.path(), upstream_address).await;
    let (status, restored) = request(address, "GET", &selection_path, None).await;
    assert_eq!(status, 200, "{restored}");
    assert_eq!(restored, selection);
    let detail_path = format!("/api/v2/session/{ID}");
    let (status, detail) = request(address, "GET", &detail_path, None).await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(
        detail["model"],
        json!({"providerID":"second","id":"model-b"})
    );
    let (status, receipt) = request(
        address,
        "POST",
        &prompt_path,
        Some(json!({
            "parts": [{"type": "text", "text": "restored-with-b"}],
            "allowed_tools": [],
        })),
    )
    .await;
    assert_eq!(status, 202, "{receipt}");
    expect_request(&mut received, "restored-with-b", "model-b", "key-b").await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let mut config = catalog_config(upstream_address);
    config.providers.retain(|provider| provider.id == "first");
    let service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let (address, stop, server) = serve_catalog(service, config);
    let (status, receipt) = request(
        address,
        "POST",
        &prompt_path,
        Some(json!({
            "parts": [{"type": "text", "text": "fallback-from-retired-b"}],
            "allowed_tools": [],
        })),
    )
    .await;
    assert_eq!(status, 202, "{receipt}");
    expect_request(&mut received, "fallback-from-retired-b", "model-a", "key-a").await;
    let (status, rejected) = request(
        address,
        "POST",
        &prompt_path,
        Some(json!({
            "parts": [{"type": "text", "text": "reject-retired-b"}],
            "allowed_tools": [],
            "model": second,
        })),
    )
    .await;
    assert_eq!(status, 400, "{rejected}");
    let db = rusqlite::Connection::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    let stored: String = db
        .query_row(
            "SELECT model_id FROM transcript_session_model_selections WHERE session_id = ?1",
            [ID],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, "model-b");
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

#[tokio::test]
async fn bearer_catalog_reports_default_before_first_prompt() {
    let directory = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (address, stop, server) = start(directory.path(), upstream.local_addr().unwrap()).await;
    let (status, catalog) = request(address, "GET", "/api/v2/config/providers", None).await;
    assert_eq!(status, 200, "{catalog}");
    assert_eq!(
        catalog["default"],
        json!({"default":"first", "first":"model-a", "second":"model-b"})
    );
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn bearer_catalog_uses_the_current_directory_of_an_open_session() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project-a");
    let moved_project = directory.path().join("project-b");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(&moved_project).unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut service = LocalService::open(directory.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (publish, mut receive) = mpsc::unbounded_channel();
    service
        .mount_plugin(
            "test-session-probe".into(),
            ServiceProbe::<SessionService>(PhantomData),
            publish,
        )
        .await
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let gateway = service.artifact_gateway();
    let server = tokio::spawn(service.serve_with_model_catalog(
        catalog_config(upstream.local_addr().unwrap()),
        gateway,
        async {
            let _ = stopped.await;
        },
    ));
    let encode = |path: &Path| -> String {
        path.to_str()
            .unwrap()
            .bytes()
            .map(|byte| format!("%{byte:02X}"))
            .collect()
    };
    let query = encode(&project);
    let path = format!("/api/v2/config/providers?directory={query}");
    let (status, response) = request(address, "GET", &path, None).await;
    assert_eq!(status, 404, "{response}");

    let (status, session) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={query}"),
        Some(json!({"title":"Transcript catalog fixture"})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let session_id = session["id"].as_str().unwrap();
    let (status, _) = request(
        address,
        "GET",
        &format!("/api/v2/session/{session_id}"),
        None,
    )
    .await;
    assert_eq!(status, 200);

    let (status, global) = request(address, "GET", "/api/v2/config/providers", None).await;
    assert_eq!(status, 200, "{global}");
    let (status, catalog) = request(address, "GET", &path, None).await;
    assert_eq!(status, 200, "{catalog}");
    assert_eq!(catalog, global);

    let moved_path = format!(
        "/api/v2/config/providers?directory={}",
        encode(&moved_project)
    );
    assert_eq!(request(address, "GET", &moved_path, None).await.0, 404);
    let sessions = timeout(DEADLINE, receive.recv()).await.unwrap().unwrap();
    sessions
        .call(|service, _| {
            service
                .api
                .change_cwd(&SessionId::from(session_id), moved_project)
        })
        .unwrap()
        .unwrap();
    let (status, catalog) = request(address, "GET", &moved_path, None).await;
    assert_eq!(status, 200, "{catalog}");
    assert_eq!(catalog, global);
    assert_eq!(request(address, "GET", &path, None).await.0, 404);

    for rejected in [
        format!("{path}&workspace=missing"),
        format!("/api/v1/models?directory={query}"),
    ] {
        let (status, response) = request(address, "GET", &rejected, None).await;
        assert_eq!(status, 404, "{response}");
    }
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn session_switch_reaches_new_provider_without_rebinding_queued_turns() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_address = listener.local_addr().unwrap();
    let (requests, mut received) = mpsc::unbounded_channel();
    let resume = Arc::new(Notify::new());
    let router = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(Upstream {
            requests,
            resume: resume.clone(),
        });
    let upstream = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (address, stop, server) = start(directory.path(), upstream_address).await;

    let (status, _) = request(
        address,
        "POST",
        "/api/v1/sessions",
        Some(json!({"session_id":"catalog-session"})),
    )
    .await;
    assert_eq!(status, 201);
    submit(address, "hold-first").await;
    expect_request(&mut received, "hold-first", "model-a", "key-a").await;
    submit(address, "queued-before-switch").await;

    let target = json!({"provider_id":"second", "model_id":"model-b"});
    let (status, selected) = request(
        address,
        "PUT",
        &format!("{SESSION}/model"),
        Some(json!({"selection":{"kind":"fixed", "model": target}})),
    )
    .await;
    assert_eq!(status, 200, "{selected}");
    assert_eq!(selected["model_selection"], target);
    let (status, preference) = request(address, "GET", DEFAULT_MODEL, None).await;
    assert_eq!(status, 200, "{preference}");
    assert_eq!(preference["model"], Value::Null);
    assert_selection(address, &target).await;
    let last = submit(address, "after-switch").await;
    resume.notify_one();
    expect_request(&mut received, "queued-before-switch", "model-a", "key-a").await;
    expect_request(&mut received, "after-switch", "model-b", "key-b").await;
    wait_completed(address, &last).await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let (address, stop, server) = start(directory.path(), upstream_address).await;
    assert_selection(address, &target).await;
    let resumed = submit(address, "after-restart").await;
    expect_request(&mut received, "after-restart", "model-b", "key-b").await;
    wait_completed(address, &resumed).await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

#[tokio::test]
async fn personal_preference_only_initializes_new_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (address, stop, server) = start(directory.path(), upstream.local_addr().unwrap()).await;
    let first = json!({"provider_id":"first", "model_id":"model-a"});
    let second = json!({"provider_id":"second", "model_id":"model-b"});
    let before = json!({"session_id":"before-preference"});
    create_session(address, &before, &first).await;

    let (status, preference) = request(
        address,
        "PUT",
        DEFAULT_MODEL,
        Some(json!({"model": second})),
    )
    .await;
    assert_eq!(status, 200, "{preference}");
    assert_eq!(
        preference,
        json!({"model": second, "deployment_default": first})
    );
    let (status, snapshot) =
        request(address, "GET", "/api/v1/sessions/before-preference", None).await;
    assert_eq!(status, 200, "{snapshot}");
    assert_eq!(snapshot["model_selection"], first);
    let after = json!({
        "session_id": "after-preference",
        "request_id": "make-after-preference",
        "idempotency_key": "after-preference-key",
        "workspace_id": "workspace-local",
        "title": "new session with a preference",
        "config_profile": "default"
    });
    create_session(address, &after, &second).await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let (address, stop, server) = start(directory.path(), upstream.local_addr().unwrap()).await;
    let (status, persisted) = request(address, "GET", DEFAULT_MODEL, None).await;
    assert_eq!(status, 200, "{persisted}");
    assert_eq!(persisted["model"], second);
    let (status, cleared) =
        request(address, "PUT", DEFAULT_MODEL, Some(json!({"model": null}))).await;
    assert_eq!(status, 200, "{cleared}");
    assert_eq!(cleared, json!({"model": null, "deployment_default": first}));
    create_session(address, &after, &second).await;
    create_session(address, &json!({"session_id":"after-clear"}), &first).await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn single_turn_override_and_restore_default_use_the_expected_providers() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_address = listener.local_addr().unwrap();
    let (requests, mut received) = mpsc::unbounded_channel();
    let router = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(Upstream {
            requests,
            resume: Arc::new(Notify::new()),
        });
    let upstream = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (address, stop, server) = start(directory.path(), upstream_address).await;
    let first = json!({"provider_id":"first", "model_id":"model-a"});
    let second = json!({"provider_id":"second", "model_id":"model-b"});
    create_session(address, &json!({"session_id":"catalog-session"}), &first).await;

    let override_input = json!({
        "request_id":"one-override", "idempotency_key":"override-key", "input":"one override",
        "model": second,
    });
    let (status, admitted) = request(address, "POST", TURNS, Some(override_input.clone())).await;
    assert_eq!(status, 202, "{admitted}");
    expect_request(&mut received, "one override", "model-b", "key-b").await;
    wait_completed(address, admitted["turn_id"].as_str().unwrap()).await;
    assert_selection(address, &first).await;
    let next = submit(address, "ordinary-turn").await;
    expect_request(&mut received, "ordinary-turn", "model-a", "key-a").await;
    wait_completed(address, &next).await;

    let (status, preference) = request(
        address,
        "PUT",
        DEFAULT_MODEL,
        Some(json!({"model": second})),
    )
    .await;
    assert_eq!(status, 200, "{preference}");
    for _ in 0..2 {
        let (status, selected) = request(
            address,
            "PUT",
            &format!("{SESSION}/model"),
            Some(json!({"selection":{"kind":"default"}})),
        )
        .await;
        assert_eq!(status, 200, "{selected}");
        assert_eq!(selected["model_selection"], second);
    }
    let (status, events) = request(address, "GET", &format!("{SESSION}/events"), None).await;
    assert_eq!(status, 200, "{events}");
    assert_eq!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["event_type"] == "ModelSwitched")
            .count(),
        1
    );

    let (status, replayed) = request(address, "POST", TURNS, Some(override_input.clone())).await;
    assert_eq!(status, 202, "{replayed}");
    assert_eq!(replayed, admitted);
    let mut upgrade = format!("ws://{address}{SESSION}/events/ws")
        .into_client_request()
        .unwrap();
    upgrade
        .headers_mut()
        .insert("authorization", format!("Bearer {AUTH}").parse().unwrap());
    let (mut socket, _) = timeout(DEADLINE, connect_async(upgrade))
        .await
        .unwrap()
        .unwrap();
    let mut websocket_input = override_input.clone();
    websocket_input["session_id"] = json!("catalog-session");
    let frame = json!({"type":"submit_turn", "payload":websocket_input});
    socket
        .send(Message::Text(frame.to_string().into()))
        .await
        .unwrap();
    let ws_replay = timeout(DEADLINE, async {
        while let Some(frame) = socket.next().await {
            if let Message::Text(text) = frame.unwrap() {
                let payload: Value = serde_json::from_str(&text).unwrap();
                if payload["request_id"] == "one-override" {
                    return payload;
                }
            }
        }
        panic!("WebSocket closed before replying")
    })
    .await
    .unwrap();
    assert_eq!(ws_replay["type"], "turn_accepted", "{ws_replay}");
    assert_eq!(ws_replay["payload"], admitted);
    drop(socket);
    let mut conflict = override_input;
    conflict["model"] = first;
    let (status, _) = request(address, "POST", TURNS, Some(conflict)).await;
    assert_eq!(status, 409);
    assert!(received.try_recv().is_err());
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

async fn create_session(address: SocketAddr, input: &Value, expected_model: &Value) {
    let (status, response) =
        request(address, "POST", "/api/v1/sessions", Some(input.clone())).await;
    assert_eq!(status, 201, "{response}");
    assert_eq!(&response["model_selection"], expected_model);
}

async fn start(
    directory: &Path,
    upstream: SocketAddr,
) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    serve_catalog(service, catalog_config(upstream))
}

fn serve_catalog(
    service: LocalService,
    config: CatalogConfig<LoopbackModelProvider>,
) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(config, gateway, async {
        let _ = stopped.await;
    }));
    (address, stop, server)
}

fn catalog_config(upstream: SocketAddr) -> CatalogConfig<LoopbackModelProvider> {
    CatalogConfig {
        default: ModelRef {
            provider_id: "first".into(),
            model_id: "model-a".into(),
        },
        providers: [
            ("first", "model-a", "key-a"),
            ("second", "model-b", "key-b"),
        ]
        .map(|(id, model, key)| {
            let route = LoopbackModelProvider::new(upstream, model, Some(key))
                .unwrap()
                .with_dispatch_fingerprint(None);
            ProviderRegistration {
                id: id.into(),
                name: id.into(),
                models: [(model.into(), route)].into(),
            }
        })
        .into(),
    }
}

async fn expect_request(
    requests: &mut mpsc::UnboundedReceiver<(String, String, String)>,
    input: &str,
    model: &str,
    key: &str,
) {
    assert_eq!(
        timeout(DEADLINE, requests.recv()).await.unwrap().unwrap(),
        (input.to_owned(), model.to_owned(), format!("Bearer {key}")),
    );
}

async fn assert_selection(address: SocketAddr, expected: &Value) {
    let (status, session) = request(address, "GET", SESSION, None).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(&session["model_selection"], expected);
}

async fn submit(address: SocketAddr, input: &str) -> String {
    let (status, turn) = request(
        address,
        "POST",
        TURNS,
        Some(json!({"request_id": input, "idempotency_key": input, "input": input})),
    )
    .await;
    assert_eq!(status, 202, "{turn}");
    turn["turn_id"].as_str().unwrap().to_owned()
}

async fn wait_completed(address: SocketAddr, turn: &str) {
    timeout(DEADLINE, async {
        loop {
            let (status, page) = request(address, "GET", &format!("{SESSION}/events"), None).await;
            assert_eq!(status, 200, "{page}");
            if page["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["turn_id"] == turn && event["event_type"] == "TurnCompleted")
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |value| value.to_string());
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap())
    })
    .await
    .unwrap()
}
