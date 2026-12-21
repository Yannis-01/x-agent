//! 通过真实回环 HTTP 核对目录、会话选择和每次出站模型请求。
//!
//! 覆盖目录变更和分阶段强刷完成通知。

use agent_runtime_contracts::TurnAdmissionScope;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, header},
    routing::post,
};
use codeagent_plugin_cac_llm::{CatalogConfig, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use context_management_contracts::session::{
    CreateSessionParams,
    service::{SessionMetaService, SessionService},
    session_meta::{DeleteSessionMetaParams, SetSessionMetaParams},
};
use cordis_rs::{InjectSpec, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::{CallContext, ModelRef};
use core_runtime_services::llm::{LlmRuntimeService, SessionModelFallback};
use model_access_contracts::ModelSelectionBackend;
use model_selection_contracts::TranscriptModelWriter;
use model_selection_contracts::services::ModelSelector;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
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
const AUTH: &str = "local-model-catalog-test";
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

struct ModelProbe;

impl Plugin for ModelProbe {
    type Config = mpsc::UnboundedSender<PluginRunContext>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test-model-probe"
    }

    fn prepare(&self, sender: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(sender)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<LlmRuntimeService>()
            .require::<SessionService>()
            .require::<SessionMetaService>()
            .require::<TranscriptModelWriter>()
            .require::<ModelSelector>()
    }

    async fn apply(&self, context: PluginRunContext, sender: &Self::Input) -> io::Result<()> {
        sender
            .send(context)
            .map_err(|_| io::Error::other("probe closed"))
    }
}

/// SDV for the complete HTTP, runtime, plugin and gzip path.
#[tokio::test]
async fn sdv_model_request_file_survives_service_shutdown() {
    use model_access_contracts::inference::{
        AdapterCall, AdapterMessage, CallPurpose, MessageContent, Role,
    };
    use std::io::Read;
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join(".cac");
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
    let mut service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (publish, mut receive) = mpsc::unbounded_channel();
    service
        .mount_plugin("test-model-probe".into(), ModelProbe, publish)
        .await
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let gateway = service.artifact_gateway();
    let server = tokio::spawn(service.serve_with_model_catalog(
        catalog_config(upstream_address),
        gateway,
        async {
            let _ = stopped.await;
        },
    ));
    let project = home.path().join("work");
    std::fs::create_dir(&project).unwrap();
    let query: String =
        form_urlencoded::byte_serialize(project.to_str().unwrap().as_bytes()).collect();
    let (status, session) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={query}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let session_id = session["id"].as_str().unwrap().to_owned();
    let id = session_id.clone().into();
    use cordis_rs::{Listener, ListenerOptions};
    use model_access_contracts::events::{ModelCallResult, SessionModelResultReadyEvent};
    let observer = timeout(DEADLINE, receive.recv()).await.unwrap().unwrap();
    let (output, mut results) = mpsc::unbounded_channel();
    observer
        .on(
            Listener::<SessionModelResultReadyEvent>::observer_sync(move |_, event| {
                output.send(event.clone()).unwrap();
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    // Session resolves aliases such as Windows short paths before choosing its data directory.
    let path = observer
        .get::<SessionService>()
        .unwrap()
        .call(|sessions, _| sessions.api.get_session_data_dir(&id))
        .unwrap()
        .unwrap()
        .join("llm/requests.jsonl.gz");
    observer
        .get::<LlmRuntimeService>()
        .unwrap()
        .call_async(|service, _| async move {
            let mut ctx = CallContext::new(
                "test".into(),
                "trace".into(),
                Instant::now() + DEADLINE,
                "test-model-probe".into(),
            );
            ctx.session_id = Some(id);
            let api = service.bind(ctx.clone(), None).unwrap();
            let prepared = SessionModelFallback::Initial
                .scope(&ctx, api.prepare_call(None, None))
                .await
                .unwrap();
            prepared
                .complete(AdapterCall {
                    messages: vec![AdapterMessage {
                        role: Role::User,
                        content: MessageContent::Text("record me".into()),
                    }],
                    system: vec![],
                    tools: vec![],
                    metadata: Default::default(),
                    purpose: CallPurpose::Primary,
                    budget: None,
                    task_budget: None,
                    signal: Default::default(),
                })
                .await
                .unwrap();
        })
        .await
        .unwrap();
    expect_request(&mut received, "record me", "model-a", "key-a").await;
    let event = timeout(DEADLINE, results.recv()).await.unwrap().unwrap();
    assert_eq!(event.session_id.as_deref(), Some(session_id.as_str()));
    assert_eq!(event.properties.model_id, "model-a");
    assert!(matches!(
        event.properties.result,
        ModelCallResult::Succeeded { .. }
    ));
    assert!(
        cac_llm_contracts::events::public_model_binding(&observer.context().root(), &event)
            .is_some()
    );
    assert!(results.try_recv().is_err());
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
    // The environment service is retired by now. The process setting is the
    // independent test oracle for what the mounted plugin should have read.
    if std::env::var("CODEAGENT3_LLM_REQUEST_LOG").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    }) {
        assert!(!path.exists());
        return;
    }
    let mut contents = String::new();
    flate2::read::MultiGzDecoder::new(std::fs::File::open(path).unwrap())
        .read_to_string(&mut contents)
        .unwrap();
    assert!(!contents.contains("key-a"));
    let row: Value = serde_json::from_str(&contents).unwrap();
    assert_eq!(row["sessionId"], session_id);
    assert_eq!(row["requestId"], event.properties.model_request_id);
    assert_eq!(row["params"]["metadata"]["session_id"], session_id);
    assert_eq!(row["type"], "full");
    assert_eq!(row["params"]["messages"][0]["content"], "record me");
}

async fn start_with_probe(
    directory: &Path,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    JoinHandle<io::Result<()>>,
    PluginRunContext,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    start_with_upstream_probe(directory, listener.local_addr().unwrap()).await
}

async fn start_with_upstream_probe(
    directory: &Path,
    upstream: SocketAddr,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    JoinHandle<io::Result<()>>,
    PluginRunContext,
) {
    let mut service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let (publish, mut receive) = mpsc::unbounded_channel();
    service
        .mount_plugin("test-model-probe".into(), ModelProbe, publish)
        .await
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let gateway = service.artifact_gateway();
    let server =
        tokio::spawn(
            service.serve_with_model_catalog(catalog_config(upstream), gateway, async {
                let _ = stopped.await;
            }),
        );

    let context = timeout(DEADLINE, receive.recv()).await.unwrap().unwrap();
    (address, stop, server, context)
}

#[tokio::test]
async fn transcript_session_switch_is_used_by_prepare_call_without_model() {
    const ID: &str = "00000000-0000-4000-8000-000000000012";
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let (address, stop, server, context) = start_with_probe(&root).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({"sessionId": ID})),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    assert_eq!(
        created["model"],
        json!({"providerID":"first","id":"model-a"})
    );
    assert_session_model(address, ID, "first", "model-a").await;

    let path = format!("/api/v2/session/{ID}");
    let target = json!({"provider_id":"second","model_id":"model-b"});
    #[cfg(feature = "acp")]
    {
        use core_runtime_services::acp::AcpOperation;
        let mut options = codeagent_sdk::ClientOptions::new(
            format!("http://{address}"),
            codeagent_sdk::sdk_app_id(),
            codeagent_sdk::sdk_api_key(),
        );
        options.auth_token = Some(AUTH.into());
        let kernel = codeagent_acp_sdk::acp_sdk_kernel(options).await.unwrap();
        let (status, other) = request(
            address,
            "POST",
            "/api/v1/session",
            Some(json!({"sessionId":"00000000-0000-4000-8000-000000000013"})),
        )
        .await;
        assert_eq!(status, 200, "{other}");
        let other_id = other["id"].as_str().unwrap();
        assert_session_model(address, other_id, "first", "model-a").await;
        let result = kernel
            .call(
                AcpOperation::SessionSelectModel,
                json!({"sessionID":other["id"],"selection":{"kind":"fixed","model":target}}),
            )
            .await
            .unwrap();
        assert_eq!(result["model_selection"], target);
        let restored = kernel
            .call(
                AcpOperation::SessionGetModel,
                json!({"sessionID":other["id"]}),
            )
            .await
            .unwrap();
        assert_eq!(restored, result);
        assert_session_model(address, other_id, "second", "model-b").await;
        assert_session_model(address, ID, "first", "model-a").await;
    }

    // 接入标识为空时由目录解析，响应返回完整的接入与模型。
    set_selection(
        address,
        ID,
        json!({"providerID": "", "id": "model-b"}),
        "second",
        "model-b",
    )
    .await;
    assert_session_model(address, ID, "second", "model-b").await;

    let selector = context.get::<ModelSelector>().unwrap();
    let choice = selector
        .call(|backend, _| backend.current(ID, TurnAdmissionScope::Launcher))
        .unwrap()
        .unwrap();
    assert_eq!(choice.model.model_id, "model-b");
    assert_eq!(choice.model.provider_id.as_deref(), Some("second"));
    assert!(matches!(
        selector
            .call(|backend, _| backend.current(ID, TurnAdmissionScope::Owner("other")))
            .unwrap(),
        Err(model_access_contracts::ModelSelectionError::SessionNotFound)
    ));

    let main_database = directory.path().join("db").join("codeagent.sqlite");
    let db = rusqlite::Connection::open_with_flags(
        &main_database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let separate_rows: i64 = db
        .query_row(
            "SELECT count(*) FROM transcript_session_model_selections
             WHERE session_id = ?1",
            [ID],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        separate_rows, 0,
        "new selections must only be committed through session-meta"
    );
    let session_rows: i64 = db
        .query_row(
            "SELECT count(*) FROM sessions WHERE session_id = ?1",
            [ID],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(session_rows, 0);
    drop(db);

    // 模拟在用户已经切换到 B 之后，创建监听器才开始写入 A。
    context
        .get::<TranscriptModelWriter>()
        .unwrap()
        .call_async(|writer, _| async move {
            writer
                .0
                .initialize(
                    &ID.into(),
                    &ModelRef {
                        provider_id: Some("first".into()),
                        model_id: "model-a".into(),
                    },
                )
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_session_model(address, ID, "second", "model-b").await;
    let probe = context.get::<LlmRuntimeService>().unwrap();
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

    let (status, updated) = request(address, "PATCH", &path, Some(json!({"title": "kept"}))).await;
    assert_eq!(status, 200, "{updated}");
    assert_session_model(address, ID, "second", "model-b").await;
    for invalid in [
        json!({"model":{"providerID":"second","id":"unknown"}}),
        json!({"model":null,"title":"must not apply"}),
        json!({"model":{"provider_id":"first","model_id":"model-a"}}),
        json!({"model":{"providerID":"first","id":"model-a","extra":true}}),
    ] {
        let (status, body) = request(address, "PATCH", &path, Some(invalid)).await;
        assert_eq!(status, 400, "{body}");
    }
    let (status, retained) = request(address, "GET", &path, None).await;
    assert_eq!(status, 200, "{retained}");
    assert_eq!(retained["title"], "kept");
    assert_session_model(address, ID, "second", "model-b").await;
    // This session has no registered project. Switching must leave the
    // personal default untouched, so a reset resolves the deployment default.
    assert!(request(address, "GET", DEFAULT_MODEL, None).await.1["model"].is_null());
    set_selection(address, ID, Value::Null, "first", "model-a").await;
    assert_session_model(address, ID, "first", "model-a").await;

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn current_repairs_missing_metadata_without_creating_unknown_sessions() {
    const ID: &str = "00000000-0000-4000-8000-000000000014";
    let home = tempfile::tempdir().unwrap();
    let (address, stop, server, context) = start_with_probe(home.path()).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({"sessionId": ID})),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let selector = context.get::<ModelSelector>().unwrap();
    let metadata = context.get::<SessionMetaService>().unwrap();
    for entry in ["current", "detail"] {
        metadata
            .call_async(|service, _| async move {
                service
                    .api
                    .delete_session_meta_key(DeleteSessionMetaParams {
                        session_id: ID.into(),
                        plugin_name: "model_selection".into(),
                        name: "current_model".into(),
                        operation_id: None,
                        expected_revision: None,
                        expected_metadata_projection_revision: None,
                    })
                    .await
                    .unwrap();
            })
            .await
            .unwrap();
        if entry == "current" {
            let model = selector
                .call(|backend, _| backend.current(ID, TurnAdmissionScope::Launcher))
                .unwrap()
                .unwrap()
                .model;
            assert_eq!(model.model_id, "model-a");
        } else {
            assert_session_model(address, ID, "first", "model-a").await;
        }
        let value = timeout(DEADLINE, async {
            loop {
                let saved = metadata
                    .call_async(|service, _| async move {
                        service
                            .api
                            .get_session_meta(&ID.into(), "model_selection", "current_model")
                            .await
                            .unwrap()
                    })
                    .await
                    .unwrap();
                if let Some(value) = saved {
                    break value;
                }
                assert_eq!(
                    entry, "current",
                    "HTTP must return after the metadata commit"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(value["model_id"], "model-a");
        assert_eq!(value["provider_id"], "first");
    }
    let missing = "/api/v2/session/00000000-0000-4000-8000-000000000099";
    assert_eq!(
        request(address, "PATCH", missing, Some(json!({"model":null})))
            .await
            .0,
        404
    );
    assert_eq!(request(address, "GET", missing, None).await.0, 404);
    drop(context);
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    let (address, stop, server, resumed) = start_with_probe(home.path()).await;
    let current = resumed
        .get::<ModelSelector>()
        .unwrap()
        .call(|backend, _| backend.current(ID, TurnAdmissionScope::Launcher))
        .unwrap()
        .unwrap();
    assert_eq!(current.model.model_id, "model-a");
    assert_session_model(address, ID, "first", "model-a").await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn synchronous_selection_and_http_share_session_metadata() {
    const ID: &str = "00000000-0000-4000-8000-000000000015";
    let home = tempfile::tempdir().unwrap();
    let (address, stop, server, context) = start_with_probe(home.path()).await;
    let (status, body) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({"sessionId":ID})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let selector = context.get::<ModelSelector>().unwrap();
    let choice = ModelRef {
        provider_id: Some("second".into()),
        model_id: "model-b".into(),
    };
    let scope = TurnAdmissionScope::Launcher;
    selector
        .call(|backend, _| backend.select_for_session(ID, scope, &choice))
        .unwrap()
        .unwrap();
    assert_session_model(address, ID, "second", "model-b").await;
    let current = selector
        .call(|backend, _| backend.current(ID, scope))
        .unwrap()
        .unwrap();
    assert_eq!(current.model, choice);
    let restored = selector
        .call(|backend, _| backend.restore_default(ID, scope))
        .unwrap()
        .unwrap();
    assert_eq!(restored.model_id, "model-a");
    assert_session_model(address, ID, "first", "model-a").await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn transcript_create_and_unversioned_metadata_ignore_conflicting_legacy_rows() {
    const ID: &str = "00000000-0000-4000-8000-000000000013";
    let directory = tempfile::tempdir().unwrap();
    let (address, stop, server, context) = start_with_probe(directory.path()).await;
    // 绕过 HTTP 创建端点，只有 session-meta/create 监听器会保存本次选择。
    let cwd = directory.path().to_owned();
    context
        .get::<SessionService>()
        .unwrap()
        .call_async(move |sessions, _| async move {
            sessions
                .api
                .create_session(CreateSessionParams {
                    session_id: Some(ID.into()),
                    cwd: Some(cwd),
                    params: [("model".into(), json!({"providerID":"first","id":"model-a"}))].into(),
                    ..Default::default()
                })
                .await
        })
        .await
        .unwrap()
        .unwrap();
    let detail = format!("/api/v2/session/{ID}");
    let created = timeout(DEADLINE, async {
        loop {
            let (status, body) = request(address, "GET", &detail, None).await;
            assert_eq!(status, 200, "{body}");
            if body["model"] == json!({"providerID":"first","id":"model-a"}) {
                break body["time"]["created"].as_f64().unwrap() as i64;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // 模拟历史版本留下旧元数据 A，随后在主库中切换到 B。
    context
        .get::<SessionMetaService>()
        .unwrap()
        .call_async(|metadata, _| async move {
            metadata
                .api
                .set_session_meta(SetSessionMetaParams {
                    session_id: ID.into(),
                    plugin_name: "model_selection".into(),
                    name: "current_model".into(),
                    value: json!({"provider_id":"first","model_id":"model-a"}),
                    operation_id: None,
                    expected_revision: None,
                    expected_metadata_projection_revision: None,
                })
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_session_model(address, ID, "first", "model-a").await;
    let db = rusqlite::Connection::open(directory.path().join("db/codeagent.sqlite")).unwrap();
    db.execute("INSERT INTO transcript_session_model_selections
        (session_id, session_created_at_ms, provider_id, model_id) VALUES (?1, ?2, 'second', 'model-b')",
        rusqlite::params![ID, created]).unwrap();
    drop(db);
    let (status, body) = request(address, "GET", &detail, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["model"], json!({"providerID":"first","id":"model-a"}));
    set_selection(address, ID, Value::Null, "first", "model-a").await;
    assert_session_model(address, ID, "first", "model-a").await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn fork_preserves_model_at_cut_and_isolates_subsequent_switches() {
    use context_management_contracts::session::{
        ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageExt, MessageId,
    };

    const PARENT: &str = "00000000-0000-4000-8000-000000000016";
    let home = tempfile::tempdir().unwrap();
    let (address, stop, server, context) = start_with_probe(home.path()).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({"sessionId": PARENT})),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let first = json!({"provider_id": "first", "model_id": "model-a"});
    let second = json!({"provider_id": "second", "model_id": "model-b"});
    let sessions = context.get::<SessionService>().unwrap();
    let append = async |message_id: &'static str| {
        sessions
            .call_async(move |service, _| async move {
                let mut message =
                    Message::User(ConversationMessage::new(vec![MessageBlock::Text {
                        text: message_id.into(),
                    }]));
                message.head_mut().id = MessageId(message_id.into());
                service
                    .api
                    .append_message(&PARENT.into(), message, None)
                    .await
            })
            .await
            .unwrap()
            .unwrap();
    };
    // 两个分叉点都用显式切模。历史锚点必须恢复非默认模型 B，不能复用父会话最新的 A。
    switch_model(address, PARENT, &second).await;
    append("on-b").await;
    switch_model(address, PARENT, &first).await;
    append("on-a").await;

    let fork_path = format!("/api/v2/session/{PARENT}/fork");
    let (status, fork) = request(address, "POST", &fork_path, Some(json!({}))).await;
    assert_eq!(status, 200, "{fork}");
    assert_eq!(fork["parentID"], PARENT);
    let child = fork["id"].as_str().unwrap();
    assert_ne!(child, PARENT);
    let (status, anchored) = request(
        address,
        "POST",
        &fork_path,
        Some(json!({"messageID": "on-b"})),
    )
    .await;
    assert_eq!(status, 200, "{anchored}");
    assert_eq!(anchored["parentID"], PARENT);
    let earlier = anchored["id"].as_str().unwrap();
    assert_ne!(earlier, PARENT);
    assert_ne!(earlier, child);

    // 分叉响应与会话详情同一条投影链路：顶层 model 必须带上按锚点继承的选模，客户端不必
    // 退回默认模型。最新点分叉取最新选模，历史锚点分叉取锚点处的选模。
    assert_eq!(
        fork["model"],
        json!({"providerID": "first", "id": "model-a"}),
        "最新点分叉的分叉响应要带最新选模: {fork}"
    );
    assert_eq!(
        anchored["model"],
        json!({"providerID": "second", "id": "model-b"}),
        "历史锚点分叉的分叉响应要带锚点处的选模: {anchored}"
    );

    // 先直接检查分叉转录，避免 GET 的缺省回填掩盖漏复制的模型。
    let metadata = context.get::<SessionMetaService>().unwrap();
    for (id, expected) in [(child, &first), (earlier, &second)] {
        let lookup = core_contracts::SessionId::from(id);
        let saved = metadata
            .call_async(move |service, _| async move {
                service
                    .api
                    .get_session_meta(&lookup, "model_selection", "current_model")
                    .await
            })
            .await
            .unwrap()
            .unwrap()
            .unwrap_or_else(|| panic!("fork {id} must inherit {expected} at its cut"));
        assert_eq!(saved["provider_id"], expected["provider_id"]);
        assert_eq!(saved["model_id"], expected["model_id"]);
        assert_model_views(address, id, expected).await;
    }

    switch_model(address, child, &second).await;
    assert_model_views(address, child, &second).await;
    assert_model_views(address, PARENT, &first).await;
    drop((sessions, metadata, context));
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let (address, stop, server, _probe) = start_with_probe(home.path()).await;
    assert_model_views(address, PARENT, &first).await;
    assert_model_views(address, child, &second).await;
    assert_model_views(address, earlier, &second).await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

/// 黑盒：分叉会话的真实推理请求使用**分叉处继承来的选模**，不是配置默认值。
///
/// 父会话先切到非默认模型 `second/model-b` 并记录消息，再切回默认的 `first/model-a`；按
/// `on-b` 锚点分叉后，新会话的选模应该是 `model-b`。这里不看会话详情，而是在回环模型接入上
/// 观察真实出站请求的 `model` 与凭据：父会话的对照请求拿 `model-a`/`key-a`，分叉会话必须拿
/// `model-b`/`key-b`。
#[tokio::test]
async fn fork_request_uses_the_model_inherited_at_the_cut() {
    const PARENT: &str = "00000000-0000-4000-8000-000000000017";
    let directory = tempfile::tempdir().unwrap();
    let (endpoint, upstream, mut received, _release) = inference_upstream().await;
    let (address, stop, server, context) =
        start_with_upstream_probe(directory.path(), endpoint).await;
    let (status, created) = request(
        address,
        "POST",
        "/api/v1/session",
        Some(json!({"sessionId": PARENT})),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let second = json!({"provider_id": "second", "model_id": "model-b"});
    let first = json!({"provider_id": "first", "model_id": "model-a"});
    // 两个分叉点之间的选模切换：`on-b` 在 model-b 之后，`on-a` 在切回 model-a 之后。
    switch_model(address, PARENT, &second).await;
    append_user_message(&context, PARENT, "on-b").await;
    switch_model(address, PARENT, &first).await;
    append_user_message(&context, PARENT, "on-a").await;

    let fork_path = format!("/api/v2/session/{PARENT}/fork");
    let (status, anchored) = request(
        address,
        "POST",
        &fork_path,
        Some(json!({"messageID": "on-b"})),
    )
    .await;
    assert_eq!(status, 200, "{anchored}");
    let child = anchored["id"].as_str().unwrap().to_owned();
    assert_eq!(
        anchored["model"],
        json!({"providerID": "second", "id": "model-b"})
    );

    // 对照：普通新会话没有切模，推理用配置默认值。
    let plain = create_v2_session(address, directory.path(), "first", "model-a").await;

    assert_inference(
        &context,
        &child,
        &mut received,
        "inherited-at-cut",
        None,
        ("model-b", "key-b"),
    )
    .await;
    assert_session_model(address, &child, "second", "model-b").await;
    assert_inference(
        &context,
        &plain,
        &mut received,
        "plain-default",
        None,
        ("model-a", "key-a"),
    )
    .await;

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

/// 追加一条用户消息：分叉需要会话里有对话，锚点用的是这条消息的 ID。
async fn append_user_message(context: &PluginRunContext, session: &str, id: &'static str) {
    use context_management_contracts::session::{
        ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageExt, MessageId,
    };
    let sessions = context.get::<SessionService>().unwrap();
    let session = session.to_owned();
    sessions
        .call_async(move |service, _| async move {
            let mut message = Message::User(ConversationMessage::new(vec![MessageBlock::Text {
                text: id.into(),
            }]));
            message.head_mut().id = MessageId(id.into());
            service
                .api
                .append_message(&session.into(), message, None)
                .await
        })
        .await
        .unwrap()
        .unwrap();
}

/// 黑盒：`prompt_async` 带模型时写回会话选模，分叉再继承它。
///
/// 只经 HTTP：带 `second/model-b` 发一次输入，受理后会话详情与分叉响应都必须读到 `model-b`
/// （分叉的实际推理请求由 `fork_request_uses_the_model_inherited_at_the_cut` 在模型接入上观察）。
#[tokio::test]
async fn prompt_model_is_persisted_and_inherited_by_the_fork() {
    let directory = tempfile::tempdir().unwrap();
    let (endpoint, upstream, _received, _release) = inference_upstream().await;
    let (address, stop, server, context) =
        start_with_upstream_probe(directory.path(), endpoint).await;
    let session = create_v2_session(address, directory.path(), "first", "model-a").await;
    let (status, receipt) = request(
        address,
        "POST",
        &format!("/api/v2/session/{session}/prompt_async"),
        Some(json!({
            "parts": [{"type": "text", "text": "choose-b"}],
            "model": {"providerID": "second", "modelID": "model-b"},
        })),
    )
    .await;
    assert_eq!(status, 202, "{receipt}");
    // 受理后写回会话选模；不依赖本轮 Turn 的落盘时机，受理响应已包含这条事实。
    assert_session_model(address, &session, "second", "model-b").await;
    // 分叉需要会话里有对话：本轮 Turn 的落盘时机由运行期决定，这里显式补一条用户消息。
    append_user_message(&context, &session, "on-b").await;
    let (status, fork) = request(
        address,
        "POST",
        &format!("/api/v2/session/{session}/fork"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{fork}");
    let child = fork["id"].as_str().unwrap().to_owned();
    assert_eq!(
        fork["model"],
        json!({"providerID": "second", "id": "model-b"}),
        "分叉响应带继承来的选模: {fork}"
    );
    assert_session_model(address, &child, "second", "model-b").await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

async fn switch_model(address: SocketAddr, id: &str, model: &Value) {
    let provider = model["provider_id"].as_str().unwrap();
    let id_in_catalog = model["model_id"].as_str().unwrap();
    set_selection(
        address,
        id,
        json!({"providerID":provider,"id":id_in_catalog}),
        provider,
        id_in_catalog,
    )
    .await;
}

async fn assert_model_views(address: SocketAddr, id: &str, model: &Value) {
    assert_session_model(
        address,
        id,
        model["provider_id"].as_str().unwrap(),
        model["model_id"].as_str().unwrap(),
    )
    .await;
}

async fn assert_session_model(address: SocketAddr, id: &str, provider: &str, model: &str) {
    let (status, body) = request(address, "GET", &format!("/api/v2/session/{id}"), None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["id"], id);
    assert_eq!(
        body["model"],
        json!({"providerID":provider,"id":model}),
        "{body}"
    );
    let saved = &body["metadata"]["current_model"];
    assert_eq!(saved["provider_id"], provider, "{body}");
    assert_eq!(saved["model_id"], model, "{body}");
}

#[tokio::test]
async fn model_change_notifies_only_the_changed_session_after_success() {
    use cordis_rs::{Listener, ListenerOptions};
    use model_selection_contracts::events::SessionModelChangedEvent;

    let data = tempfile::tempdir().unwrap();
    let (address, stop, server, context) = start_with_probe(data.path()).await;
    let (send, mut changes) = mpsc::unbounded_channel();
    context
        .on(
            Listener::<SessionModelChangedEvent>::observer_sync(move |_, event| {
                send.send((event.session_id.clone(), event.properties.clone()))
                    .unwrap();
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let directory = form_urlencoded::byte_serialize(data.path().to_str().unwrap().as_bytes())
        .collect::<String>();
    let create = format!("/api/v2/session?directory={directory}");
    let invalid = json!({"providerID":"second","id":"unknown"});
    assert_eq!(
        request(address, "POST", &create, Some(json!({"model":invalid})))
            .await
            .0,
        400
    );
    assert!(changes.try_recv().is_err());
    for memory in [true, false] {
        let first = json!({"providerID":"first","id":"model-a"});
        let (status, created) = request(
            address,
            "POST",
            &create,
            Some(json!({
                "disablePersistence":memory, "model":first
            })),
        )
        .await;
        assert_eq!(status, 200, "{created}");
        let id = created["id"].as_str().unwrap();
        let (session, initial) = timeout(DEADLINE, changes.recv()).await.unwrap().unwrap();
        assert_eq!(session.as_deref(), Some(id));
        assert_eq!(initial.model_id, "model-a");
        let next = json!({"providerID":"second","id":"model-b"});
        for _ in 0..2 {
            set_selection(address, id, next.clone(), "second", "model-b").await;
        }
        let (session, change) = timeout(DEADLINE, changes.recv()).await.unwrap().unwrap();
        assert_eq!(session.as_deref(), Some(id));
        assert_eq!(change.provider_id.as_deref(), Some("second"));
        assert_eq!(change.model_id, "model-b");
        assert!(changes.try_recv().is_err());
    }
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn new_session_persists_structured_model_selection() {
    let data = tempfile::tempdir().unwrap();
    let directory = form_urlencoded::byte_serialize(data.path().to_str().unwrap().as_bytes())
        .collect::<String>();
    let create = format!("/api/v2/session?directory={directory}");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (address, stop, server) = start(data.path(), listener.local_addr().unwrap()).await;

    let (status, unavailable) = request(
        address,
        "POST",
        &create,
        Some(json!({"model": {"providerID": "second", "id": "unknown"}})),
    )
    .await;
    assert_eq!(status, 400, "{unavailable}");
    assert_eq!(unavailable["error"]["message"], "model is not available");
    let (status, sessions) = request(address, "GET", &create, None).await;
    assert_eq!(status, 200, "{sessions}");
    assert_eq!(sessions, json!([]));

    let (status, memory) = request(
        address,
        "POST",
        &create,
        Some(json!({"disablePersistence":true})),
    )
    .await;
    assert_eq!(status, 200, "{memory}");
    let ephemeral = memory["id"].as_str().unwrap();
    assert_session_model(address, ephemeral, "first", "model-a").await;
    set_selection(
        address,
        ephemeral,
        json!({"providerID": "second", "id": "model-b"}),
        "second",
        "model-b",
    )
    .await;
    assert_session_model(address, ephemeral, "second", "model-b").await;
    assert!(request(address, "GET", DEFAULT_MODEL, None).await.1["model"].is_null());

    let selected = json!({"providerID": "second", "id": "model-b"});
    let (status, session) =
        request(address, "POST", &create, Some(json!({"model": selected}))).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["model"], selected);
    let id = session["id"].as_str().unwrap();
    assert_session_model(address, id, "second", "model-b").await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    // 重启后尚未打开该会话，详情应读取转录，PATCH 也应能离线修改。
    let (address, stop, server) = start(data.path(), listener.local_addr().unwrap()).await;
    assert_eq!(
        request(
            address,
            "GET",
            &format!("/api/v2/session/{ephemeral}"),
            None
        )
        .await
        .0,
        404
    );
    assert_session_model(address, id, "second", "model-b").await;
    set_selection(address, id, Value::Null, "first", "model-a").await;
    assert_session_model(address, id, "first", "model-a").await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

// Settings reads process-wide paths. Use the full libtest name, including the
// integration suite's module path, and check that the child ran a test.
fn isolated_settings_root() -> Option<std::path::PathBuf> {
    const ROOT: &str = "CODEAGENT_TEST_MODEL_SETTINGS_ROOT";
    if let Some(root) = std::env::var_os(ROOT) {
        return Some(root.into());
    }
    let temp = tempfile::tempdir().unwrap();
    let thread = std::thread::current();
    let case = thread.name().expect("named libtest thread");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", case, "--nocapture"])
        .env(ROOT, temp.path())
        .env(
            "CODEAGENT3_ADDITIONAL_ASSETS_DIR",
            temp.path().join("additional"),
        )
        .env("CODEAGENT3_CONFIG_DIR", temp.path())
        .env_remove("CODEAGENT3_SETTINGS_DIR")
        .current_dir(temp.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        temp.path().join("settings.json").is_file(),
        "child skipped {case}"
    );
    None
}

#[tokio::test]
async fn settings_model_and_personal_preference_use_live_routes_without_rewriting_settings() {
    let Some(data) = isolated_settings_root() else {
        return;
    };
    let path = data.join("settings.json");
    let project = data.join("workspace");
    std::fs::create_dir_all(project.join(".cac")).unwrap();
    let create = format!(
        "/api/v2/session?directory={}",
        form_urlencoded::byte_serialize(project.to_str().unwrap().as_bytes()).collect::<String>()
    );
    let mut settings = json!({"model":"family/Exact","enterprise":{"providers":{
        "first":{"apiBaseUrl":"https://127.0.0.1:1/v1","apiKey":"fixture","mainModel":"first-model"},
        "second":{"apiBaseUrl":"https://127.0.0.1:1/v1","apiKey":"fixture","mainModel":"family/Exact"}
    }}});
    for phase in 0..3 {
        let raw = settings.to_string();
        std::fs::write(&path, &raw).unwrap();
        let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), AUTH)
            .await
            .unwrap();
        let address = service.local_addr().unwrap();
        let gateway = service.artifact_gateway();
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(service.serve_with_settings_models(gateway, async {
            let _ = stopped.await;
        }));
        if phase == 0 {
            assert_eq!(
                request(
                    address,
                    "POST",
                    "/api/v2/workspaces",
                    Some(json!({"cwd":project}))
                )
                .await
                .0,
                200
            );
        }
        let (status, session) = request(address, "POST", &create, Some(json!({}))).await;
        assert_eq!(status, 200, "{session}");
        let id = session["id"].as_str().unwrap();
        let config = "/api/v2/global/config";
        let saved = json!({"provider_id":"first","model_id":"first-model"});
        if phase == 0 {
            assert_session_model(address, id, "second", "family/Exact").await;
            let (status, receipt) = request(
                address,
                "PATCH",
                config,
                Some(json!({"model":"first/first-model"})),
            )
            .await;
            assert_eq!(status, 200, "{receipt}");
            assert_eq!(
                request(address, "GET", DEFAULT_MODEL, None).await.1["model"],
                saved
            );
            assert_session_model(address, id, "second", "family/Exact").await;
        } else if phase == 1 {
            assert_session_model(address, id, "first", "first-model").await;
            let (status, pref) = request(address, "GET", config, None).await;
            assert_eq!(status, 200);
            assert_eq!(pref["model"], "first-model");
            assert_eq!(pref["provider"], "first");
            settings["enterprise"]["providers"]
                .as_object_mut()
                .unwrap()
                .remove("first");
        } else {
            // An unavailable preference is skipped only for new sessions.
            assert_session_model(address, id, "second", "family/Exact").await;
            let (status, _) = request(
                address,
                "PATCH",
                &format!("/api/v2/session/{id}"),
                Some(json!({"model": null})),
            )
            .await;
            assert_eq!(status, 400);
            assert_session_model(address, id, "second", "family/Exact").await;
            assert_eq!(
                request(address, "GET", DEFAULT_MODEL, None).await.1["model"],
                saved
            );
            assert_eq!(
                request(address, "PATCH", config, Some(json!({"model":""})))
                    .await
                    .0,
                200
            );
            assert!(request(address, "GET", DEFAULT_MODEL, None).await.1["model"].is_null());
        }
        stop.send(()).unwrap();
        timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }
}

#[tokio::test]
async fn empty_catalog_leaves_the_session_unselected_and_rejects_restore() {
    let Some(data) = isolated_settings_root() else {
        return;
    };
    std::fs::write(data.join("settings.json"), "{}").unwrap();
    let project = data.join("empty");
    std::fs::create_dir(&project).unwrap();
    let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_settings_models(gateway, async {
        let _ = stopped.await;
    }));
    let (status, registered) = request(
        address,
        "POST",
        "/api/v2/workspaces",
        Some(json!({"cwd":project})),
    )
    .await;
    assert_eq!(status, 200, "{registered}");
    let query: String =
        form_urlencoded::byte_serialize(project.to_str().unwrap().as_bytes()).collect();
    let (status, session) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={query}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    assert!(session["model"].is_null(), "{session}");
    let id = session["id"].as_str().unwrap();
    let (status, restored) = request(
        address,
        "PATCH",
        &format!("/api/v2/session/{id}"),
        Some(json!({"model": null})),
    )
    .await;
    assert_eq!(status, 400, "{restored}");
    let (status, saved) = request(address, "GET", &format!("/api/v2/session/{id}"), None).await;
    assert_eq!(status, 200, "{saved}");
    assert!(
        saved["model"].is_null() && saved["metadata"]["current_model"].is_null(),
        "{saved}"
    );
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn catalog_reloads_accepted_user_and_project_settings_without_restart() {
    let Some(data) = isolated_settings_root() else {
        return;
    };
    let project = data.join("reload");
    std::fs::create_dir_all(project.join(".cac")).unwrap();
    let user = data.join("settings.json");
    let local = project.join(".cac/settings.local.json");
    let write = |path: &std::path::Path, id: &str| {
        std::fs::write(path,json!({"enterprise":{"providers":{(id):{
            "protocol":"openai","mainModel":"chat","apiKey":"fixture","apiBaseUrl":"https://127.0.0.1:1/v1"
        }}}}).to_string()).unwrap();
    };
    write(&user, "original");
    let service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_settings_models(gateway, async {
        let _ = stopped.await;
    }));
    let (status, _) = request(
        address,
        "POST",
        "/api/v2/workspaces",
        Some(json!({"cwd":project})),
    )
    .await;
    assert_eq!(status, 200);
    let query: String =
        form_urlencoded::byte_serialize(project.to_str().unwrap().as_bytes()).collect();
    let url = format!("/api/v2/config/providers?directory={query}&refresh=false");
    let expect = async |ids: &[&str]| {
        timeout(DEADLINE, async {
            loop {
                let (status, body) = request(address, "GET", &url, None).await;
                assert_eq!(status, 200);
                let rows = body["providers"].as_array().unwrap();
                if rows.len() == ids.len()
                    && ids.iter().all(|id| {
                        rows.iter()
                            .any(|p| p["id"] == *id && p["models"]["chat"].is_object())
                    })
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        })
        .await
        .expect("catalog did not follow Settings publication");
    };
    expect(&["original"]).await;
    write(&local, "project");
    expect(&["original", "project"]).await;
    std::fs::write(&local, "{").unwrap();
    expect(&["original", "project"]).await;
    write(&local, "project");
    std::fs::write(&user, "{}").unwrap();
    expect(&["project"]).await;
    write(&user, "replacement");
    std::fs::remove_file(&local).unwrap();
    expect(&["replacement"]).await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn registered_project_selects_its_model_without_a_catalog_warmup() {
    let Some(root) = isolated_settings_root() else {
        return;
    };
    let data = root.as_path();
    let project = data.join("registered");
    std::fs::create_dir_all(project.join(".cac")).unwrap();
    let write = |path, id: &str| {
        std::fs::write(
            path,
            json!({
                "provider": id, "model": "chat",
                "enterprise":{"providers":{(id): {
                    "protocol":"openai","mainModel":"chat","apiKey":"fixture",
                    "apiBaseUrl":"https://127.0.0.1:1/v1"
                }}}
            })
            .to_string(),
        )
        .unwrap();
    };
    std::fs::create_dir(data.join("additional")).unwrap();
    std::fs::write(
        data.join("additional/settings.json"),
        r#"{"model":"additional","enterprise":{"providers":{"ignored":{"mainModel":"ignored"}}}}"#,
    )
    .unwrap();
    std::fs::write(data.join("settings.json"),json!({
        "provider":"user-model","model":"chat",
        "enterprise":{"providers":{"user-model":{
            "protocol":"openai","mainModel":"chat","smallModel":"additional","deepModel":"local",
            "apiKey":"fixture","apiBaseUrl":"https://127.0.0.1:1/v1"
        }}}
    }).to_string()).unwrap();
    write(project.join(".cac/settings.local.json"), "project-model");
    let service = LocalService::open(data, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_settings_models(gateway, async {
        let _ = stopped.await;
    }));
    let query: String =
        form_urlencoded::byte_serialize(project.to_str().unwrap().as_bytes()).collect();
    let (status, registered) = request(
        address,
        "POST",
        "/api/v2/workspaces",
        Some(json!({"cwd":project})),
    )
    .await;
    assert_eq!(status, 200, "{registered}");
    let (status, session) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={query}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let id = session["id"].as_str().unwrap();
    assert_eq!(session["model"]["providerID"], "project-model");
    assert_session_model(address, id, "project-model", "chat").await;
    for selector in [
        format!("directory={query}"),
        format!("workspace={}", registered["id"].as_str().unwrap()),
    ] {
        let (status, catalog) = request(
            address,
            "GET",
            &format!("/api/v2/config/providers?{selector}"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{catalog}");
        assert_eq!(catalog["default"]["project-model"], "chat");
        assert_eq!(catalog["default"]["user-model"], "chat");
    }
    let (status, global) = request(address, "GET", "/api/v2/config/providers", None).await;
    assert_eq!(status, 200);
    assert!(global["default"].get("project-model").is_none());
    assert_eq!(global["default"]["user-model"], "additional");
    set_selection(address, id, Value::Null, "project-model", "chat").await;
    // A project selection takes priority over the new personal default.
    let (status, preference) = request(
        address,
        "PUT",
        DEFAULT_MODEL,
        Some(json!({"model":{"provider_id":"user-model","model_id":"local"}})),
    )
    .await;
    assert_eq!(status, 200, "{preference}");
    let (status, personal) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={query}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{personal}");
    assert_session_model(
        address,
        personal["id"].as_str().unwrap(),
        "project-model",
        "chat",
    )
    .await;
    assert_session_model(address, id, "project-model", "chat").await;
    let (status, explicit) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={query}"),
        Some(json!({"model":{"providerID":"user-model","id":"chat"}})),
    )
    .await;
    assert_eq!(status, 200, "{explicit}");
    assert_eq!(explicit["model"]["providerID"], "user-model");
    assert_eq!(explicit["model"]["id"], "chat");
    let (status, cleared) =
        request(address, "PUT", DEFAULT_MODEL, Some(json!({"model": null}))).await;
    assert_eq!(status, 200, "{cleared}");
    let (status, _) = request(
        address,
        "GET",
        &format!("/api/v2/config/providers?directory={query}&workspace=ws_9999"),
        None,
    )
    .await;
    assert_eq!(status, 404);
    std::fs::remove_file(project.join(".cac/settings.local.json")).unwrap();
    // A bound workspace publishes edits through Settings review. Wait for
    // that publication before asserting what a new session should see.
    let catalog = format!("/api/v2/config/providers?directory={query}");
    timeout(DEADLINE, async {
        loop {
            let (status, rows) = request(address, "GET", &catalog, None).await;
            assert_eq!(status, 200);
            if rows["default"].get("project-model").is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("Settings did not publish project deletion");
    let (status, fallback) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={query}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{fallback}");
    assert_eq!(fallback["model"]["providerID"], "user-model");
    assert_eq!(fallback["model"]["id"], "additional");
    // Each case registers a fresh workspace so no earlier catalog read or
    // persisted session can supply the expected selection.
    for (name, expected) in [("shared", "chat"), ("partial", "local")] {
        let root = data.join(name);
        std::fs::create_dir_all(root.join(".cac")).unwrap();
        std::fs::write(
            root.join(".cac/settings.json"),
            r#"{"model":"chat","enterprise":{"providers":{"ignored":{"mainModel":"ignored"}}}}"#,
        )
        .unwrap();
        if name == "partial" {
            std::fs::write(
                root.join(".cac/settings.local.json"),
                r#"{"model":"local"}"#,
            )
            .unwrap();
        }
        let (status, _) = request(
            address,
            "POST",
            "/api/v2/workspaces",
            Some(json!({"cwd":root})),
        )
        .await;
        assert_eq!(status, 200);
        let query: String =
            form_urlencoded::byte_serialize(root.to_str().unwrap().as_bytes()).collect();
        let (status, session) = request(
            address,
            "POST",
            &format!("/api/v2/session?directory={query}"),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(session["model"]["providerID"], "user-model");
        assert_eq!(session["model"]["id"], expected);
        let (_, rows) = request(
            address,
            "GET",
            &format!("/api/v2/config/providers?directory={query}"),
            None,
        )
        .await;
        assert!(
            rows["providers"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["id"] != "ignored")
        );
    }
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn registered_workspace_can_load_the_v2_catalog_after_restart_without_a_session() {
    let data = tempfile::tempdir().unwrap();
    let project = data.path().join("registered-project");
    std::fs::create_dir(&project).unwrap();
    let directory = project.to_str().unwrap();
    let query: String = form_urlencoded::byte_serialize(directory.as_bytes()).collect();
    let catalog = format!("/api/v2/config/providers?directory={query}&refresh=true");
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();

    let (address, stop, server) = start(data.path(), upstream_address).await;
    let (status, deployment_catalog) = request(address, "GET", &catalog, None).await;
    assert_eq!(status, 200, "{deployment_catalog}");
    assert_eq!(deployment_catalog["default"]["first"], "model-a");
    let (status, workspace) = request(
        address,
        "POST",
        "/api/v2/workspaces",
        Some(json!({ "cwd": directory })),
    )
    .await;
    assert_eq!(status, 200, "{workspace}");
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let (address, stop, server) = start(data.path(), upstream_address).await;
    let (status, catalog) = request(address, "GET", &catalog, None).await;
    assert_eq!(status, 200, "{catalog}");
    assert_eq!(catalog["default"]["first"], "model-a");
    let (status, sessions) = request(address, "GET", "/api/v2/session", None).await;
    assert_eq!(status, 200, "{sessions}");
    assert_eq!(sessions, json!([]));

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn restored_session_can_load_the_v2_catalog_for_its_current_directory() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("unregistered-project");
    std::fs::create_dir(&project).unwrap();
    let project_path = project.to_str().unwrap();
    let query: String = form_urlencoded::byte_serialize(project_path.as_bytes()).collect();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_address = upstream.local_addr().unwrap();

    let (address, stop, server) = start(directory.path(), upstream_address).await;
    let (status, session) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={query}"),
        Some(json!({"title": "Catalog restore test"})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let session_id = session["id"].as_str().unwrap();
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let (address, stop, server) = start(directory.path(), upstream_address).await;
    let catalog_path = format!("/api/v2/config/providers?directory={query}");
    let (status, before) = request(address, "GET", &catalog_path, None).await;
    assert_eq!(status, 200, "{before}");

    let messages = format!("/api/v2/session/{session_id}/message");
    let (status, history) = request(address, "GET", &messages, None).await;
    assert_eq!(status, 200, "{history}");

    let (status, unscoped) = request(address, "GET", "/api/v2/config/providers", None).await;
    assert_eq!(status, 200, "{unscoped}");
    let (status, restored) = request(address, "GET", &catalog_path, None).await;
    assert_eq!(status, 200, "{restored}");
    assert_eq!(before, unscoped);
    assert_eq!(restored, unscoped);

    let other: String =
        form_urlencoded::byte_serialize(directory.path().to_str().unwrap().as_bytes()).collect();
    let other_catalog = format!("/api/v2/config/providers?directory={other}");
    let (status, fallback) = request(address, "GET", &other_catalog, None).await;
    assert_eq!(status, 200, "{fallback}");
    assert_eq!(fallback, unscoped);
    for path in [
        format!("{catalog_path}&workspace=missing"),
        format!("/api/v1/models?directory={query}"),
    ] {
        assert_eq!(request(address, "GET", &path, None).await.0, 404, "{path}");
    }

    let database = directory.path().join("db/codeagent.sqlite");
    let db = rusqlite::Connection::open(database).unwrap();
    let workspace_count: i64 = db
        .query_row("SELECT count(*) FROM workspaces", [], |row| row.get(0))
        .unwrap();
    assert_eq!(workspace_count, 0);
    for (id, owner) in [("project-one", "owner-one"), ("project-two", "owner-two")] {
        db.execute(
            "INSERT INTO workspaces (workspace_id, owner_id, root_path, policy_snapshot_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'policy', 'now', 'now')",
            rusqlite::params![id, owner, project_path],
        )
        .unwrap();
    }
    assert_eq!(request(address, "GET", &catalog_path, None).await.0, 404);
    drop(db);

    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn session_switch_routes_v2_inference_and_survives_restart() {
    let directory = tempfile::tempdir().unwrap();
    let (endpoint, upstream, mut received, release) = inference_upstream().await;
    let (address, stop, server, context) =
        start_with_upstream_probe(directory.path(), endpoint).await;
    let session = create_v2_session(address, directory.path(), "first", "model-a").await;
    let in_flight = tokio::spawn(infer(context.clone(), session.clone(), "hold-first", None));
    expect_request(&mut received, "hold-first", "model-a", "key-a").await;
    set_selection(
        address,
        &session,
        json!({"providerID":"second","id":"model-b"}),
        "second",
        "model-b",
    )
    .await;
    release.notify_one();
    timeout(DEADLINE, in_flight).await.unwrap().unwrap();
    assert_inference(
        &context,
        &session,
        &mut received,
        "after-switch",
        None,
        ("model-b", "key-b"),
    )
    .await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let (address, stop, server, context) =
        start_with_upstream_probe(directory.path(), endpoint).await;
    assert_session_model(address, &session, "second", "model-b").await;
    assert_inference(
        &context,
        &session,
        &mut received,
        "after-restart",
        None,
        ("model-b", "key-b"),
    )
    .await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

#[tokio::test]
async fn personal_preference_initializes_only_new_v2_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let (endpoint, upstream, mut received, _) = inference_upstream().await;
    let (address, stop, server, context) =
        start_with_upstream_probe(directory.path(), endpoint).await;
    let before = create_v2_session(address, directory.path(), "first", "model-a").await;
    set_preference(
        address,
        json!({"provider_id":"second","model_id":"model-b"}),
    )
    .await;
    let after = create_v2_session(address, directory.path(), "second", "model-b").await;
    assert_session_model(address, &before, "first", "model-a").await;
    assert_inference(
        &context,
        &before,
        &mut received,
        "existing-session",
        None,
        ("model-a", "key-a"),
    )
    .await;
    assert_inference(
        &context,
        &after,
        &mut received,
        "new-session",
        None,
        ("model-b", "key-b"),
    )
    .await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();

    let (address, stop, server, _context) =
        start_with_upstream_probe(directory.path(), endpoint).await;
    let (status, persisted) = request(address, "GET", DEFAULT_MODEL, None).await;
    assert_eq!(status, 200, "{persisted}");
    assert_eq!(
        persisted["model"],
        json!({"provider_id":"second","model_id":"model-b"})
    );
    set_preference(address, Value::Null).await;
    assert_session_model(address, &after, "second", "model-b").await;
    create_v2_session(address, directory.path(), "first", "model-a").await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

#[tokio::test]
async fn explicit_v2_model_target_and_restored_default_route_inference() {
    let directory = tempfile::tempdir().unwrap();
    let (endpoint, upstream, mut received, _) = inference_upstream().await;
    let (address, stop, server, context) =
        start_with_upstream_probe(directory.path(), endpoint).await;
    let session = create_v2_session(address, directory.path(), "first", "model-a").await;
    assert_inference(
        &context,
        &session,
        &mut received,
        "explicit-model",
        Some(("second", "model-b")),
        ("model-b", "key-b"),
    )
    .await;
    assert_session_model(address, &session, "first", "model-a").await;
    assert_inference(
        &context,
        &session,
        &mut received,
        "saved-model",
        None,
        ("model-a", "key-a"),
    )
    .await;
    set_preference(
        address,
        json!({"provider_id":"second","model_id":"model-b"}),
    )
    .await;
    for _ in 0..2 {
        set_selection(address, &session, Value::Null, "second", "model-b").await;
    }
    assert_inference(
        &context,
        &session,
        &mut received,
        "restored-default",
        None,
        ("model-b", "key-b"),
    )
    .await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

async fn inference_upstream() -> (
    SocketAddr,
    JoinHandle<()>,
    mpsc::UnboundedReceiver<(String, String, String)>,
    Arc<Notify>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (requests, received) = mpsc::unbounded_channel();
    let resume = Arc::new(Notify::new());
    let router = Router::new()
        .route("/v1/chat/completions", post(complete))
        .with_state(Upstream {
            requests,
            resume: resume.clone(),
        });
    let upstream = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, upstream, received, resume)
}

async fn create_v2_session(
    address: SocketAddr,
    directory: &Path,
    provider: &str,
    model: &str,
) -> String {
    let query: String =
        form_urlencoded::byte_serialize(directory.to_str().unwrap().as_bytes()).collect();
    let (status, session) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={query}"),
        Some(json!({"title":"Model routing regression"})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["model"], json!({"providerID":provider,"id":model}));
    session["id"].as_str().unwrap().to_owned()
}

async fn set_preference(address: SocketAddr, model: Value) {
    let (status, response) =
        request(address, "PUT", DEFAULT_MODEL, Some(json!({"model": model}))).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["model"], model);
    assert_eq!(
        response["deployment_default"],
        json!({"provider_id":"first","model_id":"model-a"})
    );
}

async fn set_selection(
    address: SocketAddr,
    session: &str,
    selection: Value,
    provider: &str,
    model: &str,
) {
    let (status, response) = request(
        address,
        "PATCH",
        &format!("/api/v2/session/{session}"),
        Some(json!({"model": selection})),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["id"], session);
    assert_eq!(response["model"], json!({"providerID":provider,"id":model}));
}

async fn infer(
    context: PluginRunContext,
    session: String,
    text: &'static str,
    model: Option<(&'static str, &'static str)>,
) {
    use model_access_contracts::inference::{
        AdapterCall, AdapterMessage, CallPurpose, MessageContent, ModelTargetOptions,
        PrepareCallOptions, Role,
    };
    context
        .get::<LlmRuntimeService>()
        .unwrap()
        .call_async(|service, _| async move {
            let mut call = CallContext::new(
                text.into(),
                text.into(),
                Instant::now() + DEADLINE,
                "test-model-probe".into(),
            );
            call.session_id = Some(session.into());
            let api = service.bind(call.clone(), None).unwrap();
            let options = model.map(|(provider, model)| PrepareCallOptions {
                target: Some(ModelTargetOptions {
                    route: Some(provider.into()),
                    model_id: Some(model.into()),
                }),
                controls: None,
            });
            let prepared = SessionModelFallback::Initial
                .scope(&call, api.prepare_call(options, None))
                .await
                .unwrap();
            prepared
                .complete(AdapterCall {
                    messages: vec![AdapterMessage {
                        role: Role::User,
                        content: MessageContent::Text(text.into()),
                    }],
                    system: vec![],
                    tools: vec![],
                    metadata: Default::default(),
                    purpose: CallPurpose::Primary,
                    budget: None,
                    task_budget: None,
                    signal: Default::default(),
                })
                .await
                .unwrap();
        })
        .await
        .unwrap();
}

async fn assert_inference(
    context: &PluginRunContext,
    session: &str,
    received: &mut mpsc::UnboundedReceiver<(String, String, String)>,
    text: &'static str,
    model: Option<(&'static str, &'static str)>,
    expected: (&str, &str),
) {
    timeout(
        DEADLINE,
        infer(context.clone(), session.to_owned(), text, model),
    )
    .await
    .unwrap();
    expect_request(received, text, expected.0, expected.1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn global_config_sdk_receives_changes_from_both_model_endpoints() {
    use codeagent_sdk::{ClientOptions, EventData, SseOptions, v2::create_code_agent_client_data};
    use futures_util::StreamExt;
    let directory = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (address, stop, mut server) = start(directory.path(), upstream.local_addr().unwrap()).await;
    let mut options = ClientOptions::new(format!("http://{address}"), "fixture", "key");
    options.auth_token = Some(AUTH.into());
    options.timeout = Some(DEADLINE);
    let client = create_code_agent_client_data(options).await.unwrap();
    let sse = SseOptions {
        initial_retry: Duration::from_millis(100),
        max_retry_delay: Duration::from_secs(1),
        ..Default::default()
    };
    let mut stream = client.global_event(None, sse).await.unwrap();
    // The first read also waits for the local service to finish cold startup.
    // Do not write until the SDK has received the actual server.connected frame.
    let connected = tokio::select! {
        result = &mut server => panic!("service exited before subscription: {result:?}"),
        item = timeout(Duration::from_secs(30), stream.next()) =>
            item.expect("timed out waiting for server.connected").unwrap().unwrap(),
    };
    assert!(matches!(connected, EventData::Json(value)
        if value["type"] == "server.connected" && value["properties"]["epoch"].is_string()));

    // A project change stays local. The first global notification below must be
    // the new model, even when the project and the service share an SDK client.
    let project = tempfile::tempdir().unwrap();
    let query = codeagent_sdk::types::requests::config::ConfigUpdateQuery {
        workspace: None,
        directory: Some(project.path().to_str().unwrap().into()),
    };
    let patch = serde_json::from_value(json!({"promptSuggestionEnabled":false})).unwrap();
    let view = client.config_update(Some(&query), &patch).await.unwrap();
    assert_eq!(
        serde_json::to_value(view).unwrap()["promptSuggestionEnabled"],
        false
    );
    let file = project.path().join(".cac/settings.json");
    let saved: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(saved["promptSuggestionEnabled"], false);

    let patch = serde_json::from_value(json!({"model":"second/model-b"})).unwrap();
    let receipt = client.global_config_update(&patch).await.unwrap();
    assert_eq!(
        serde_json::to_value(receipt).unwrap()["model"],
        "second/model-b"
    );
    for expected in ["second/model-b", ""] {
        if expected.is_empty() {
            let (status, response) =
                request(address, "PUT", DEFAULT_MODEL, Some(json!({"model":null}))).await;
            assert_eq!(status, 200, "{response}");
        }
        let update = timeout(DEADLINE, async {
            loop {
                if let EventData::Known(event) = stream.next().await.unwrap().unwrap() {
                    let event = serde_json::to_value(event).unwrap();
                    if event["payload"]["type"] == "global.config.updated" {
                        break event;
                    }
                }
            }
        })
        .await
        .expect("SDK should decode the global configuration event");
        assert_eq!(update.get("directory"), Some(&Value::Null));
        let properties = &update["payload"]["properties"];
        assert_eq!(properties["patch"], json!({"model":expected}));
        let read = client.global_config_get().await.unwrap();
        assert_eq!(properties["info"], serde_json::to_value(read).unwrap());
    }
    drop(stream);
    drop(client);
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

async fn start(
    directory: &Path,
    upstream: SocketAddr,
) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let service = LocalService::open(directory, "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server =
        tokio::spawn(
            service.serve_with_model_catalog(catalog_config(upstream), gateway, async {
                let _ = stopped.await;
            }),
        );
    (address, stop, server)
}

fn catalog_config(upstream: SocketAddr) -> CatalogConfig<LoopbackModelProvider> {
    CatalogConfig {
        default: ModelRef {
            provider_id: Some("first".into()),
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
    let (observed_input, observed_model, observed_bearer) = timeout(DEADLINE, requests.recv())
        .await
        .expect("loopback provider did not receive inference")
        .unwrap();
    assert_eq!(observed_input, input);
    assert_eq!(observed_model, model);
    assert!(
        observed_bearer == format!("Bearer {key}"),
        "wrong fixture credential for selected provider"
    );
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

#[path = "../support/catalog_contributor.rs"]
mod catalog_contributor;

#[tokio::test]
async fn v2_catalog_merges_visible_contributions_after_refresh() {
    use catalog_contributor::{FakeCatalogPlugin, MODEL, PROVIDER};
    const CATALOG: &str = "/api/v2/config/providers";
    let home = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut service = LocalService::open(home.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    service
        .mount_plugin("fixture-catalog-source".into(), FakeCatalogPlugin(None), ())
        .await
        .unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(
        catalog_config(upstream.local_addr().unwrap()),
        gateway,
        async {
            let _ = stopped.await;
        },
    ));

    let (status, baseline) = request(address, "GET", CATALOG, None).await;
    assert_eq!(status, 200, "{baseline}");
    assert!(baseline.get("catalog_status").is_none());
    assert!(baseline.get("hidden_status").is_none());

    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(format!(
        "GET /api/v2/global/event HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nAccept: text/event-stream\r\n\r\n"
    ).as_bytes()).await.unwrap();
    let mut event_bytes = Vec::new();
    timeout(DEADLINE, async {
        while !event_bytes.windows(4).any(|s| s == b"\r\n\r\n") {
            assert!(stream.read_buf(&mut event_bytes).await.unwrap() > 0);
        }
    })
    .await
    .unwrap();
    assert!(String::from_utf8_lossy(&event_bytes).starts_with("HTTP/1.1 200"));

    let (status, result) = request(address, "GET", &format!("{CATALOG}?refresh=true"), None).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["catalog_status"], "ready");
    assert!(result.get("hidden_status").is_none());
    assert!(result["default"].is_object());
    let item = result["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == PROVIDER)
        .unwrap();
    assert_eq!(item["models"][MODEL]["load"], 2);
    assert_eq!(item["models"][MODEL]["max_context_tokens"], 4096.0);
    assert_eq!(item["models"][MODEL]["max_input_tokens"], 3072.0);
    assert!(item["models"].get("missing").is_none());
    // 旧同步来源仍通过统一的 providers.refreshed 事件通知。
    timeout(DEADLINE, async {
        loop {
            let frames = String::from_utf8_lossy(&event_bytes);
            if frames.contains("\"type\":\"providers.refreshed\"") {
                break;
            }
            assert!(stream.read_buf(&mut event_bytes).await.unwrap() > 0);
        }
    })
    .await
    .unwrap();

    let (status, reloaded) = request(address, "GET", CATALOG, None).await;
    assert_eq!(status, 200, "{reloaded}");
    assert_eq!(reloaded, result);
    let (status, legacy) = request(address, "GET", "/api/v1/config/providers", None).await;
    assert_eq!(status, 200, "{legacy}");
    assert_eq!(legacy, reloaded);

    let (status, _) = request(address, "GET", &format!("{CATALOG}?refresh=true"), None).await;
    assert_eq!(status, 200);
    timeout(DEADLINE, async {
        while String::from_utf8_lossy(&event_bytes)
            .matches("\"type\":\"providers.refreshed\"")
            .count()
            < 2
        {
            assert!(stream.read_buf(&mut event_bytes).await.unwrap() > 0);
        }
    })
    .await
    .unwrap();

    drop(stream);
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn host_handler_can_authorize_a_catalog_query_through_the_public_api() {
    use axum::extract::Query;
    use core_bootstrap::{ModelCatalogQuery, ServerState};

    let state = ServerState::with_auth_token(AUTH);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {AUTH}").parse().unwrap(),
    );
    let uri = "/catalog-extension?refresh=true".parse().unwrap();
    let authorized = state
        .authorize_model_catalog_query(headers, Query::<ModelCatalogQuery>::try_from_uri(&uri))
        .await
        .unwrap();
    assert!(authorized.scope().is_none());
    assert!(authorized.refresh());
}

/// BeforeTurnStart 在 Cordis 回调里同步读取子会话模型，不能等同一队列完成元数据写入。
#[test]
fn background_default_model_does_not_block_parent_inference() {
    // 回归时 block_in_place 可能永远不返回，限制 runtime 关闭的等待时间。
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        timeout(
            DEADLINE * 3,
            tokio::spawn(background_default_model_and_parent_inference()),
        )
        .await
    });
    runtime.shutdown_timeout(Duration::from_secs(1));
    result.expect("background model selection stalled").unwrap();
}

async fn background_default_model_and_parent_inference() {
    use subagent_contracts::{
        SubagentService,
        subagent::{CallerContext, DispatchInput, DispatchResult, RunMode},
    };
    let home = tempfile::tempdir().unwrap();
    let (endpoint, upstream, mut requests, _) = inference_upstream().await;
    let (address, stop, server, context) = start_with_upstream_probe(home.path(), endpoint).await;
    let parent = create_v2_session(address, home.path(), "first", "model-a").await;
    let caller = CallerContext {
        session_id: parent.clone().into(),
        agent_id: "main".into(),
        ..Default::default()
    };
    let dispatch = context
        .context()
        .root()
        .get::<SubagentService>()
        .unwrap()
        .call_async(move |service, _| async move {
            service
                .subagent
                .dispatch(
                    DispatchInput {
                        description: "model selection regression".into(),
                        task_prompt: "child-probe".into(),
                        run_mode: Some(RunMode::Background),
                        ..Default::default()
                    },
                    caller,
                )
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(dispatch, DispatchResult::Background(_)));
    expect_request(&mut requests, "child-probe", "model-a", "key-a").await;

    // 再走父会话的选模和推理，确认子会话没有阻塞其他会话的读写。
    assert_session_model(address, &parent, "first", "model-a").await;
    assert_inference(
        &context,
        &parent,
        &mut requests,
        "parent-next",
        None,
        ("model-a", "key-a"),
    )
    .await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    upstream.abort();
}

#[tokio::test]
async fn explicit_model_choice_is_scoped_to_project_and_preserves_restored_sessions() {
    let Some(root) = isolated_settings_root() else {
        return;
    };
    let user = root.join("settings.json");
    let project = root.join("workspace");
    std::fs::create_dir_all(&project).unwrap();
    let local = project.join(".cac/settings.local.json");
    let shared = project.join(".cac/settings.json");
    std::fs::create_dir_all(shared.parent().unwrap()).unwrap();
    let shared_contents = r#"{"unrelated":"project-shared"}"#;
    std::fs::write(&shared, shared_contents).unwrap();
    let provider = |model: &str| json!({"protocol":"openai","apiBaseUrl":"https://127.0.0.1:1/v1","apiKey":"fixture","mainModel":model});
    let initial = json!({"provider":"first","model":"a","enterprise":{"providers":{"first":provider("a"),"second":provider("b")}}});
    std::fs::write(&user, initial.to_string()).unwrap();
    let open = || async {
        let service = LocalService::open(root.as_path(), "127.0.0.1:0".parse().unwrap(), AUTH)
            .await
            .unwrap();
        let address = service.local_addr().unwrap();
        let gateway = service.artifact_gateway();
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(service.serve_with_settings_models(gateway, async {
            let _ = stopped.await;
        }));
        (address, stop, server)
    };
    let (address, stop, server) = open().await;
    let (status, ws) = request(
        address,
        "POST",
        "/api/v2/workspaces",
        Some(json!({"cwd":project})),
    )
    .await;
    assert_eq!(status, 200, "{ws}");
    let dir: String =
        form_urlencoded::byte_serialize(project.to_str().unwrap().as_bytes()).collect();
    let create = format!("/api/v2/session?directory={dir}");
    let first = json!({"providerID":"first","id":"a"});
    let second = json!({"providerID":"second","id":"b"});
    let (status, session) = request(address, "POST", &create, Some(json!({"model":first}))).await;
    assert_eq!(status, 200, "{session}");
    let id = session["id"].as_str().unwrap();
    let patch = format!("/api/v2/session/{id}");
    let load =
        |file: &Path| serde_json::from_slice::<Value>(&std::fs::read(file).unwrap()).unwrap();
    assert!(session["metadata"].get("model_sync").is_none());
    for body in [json!({"title":"kept"}), json!({"model":null})] {
        let (status, reply) = request(address, "PATCH", &patch, Some(body)).await;
        assert_eq!(status, 200, "{reply}");
        assert!(reply["metadata"].get("model_sync").is_none());
    }
    for bad in [
        json!({"model":second,"title":"ignored"}),
        json!({"model":{"providerID":"second","id":"missing"}}),
    ] {
        assert_eq!(request(address, "PATCH", &patch, Some(bad)).await.0, 400);
    }
    assert_eq!(load(&user), initial);
    assert!(!local.exists());
    assert!(request(address, "GET", DEFAULT_MODEL, None).await.1["model"].is_null());
    // A plain model PATCH must save the choice without another prompt.
    let (status, reply) = request(address, "PATCH", &patch, Some(json!({"model":second}))).await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["model"], second);
    assert_eq!(
        reply["metadata"]["model_sync"],
        json!({"preference":false,"user":false,"project":true}),
        "{reply}"
    );
    assert_eq!(load(&user), initial);
    assert_eq!(load(&local)["model"], "b");
    assert_eq!(load(&local)["provider"], "second");
    let (status, catalog) = request(
        address,
        "GET",
        &format!("/api/v2/config/providers?directory={dir}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{catalog}");
    assert_eq!(catalog["default"]["default"], "second");
    assert_eq!(catalog["default"]["second"], "b");
    assert!(request(address, "GET", DEFAULT_MODEL, None).await.1["model"].is_null());
    let (_, new) = request(address, "POST", &create, Some(json!({}))).await;
    assert_eq!(new["model"], second);

    let (status, from_user) = request(address, "POST", "/api/v2/session", Some(json!({}))).await;
    assert_eq!(status, 200, "{from_user}");
    assert_eq!(from_user["model"], first);
    // A fresh project starts from the original default while the first uses b.
    let other_root = root.join("second-project");
    std::fs::create_dir_all(other_root.join(".cac")).unwrap();
    let other_local = other_root.join(".cac/settings.local.json");
    std::fs::write(&other_local, r#"{"customKey":"keep"}"#).unwrap();
    let (status, ws) = request(
        address,
        "POST",
        "/api/v2/workspaces",
        Some(json!({"cwd":other_root})),
    )
    .await;
    assert_eq!(status, 200, "{ws}");
    let other_dir: String =
        form_urlencoded::byte_serialize(other_root.to_str().unwrap().as_bytes()).collect();
    let (status, another) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={other_dir}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{another}");
    assert_eq!(another["model"], first);
    let another_id = another["id"].as_str().unwrap();

    // Welcome screen flow: create initializes the session only. An explicit
    // PATCH of the same value must promote it even without another model change.
    let (status, other) = request(address, "POST", &create, Some(json!({"model":first}))).await;
    assert_eq!(status, 200, "{other}");
    assert_eq!(other["model"], first);
    assert!(other["metadata"].get("model_sync").is_none());
    assert_eq!(load(&user), initial);
    assert_eq!(load(&local)["model"], "b");
    let other_id = other["id"].as_str().unwrap();
    let other_path = format!("/api/v2/session/{other_id}");
    let (status, promoted) =
        request(address, "PATCH", &other_path, Some(json!({"model":first}))).await;
    assert_eq!(status, 200, "{promoted}");
    assert_eq!(
        promoted["metadata"]["model_sync"],
        json!({"preference":false,"user":false,"project":true})
    );
    for file in [&user, &local] {
        let doc = load(file);
        assert_eq!(doc["model"], "a");
        assert_eq!(doc["provider"], "first");
    }
    // The caller cannot redirect a PATCH to another project via the query.
    let other_patch = format!("/api/v2/session/{another_id}?directory={dir}");
    // An external edit awaiting review must not be overwritten or roll back the session.
    let previous = std::fs::read(&user).unwrap();
    std::fs::write(&user, "{invalid").unwrap();
    let (status, partial) = request(
        address,
        "PATCH",
        &other_patch,
        Some(json!({"model":second})),
    )
    .await;
    assert_eq!(status, 200, "{partial}");
    assert_eq!(
        partial["metadata"]["model_sync"],
        json!({"preference":false,"user":false,"project":true}),
        "{partial}"
    );
    assert_eq!(std::fs::read_to_string(&user).unwrap(), "{invalid");
    assert_eq!(load(&local)["model"], "a");
    assert_eq!(load(&other_local)["model"], "b");
    assert_eq!(load(&other_local)["customKey"], "keep");
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), shared_contents);
    assert!(load(&other_local).get("enterprise").is_none());
    assert_session_model(address, another_id, "second", "b").await;
    std::fs::write(&user, previous).unwrap();
    let (status, repaired) = request(
        address,
        "PATCH",
        &other_patch,
        Some(json!({"model":second})),
    )
    .await;
    assert_eq!(status, 200, "{repaired}");
    assert_eq!(
        repaired["metadata"]["model_sync"]["user"], false,
        "{repaired}"
    );
    assert_eq!(load(&user), initial);
    let (_, new) = request(address, "POST", &create, Some(json!({}))).await;
    assert_eq!(new["model"], first, "project overrides personal");
    let (status, saved) = request(address, "GET", &format!("/api/v2/session/{id}"), None).await;
    assert_eq!(status, 200);
    assert!(saved["metadata"].get("model_sync").is_none());
    assert_session_model(address, id, "second", "b").await;
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
    let (address, stop, server) = open().await;
    assert_session_model(address, other_id, "first", "a").await;
    assert_session_model(address, id, "second", "b").await;
    let (_, new) = request(address, "POST", &create, Some(json!({}))).await;
    assert_eq!(new["model"], first);
    let (_, other_new) = request(
        address,
        "POST",
        &format!("/api/v2/session?directory={other_dir}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(other_new["model"], second);
    let (status, catalog) = request(
        address,
        "GET",
        &format!("/api/v2/config/providers?directory={other_dir}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{catalog}");
    assert_eq!(catalog["default"]["default"], "second");
    assert_eq!(catalog["default"]["second"], "b");
    assert_eq!(load(&user), initial);
    assert!(request(address, "GET", DEFAULT_MODEL, None).await.1["model"].is_null());
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn pending_contributor_signals_each_successful_phase_only_after_publication() {
    use catalog_contributor::{FakeCatalogPlugin, PendingSource};
    use core_contracts::{
        CatalogRefreshOutcome::{Failed, Success},
        CatalogRefreshPhase::{AuxiliaryReady, CatalogReady},
    };
    const LIST: &str = "/api/v2/config/providers";
    const FORCE: &str = "/api/v2/config/providers?refresh=true";
    let home = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut service = LocalService::open(home.path(), "127.0.0.1:0".parse().unwrap(), AUTH)
        .await
        .unwrap();
    let address = service.local_addr().unwrap();
    let source = Arc::new(PendingSource::default());
    service
        .mount_plugin(
            "pending-source".into(),
            FakeCatalogPlugin(Some(source.clone())),
            (),
        )
        .await
        .unwrap();
    let gateway = service.artifact_gateway();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(service.serve_with_model_catalog(
        catalog_config(upstream.local_addr().unwrap()),
        gateway,
        async {
            let _ = stopped.await;
        },
    ));
    assert_eq!(request(address, "GET", LIST, None).await.1["load"], 0);
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(format!("GET /api/v2/global/event HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nAccept: text/event-stream\r\n\r\n").as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    async fn read_until(stream: &mut TcpStream, bytes: &mut Vec<u8>, pattern: &str, count: usize) {
        while String::from_utf8_lossy(bytes).matches(pattern).count() < count {
            assert!(stream.read_buf(bytes).await.unwrap() > 0);
        }
    }
    timeout(DEADLINE, read_until(&mut stream, &mut bytes, "\r\n\r\n", 1))
        .await
        .unwrap();
    const FINISHED: &str = "\"type\":\"providers.refreshed\"";
    const CHANGED: &str = "\"type\":\"catalog.model.updated\"";
    let quiet = std::time::Duration::from_millis(180);
    let (status, initial) = request(address, "GET", FORCE, None).await;
    assert_eq!(status, 200);
    assert_eq!(initial["load"], 0);
    assert!(
        timeout(quiet, read_until(&mut stream, &mut bytes, FINISHED, 1))
            .await
            .is_err()
    );
    source.publish_catalog();
    source.publish_catalog();
    timeout(DEADLINE, read_until(&mut stream, &mut bytes, CHANGED, 1))
        .await
        .unwrap();
    assert_eq!(request(address, "GET", LIST, None).await.1["load"], 1);
    assert!(!String::from_utf8_lossy(&bytes).contains(FINISHED));
    source.finish(CatalogReady, Success);
    timeout(DEADLINE, read_until(&mut stream, &mut bytes, FINISHED, 1))
        .await
        .unwrap();
    source.finish(CatalogReady, Success);
    assert!(
        timeout(quiet, read_until(&mut stream, &mut bytes, FINISHED, 2))
            .await
            .is_err()
    );
    source.finish(AuxiliaryReady, Success);
    timeout(DEADLINE, read_until(&mut stream, &mut bytes, FINISHED, 2))
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&bytes).matches(CHANGED).count(), 1);
    assert_eq!(request(address, "GET", FORCE, None).await.0, 200);
    source.finish(CatalogReady, Failed);
    assert!(
        timeout(quiet, read_until(&mut stream, &mut bytes, FINISHED, 3))
            .await
            .is_err()
    );
    assert_eq!(request(address, "GET", FORCE, None).await.0, 200);
    source.finish(CatalogReady, Success);
    timeout(DEADLINE, read_until(&mut stream, &mut bytes, FINISHED, 3))
        .await
        .unwrap();
    source.finish(AuxiliaryReady, Failed);
    assert!(
        timeout(quiet, read_until(&mut stream, &mut bytes, FINISHED, 4))
            .await
            .is_err()
    );
    drop(stream);
    stop.send(()).unwrap();
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}
