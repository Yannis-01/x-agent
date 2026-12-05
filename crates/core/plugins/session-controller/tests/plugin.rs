//! 通过真实 HTTP 服务在进程内请求三条路由，检验路由注册、会话可见性与代次退役。

use agent_runtime_contracts::execution_and_scheduling::{
    AbortDisposition, AbortReceipt, AgentError, AgentIdentity, AgentOptions, AgentSnapshot,
    AgentState, AgentStatus, LoopStatus, ModelRef, Prompt, PromptPart, RunAgentReceipt,
    RunDisposition, RuntimeLifecycle, ShutdownMode, SubmissionId, SubmissionOutcome,
    SubmissionReport, ToolPolicy, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeApi, AgentRuntimeService,
};
use axum::{Router, body::Body, extract::Request, http::StatusCode, response::Response};
use cordis_plugin_sdk::{
    FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility,
    sdk::PropertyContextExt,
};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use futures_util::future::BoxFuture;
use std::{convert::Infallible, io, sync::Arc};
use tower::ServiceExt;

const SESSION: &str = "session-1";
const PROMPT_PATH: &str = "/api/v2/session/session-1/prompt_async";
const ABORT_PATH: &str = "/api/v2/session/session-1/abort";
const OTHER_SESSION_ABORT_PATH: &str = "/api/v2/session/session-2/abort";
const STATUS_PATH: &str = "/api/v2/session/status";

/// 记录收到的请求并返回固定结果的 Runtime 替身；克隆之间共享同一份记录。
struct FakeRuntime {
    runs: Arc<std::sync::Mutex<Vec<(String, Prompt, AgentOptions)>>>,
    aborts: Arc<std::sync::Mutex<Vec<String>>>,
    snapshots: Arc<std::sync::Mutex<Vec<AgentSnapshot>>>,
    list_error: Option<AgentError>,
    run_error: Option<AgentError>,
    abort_disposition: AbortDisposition,
}

impl Clone for FakeRuntime {
    fn clone(&self) -> Self {
        Self {
            runs: Arc::clone(&self.runs),
            aborts: Arc::clone(&self.aborts),
            snapshots: Arc::clone(&self.snapshots),
            list_error: self.list_error,
            run_error: self.run_error,
            abort_disposition: self.abort_disposition,
        }
    }
}

impl FakeRuntime {
    fn new() -> Self {
        Self {
            runs: Arc::new(std::sync::Mutex::new(Vec::new())),
            aborts: Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshots: Arc::new(std::sync::Mutex::new(Vec::new())),
            list_error: None,
            run_error: None,
            abort_disposition: AbortDisposition::NotRunning,
        }
    }
}

impl AgentRuntimeApi for FakeRuntime {
    fn run_agent<'a>(
        &'a self,
        request: agent_runtime_contracts::execution_and_scheduling::RunAgentRequest,
    ) -> BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(async move {
            self.runs.lock().expect("runs lock").push((
                request.session_id.to_string(),
                request.prompt,
                request.agent_options,
            ));
            if let Some(error) = self.run_error {
                return Err(error);
            }
            Ok(RunAgentReceipt {
                submission_id: "submission-1".into(),
                instance_id: "instance-1".into(),
                disposition: RunDisposition::Started {
                    run_id: "run-1".into(),
                },
            })
        })
    }

    fn wait_submission<'a>(
        &'a self,
        _session_id: &'a SessionId,
        submission_id: &'a SubmissionId,
    ) -> BoxFuture<'a, Result<SubmissionReport, AgentError>> {
        Box::pin(async move {
            Ok(SubmissionReport {
                submission_id: submission_id.clone(),
                run_id: None,
                outcome: SubmissionOutcome::CancelledBeforeStart,
                abort_requested: false,
                errors: Vec::new(),
            })
        })
    }
    fn status(&self, session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        self.snapshots
            .lock()
            .expect("snapshots lock")
            .iter()
            .find(|snapshot| &snapshot.identity.session_id == session_id)
            .cloned()
            .ok_or(AgentError::NotFound)
    }

    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        if let Some(error) = self.list_error {
            return Err(error);
        }
        Ok(self.snapshots.lock().expect("snapshots lock").clone())
    }

    fn abort<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(async move {
            self.aborts
                .lock()
                .expect("aborts lock")
                .push(session_id.to_string());
            Ok(AbortReceipt {
                instance_id: "instance-1".into(),
                run_id: None,
                disposition: self.abort_disposition,
            })
        })
    }

    fn dispose<'a>(&'a self, _session_id: &'a SessionId) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move { Ok(()) })
    }

    fn shutdown<'a>(&'a self, _mode: ShutdownMode) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move { Ok(()) })
    }

    fn lifecycle(&self) -> RuntimeLifecycle {
        RuntimeLifecycle::Open
    }
}

/// 向宿主发布 Runtime 替身。
struct Dependencies;

impl Plugin for Dependencies {
    type Config = FakeRuntime;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.session_controller.dependencies"
    }

    fn prepare(&self, runtime: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(runtime)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, runtime: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(AgentRuntimeService {
            api: Box::new(runtime.clone()),
        }))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 带插件路由、未启动监听的宿主路由器。
struct Host {
    host: Runtime,
    runtime: Arc<FakeRuntime>,
    router: Router,
}

/// 以默认替身启动宿主：Runtime 正常受理。
async fn start() -> Host {
    start_with(FakeRuntime::new()).await
}

async fn start_with(runtime: FakeRuntime) -> Host {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context = host.context();
    let runtime = Arc::new(runtime);
    let http = context
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind(
                "127.0.0.1:0".parse().expect("valid loopback address"),
            )
            .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    context
        .plugin(Dependencies, (*runtime).clone())
        .await
        .expect("dependency plugin");
    let router = context
        .reflect()
        .get::<codeagent_plugin_http_server::HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    Host {
        host,
        runtime,
        router,
    }
}

impl Host {
    async fn mount(&self) -> cordis_plugin_sdk::FiberHandle {
        let context = self.host.context();
        let plugin = context
            .plugin(
                codeagent_plugin_session_controller::SessionControllerPlugin,
                (),
            )
            .await
            .expect("session controller plugin");
        plugin.ready().await.expect("session controller ready");
        assert_eq!(plugin.state().state, FiberState::Active);
        plugin
    }

    async fn send(&self, method: axum::http::Method, uri: &str, body: &str) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_owned()))
            .expect("valid request");
        request.extensions_mut().insert(RequestPrincipal::Launcher);
        self.router
            .clone()
            .oneshot(request)
            .await
            .expect("route answers")
    }
}

async fn body_json(response: Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

fn prompt_body(text: &str) -> String {
    serde_json::json!({ "parts": [{ "type": "text", "text": text }] }).to_string()
}

fn prompt_body_with_model(text: &str, provider: &str, model: &str) -> String {
    serde_json::json!({
        "parts": [{ "type": "text", "text": text }],
        "model": { "providerID": provider, "modelID": model },
    })
    .to_string()
}

/// 构造一份实例快照；`status` 即 Runtime 由实例事实与 Run/Loop 算出的 idle/busy。
fn snapshot(session: &str, status: VisibilityStatus) -> AgentSnapshot {
    AgentSnapshot {
        identity: AgentIdentity {
            runtime_id: "runtime-test".into(),
            session_id: SessionId::from(session),
            agent_instance_id: format!("{session}-instance").into(),
        },
        agent_state: AgentState {
            status,
            loop_status: LoopStatus::Idle,
            agent_status: AgentStatus::Idle,
        },
    }
}

#[tokio::test]
async fn prompt_async_accepts_input() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &prompt_body("hello"))
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let receipt: core_wire::responses::prompt::AcceptedPromptResponse =
        serde_json::from_value(body_json(response).await)
            .expect("body is an accepted prompt response");
    assert_eq!(
        receipt.status,
        core_wire::responses::prompt::AcceptedPromptResponseStatus::Started
    );
    assert_eq!(receipt.session_id, SESSION);
    assert_eq!(receipt.prompt_id, "run-1");
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (session, prompt, options) = &runs[0];
    assert_eq!(runs.len(), 1);
    assert_eq!(session, SESSION);
    assert_eq!(
        prompt,
        &Prompt {
            text: "hello".to_owned(),
            parts: vec![PromptPart::Text {
                text: "hello".to_owned(),
            }],
        }
    );
    assert_eq!(options.agent_name, "main");
    assert!(options.agent_type.is_empty());
    assert!(options.tool_policy.is_none());
    assert!(
        options.model.is_none(),
        "a request without a model must leave it unset"
    );
}

/// 请求体里的模型必须原样进入实例配置，Runtime 再按该模型发起推理。
#[tokio::test]
async fn prompt_async_forwards_the_requested_model_to_the_runtime() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_model("hello", "provider", "model"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (_, _, options) = &runs[0];
    assert_eq!(
        options.model,
        Some(ModelRef::new("provider", "model")),
        "the requested model must reach the runtime unchanged"
    );
}

#[tokio::test]
async fn prompt_async_rejects_empty_input_without_reaching_the_runtime() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &prompt_body("  "))
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(response).await["code"], "validation");
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());
}

#[tokio::test]
async fn oversized_input_is_rejected_before_reaching_the_runtime() {
    let host = start().await;
    host.mount().await;
    let text = "x".repeat(codeagent_plugin_session_controller::MAX_PROMPT_BYTES);
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &prompt_body(&text))
        .await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());
}

#[tokio::test]
async fn malformed_input_is_rejected_without_echoing_its_content() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            r#"{"parts":"client-sent-value","unknownField":"client-sent-value"}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = body_json(response).await;
    assert_eq!(body["code"], "validation");
    assert_eq!(body["detail"], "invalid JSON request body");
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());
}

#[tokio::test]
/// 路由不再核对会话：会话由 Runtime 获取，不存在时创建。
async fn any_session_id_reaches_the_runtime_for_both_routes() {
    let host = start().await;
    host.mount().await;
    let prompt = host
        .send(
            axum::http::Method::POST,
            "/api/v2/session/session-2/prompt_async",
            &prompt_body("hello"),
        )
        .await;
    assert_eq!(prompt.status(), StatusCode::ACCEPTED);
    assert_eq!(
        host.runtime.runs.lock().expect("runs lock").len(),
        1,
        "the input must reach the runtime"
    );
    let abort = host
        .send(axum::http::Method::POST, OTHER_SESSION_ABORT_PATH, "")
        .await;
    assert_eq!(abort.status(), StatusCode::OK);
    assert_eq!(
        host.runtime.aborts.lock().expect("aborts lock").as_slice(),
        ["session-2"]
    );
}

#[tokio::test]
async fn requests_without_a_principal_are_refused() {
    let host = start().await;
    host.mount().await;
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri(PROMPT_PATH)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(prompt_body("hello")))
        .expect("valid request");
    let response = host
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());
}

#[tokio::test]
async fn abort_reports_an_inactive_session_as_not_accepted() {
    let host = start().await;
    host.mount().await;
    let response = host.send(axum::http::Method::POST, ABORT_PATH, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await, serde_json::Value::Bool(false));
    let aborts = host.runtime.aborts.lock().expect("aborts lock");
    assert_eq!(aborts.as_slice(), [SESSION.to_owned()]);
}

#[tokio::test]
async fn retirement_removes_both_routes() {
    let host = start().await;
    let plugin = host.mount().await;
    let before = host.send(axum::http::Method::POST, ABORT_PATH, "").await;
    assert_eq!(before.status(), StatusCode::OK);
    tokio::time::timeout(std::time::Duration::from_secs(3), plugin.dispose())
        .await
        .expect("retirement finishes")
        .expect("retirement succeeds");
    let after = host.send(axum::http::Method::POST, ABORT_PATH, "").await;
    assert_eq!(after.status(), StatusCode::NOT_FOUND);
    // 只读路由随同一代次撤销，退役后不能再读到旧实例目录。
    let status = host.send(axum::http::Method::GET, STATUS_PATH, "").await;
    assert_eq!(status.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn capacity_exhaustion_is_reported_as_resource_exhausted() {
    let mut runtime = FakeRuntime::new();
    runtime.run_error = Some(AgentError::InstanceLimit);
    let host = start_with(runtime).await;
    host.mount().await;
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &prompt_body("hello"))
        .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = body_json(response).await;
    assert_eq!(body["code"], "resource_exhausted");
    assert_eq!(body["retryable"], true);
}

#[tokio::test]
async fn abort_reports_an_accepted_interruption() {
    let mut runtime = FakeRuntime::new();
    runtime.abort_disposition = AbortDisposition::Accepted;
    let host = start_with(runtime).await;
    host.mount().await;
    let response = host.send(axum::http::Method::POST, ABORT_PATH, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await, serde_json::Value::Bool(true));
}

#[tokio::test]
async fn text_parts_are_joined_with_newlines_and_blank_text_is_dropped_from_the_message() {
    let host = start().await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [
            { "type": "text", "text": "first" },
            { "type": "text", "text": "  " },
            { "type": "text", "text": "second" }
        ]
    })
    .to_string();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body)
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (_, prompt, _) = &runs[0];
    assert_eq!(
        prompt.text,
        "first
second"
    );
    // 空白片段不进入本轮消息，但仍作为输入片段原样保留。
    assert_eq!(prompt.parts.len(), 3);
}

#[tokio::test]
async fn non_text_parts_are_forwarded_unchanged() {
    let host = start().await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [
            { "type": "text", "text": "see the attached files" },
            { "type": "file", "mime": "text/plain", "url": "file:///notes.txt", "filename": "notes.txt" },
            { "type": "agent", "name": "reviewer", "prompt": "review" },
            { "type": "subtask", "description": "summarize" }
        ]
    })
    .to_string();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body)
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (_, prompt, _) = &runs[0];
    let [PromptPart::Text { .. }, file, agent, subtask] = prompt.parts.as_slice() else {
        panic!("expected one text, file, agent and subtask part");
    };
    assert!(matches!(
        file,
        PromptPart::File { media_type, filename, url, .. }
            if media_type == "text/plain"
                && filename.as_deref() == Some("notes.txt")
                && url == "file:///notes.txt"
    ));
    assert!(matches!(
        agent,
        PromptPart::Agent { name, prompt, .. }
            if name == "reviewer" && prompt.as_deref() == Some("review")
    ));
    assert!(matches!(
        subtask,
        PromptPart::Subtask { description, .. } if description.as_deref() == Some("summarize")
    ));
}

#[tokio::test]
async fn tool_switches_are_mapped_into_the_tool_policy() {
    let host = start().await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "tools": { "edit": true, "bash": false },
    })
    .to_string();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body)
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (_, _, options) = &runs[0];
    // 只给开关表时，显式启用的工具构成白名单，未提及的工具不可用。
    assert_eq!(
        options.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["edit".to_owned()]),
            deny: vec!["bash".to_owned()],
        })
    );
}

#[tokio::test]
async fn allowlist_is_authoritative_and_deny_overrides_it() {
    let host = start().await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "allowed_tools": ["read", "bash"],
        "tools": { "bash": false },
    })
    .to_string();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body)
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (_, _, options) = &runs[0];
    assert_eq!(
        options.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["bash".to_owned(), "read".to_owned()]),
            deny: vec!["bash".to_owned()],
        })
    );
}

#[tokio::test]
async fn empty_allowlist_disables_every_tool() {
    let host = start().await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "allowed_tools": [],
    })
    .to_string();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body)
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (_, _, options) = &runs[0];
    assert_eq!(
        options.tool_policy,
        Some(ToolPolicy {
            allow: Some(Vec::new()),
            deny: Vec::new(),
        })
    );
}

#[tokio::test]
async fn agent_selects_the_instance_type() {
    let host = start().await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "agent": "  reviewer  ",
    })
    .to_string();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body)
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (_, _, options) = &runs[0];
    assert_eq!(options.agent_type, "reviewer");
    assert_eq!(options.agent_name, "main");
}

#[tokio::test]
async fn blank_agent_leaves_the_instance_type_empty() {
    let host = start().await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "agent": "   ",
    })
    .to_string();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body)
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (_, _, options) = &runs[0];
    assert!(options.agent_type.is_empty());
}

/// 状态接口直接读 `snapshot.agent_state.status`，本层不做任何判定。
#[tokio::test]
async fn session_status_reads_agent_state_status() {
    let mut runtime = FakeRuntime::new();
    runtime.snapshots = Arc::new(std::sync::Mutex::new(vec![
        snapshot(SESSION, VisibilityStatus::Idle),
        snapshot("session-2", VisibilityStatus::Busy),
        snapshot("session-3", VisibilityStatus::Busy),
        snapshot("session-4", VisibilityStatus::Busy),
        snapshot("session-5", VisibilityStatus::Idle),
        snapshot("session-6", VisibilityStatus::Idle),
        // ask 已发出、reply 未到达：requires_action。
        snapshot("session-7", VisibilityStatus::RequiresAction),
    ]));
    let host = start_with(runtime).await;
    host.mount().await;
    let response = host.send(axum::http::Method::GET, STATUS_PATH, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(
        body,
        serde_json::json!({
            "session-1": { "type": "idle" },
            "session-2": { "type": "busy" },
            "session-3": { "type": "busy" },
            "session-4": { "type": "busy" },
            "session-5": { "type": "idle" },
            "session-6": { "type": "idle" },
            "session-7": { "type": "requires_action" },
        })
    );
    // 响应体必须能被契约类型原样解码，避免只靠 JSON 字面量自洽。
    let statuses: core_wire::responses::session::SessionStatusMap =
        serde_json::from_value(body).expect("body matches the session status contract");
    assert!(matches!(
        statuses[SESSION],
        core_wire::responses::session::SessionStatusMapValueValue::Idle(_)
    ));
    assert!(matches!(
        statuses["session-2"],
        core_wire::responses::session::SessionStatusMapValueValue::Busy(_)
    ));
    assert!(matches!(
        statuses["session-7"],
        core_wire::responses::session::SessionStatusMapValueValue::RequiresAction(_)
    ));
}

#[tokio::test]
async fn session_status_is_empty_without_live_instances() {
    let host = start().await;
    host.mount().await;
    let response = host.send(axum::http::Method::GET, STATUS_PATH, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await, serde_json::json!({}));
}

#[tokio::test]
async fn status_requests_without_a_principal_are_refused() {
    let host = start().await;
    host.mount().await;
    let request = Request::builder()
        .method(axum::http::Method::GET)
        .uri(STATUS_PATH)
        .body(Body::empty())
        .expect("valid request");
    let response = host
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn status_reports_an_unavailable_instance_directory() {
    let mut runtime = FakeRuntime::new();
    runtime.list_error = Some(AgentError::WorkerFaulted);
    let host = start_with(runtime).await;
    host.mount().await;
    let response = host.send(axum::http::Method::GET, STATUS_PATH, "").await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body_json(response).await["code"], "unavailable");
}
