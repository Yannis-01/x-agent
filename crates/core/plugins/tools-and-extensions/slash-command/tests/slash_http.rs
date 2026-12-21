//! 通过真实插件路由验证斜杠命令查询与会话命令入口的身份边界、响应形状
//! 和对话运行时缺席时的回答；`execute` 的提交分支经用户轮次提交端口走接纳
//! 协调，并保留“接纳层不认识会话时回退对话运行时”的行为。

use agent_plugin_http::RequestDirectory;
use agent_runtime_contracts::execution_and_scheduling::{
    AbortReceipt, AgentError, AgentInstanceId, AgentSnapshot, RunAgentReceipt, RunAgentRequest,
    RunDisposition, RuntimeLifecycle, ShutdownMode, SubmissionId, SubmissionReport,
};
use agent_runtime_contracts::services::AgentRuntimeService;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeApi;
use axum::{Router, body::Body, extract::Request, http::StatusCode, response::Response};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility,
};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::Value;
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandRegistryService,
    SlashCommandResult, UserTurnReceipt, UserTurnRequest, UserTurnSubject, UserTurnSubmission,
    UserTurnSubmissionService,
};
use std::{
    convert::Infallible,
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

struct Echo;

impl SlashCommandHandler for Echo {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(SlashCommandResult::Text(format!("echo:{raw_args}"))) })
    }
}

struct Submit;

impl SlashCommandHandler for Submit {
    fn execute<'a>(
        &'a self,
        _raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(SlashCommandResult::Submit("body".to_owned())) })
    }
}

struct FakeSubmission {
    receipt: UserTurnReceipt,
    seen: Arc<Mutex<Vec<UserTurnRequest>>>,
}

impl UserTurnSubmission for FakeSubmission {
    fn submit(
        &self,
        request: UserTurnRequest,
    ) -> Pin<Box<dyn Future<Output = UserTurnReceipt> + Send + '_>> {
        self.seen.lock().unwrap().push(request);
        let receipt = self.receipt.clone();
        Box::pin(async move { receipt })
    }
}

struct FakeRuntime {
    disposition: Result<RunDisposition, AgentError>,
}

impl AgentRuntimeApi for FakeRuntime {
    fn run_agent<'a>(
        &'a self,
        _request: RunAgentRequest,
    ) -> Pin<Box<dyn Future<Output = Result<RunAgentReceipt, AgentError>> + Send + 'a>> {
        Box::pin(async move {
            match &self.disposition {
                Ok(disposition) => Ok(RunAgentReceipt {
                    submission_id: SubmissionId::from("submission-1"),
                    instance_id: AgentInstanceId::from("instance-1"),
                    disposition: disposition.clone(),
                }),
                Err(error) => Err(*error),
            }
        })
    }

    fn wait_submission<'a>(
        &'a self,
        _session_id: &'a core_contracts::SessionId,
        _submission_id: &'a SubmissionId,
    ) -> Pin<Box<dyn Future<Output = Result<SubmissionReport, AgentError>> + Send + 'a>> {
        Box::pin(async { Err(AgentError::NotFound) })
    }

    fn status(&self, _session_id: &core_contracts::SessionId) -> Result<AgentSnapshot, AgentError> {
        Err(AgentError::NotFound)
    }

    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        Ok(Vec::new())
    }

    fn abort<'a>(
        &'a self,
        _session_id: &'a core_contracts::SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<AbortReceipt, AgentError>> + Send + 'a>> {
        Box::pin(async { Err(AgentError::NotFound) })
    }

    fn dispose<'a>(
        &'a self,
        _session_id: &'a core_contracts::SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async { Err(AgentError::NotFound) })
    }

    fn shutdown<'a>(
        &'a self,
        _mode: ShutdownMode,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async { Err(AgentError::NotFound) })
    }

    fn lifecycle(&self) -> RuntimeLifecycle {
        RuntimeLifecycle::Open
    }
}

struct ProvideSubmission(Arc<UserTurnSubmissionService>);

impl Plugin for ProvideSubmission {
    type Config = ();
    type Input = Arc<UserTurnSubmissionService>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.turn-submission"
    }

    fn prepare(&self, (): ()) -> Result<Self::Input, Infallible> {
        Ok(Arc::clone(&self.0))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        context
            .provide(Arc::clone(input))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct ProvideRuntime(Arc<AgentRuntimeService>);

impl Plugin for ProvideRuntime {
    type Config = ();
    type Input = Arc<AgentRuntimeService>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.agent-runtime"
    }

    fn prepare(&self, (): ()) -> Result<Self::Input, Infallible> {
        Ok(Arc::clone(&self.0))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        context
            .provide(Arc::clone(input))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

#[derive(Default)]
struct TestServices {
    submission: Option<Arc<UserTurnSubmissionService>>,
    runtime: Option<Arc<AgentRuntimeService>>,
}

async fn start() -> (Runtime, Router) {
    start_with(TestServices::default()).await
}

async fn start_with(services: TestServices) -> (Runtime, Router) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind(
                "127.0.0.1:0".parse().expect("loopback address"),
            )
            .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");

    if let Some(submission) = services.submission {
        let provider = context
            .plugin(ProvideSubmission(submission), ())
            .await
            .expect("turn submission provider");
        provider
            .ready()
            .await
            .expect("turn submission provider ready");
        assert!(
            context.get::<UserTurnSubmissionService>().is_ok(),
            "turn submission service is visible"
        );
    }
    if let Some(runtime) = services.runtime {
        let provider = context
            .plugin(ProvideRuntime(runtime), ())
            .await
            .expect("agent runtime provider");
        provider
            .ready()
            .await
            .expect("agent runtime provider ready");
    }
    let plugin = context
        .plugin(codeagent_plugin_slash_command::SlashCommandPlugin, ())
        .await
        .expect("slash command plugin");
    plugin.ready().await.expect("slash command plugin ready");
    assert_eq!(plugin.state().state, FiberState::Active);

    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    (runtime, router)
}

fn registry(runtime: &Runtime) -> Arc<SlashCommandRegistryService> {
    runtime
        .context()
        .reflect()
        .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
        .expect("registry lookup")
        .expect("registry published")
}

async fn call(
    router: &Router,
    method: &str,
    uri: &str,
    principal: Option<RequestPrincipal>,
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_owned())))
        .expect("valid request");
    RequestDirectory::insert(request.extensions_mut(), std::env::current_dir().ok(), None);
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    (status, body_json(response).await)
}

async fn body_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("body is JSON")
    }
}

#[tokio::test]
async fn slash_list_requires_a_principal_on_both_versions() {
    let (_runtime, router) = start().await;

    for path in ["/api/v1/slash-command", "/api/v2/slash-command"] {
        let (status, body) = call(&router, "GET", path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
        assert_eq!(body["error"]["code"], "unauthorized");

        let (status, body) = call(
            &router,
            "GET",
            path,
            Some(RequestPrincipal::Device {
                owner_id: "local-user".to_owned(),
            }),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert!(body.is_array(), "{path} returns a bare array: {body}");
        assert!(
            body.as_array()
                .unwrap()
                .iter()
                .any(|command| command["name"] == "reload"),
            "the built-in /reload is listed: {body}"
        );
    }
}

#[tokio::test]
async fn session_command_returns_a_text_message() {
    let (runtime, router) = start().await;
    let registry = registry(&runtime);
    let _echo = registry
        .register("echo", "Echo the arguments", &[], Arc::new(Echo))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/session/session-1/command",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"command":"echo","arguments":"hello"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["info"]["sessionID"], "session-1");
    assert_eq!(body["info"]["role"], "assistant");
    assert_eq!(body["parts"][0]["type"], "text");
    assert_eq!(body["parts"][0]["text"], "echo:hello");
}

#[tokio::test]
async fn session_command_maps_unknown_commands_and_requires_a_principal() {
    let (_runtime, router) = start().await;

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/session/session-1/command",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"command":"missing"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found");

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/session/session-1/command",
        None,
        Some(r#"{"command":"missing"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn session_command_reports_a_missing_conversation_runtime() {
    let (runtime, router) = start().await;
    let registry = registry(&runtime);
    let _submit = registry
        .register("submit", "Submit a prompt", &[], Arc::new(Submit))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/session/session-1/command",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"command":"submit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "service_unavailable");
}

fn submission_service(
    receipt: UserTurnReceipt,
    seen: &Arc<Mutex<Vec<UserTurnRequest>>>,
) -> Arc<UserTurnSubmissionService> {
    Arc::new(UserTurnSubmissionService::new(FakeSubmission {
        receipt,
        seen: Arc::clone(seen),
    }))
}

#[tokio::test]
async fn execute_submits_through_the_turn_port_on_both_versions() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let submission = submission_service(
        UserTurnReceipt::Accepted {
            turn_id: Some("turn-1".to_owned()),
        },
        &seen,
    );
    let (runtime, router) = start_with(TestServices {
        submission: Some(submission),
        runtime: None,
    })
    .await;
    let registry = registry(&runtime);
    let _submit = registry
        .register("submit", "Submit a prompt", &[], Arc::new(Submit))
        .unwrap();

    let cases = [
        (
            "/api/v1/slash-command/execute",
            RequestPrincipal::Device {
                owner_id: "local-user".to_owned(),
            },
        ),
        ("/api/v2/slash-command/execute", RequestPrincipal::Launcher),
    ];
    for (path, principal) in cases {
        let (status, body) = call(
            &router,
            "POST",
            path,
            Some(principal),
            Some(r#"{"line":"/submit","session_id":"session-1","idempotency_key":"key-1"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(body["type"], "submit", "{path}: {body}");
        assert_eq!(body["content"], "body", "{path}: {body}");
        assert_eq!(body["turn_id"], "turn-1", "{path}: {body}");
    }

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[0].subject,
        UserTurnSubject::Device {
            owner_id: "local-user".to_owned()
        }
    );
    assert_eq!(seen[1].subject, UserTurnSubject::Launcher);
    assert_eq!(seen[0].session_id, "session-1");
    assert_eq!(seen[0].idempotency_key, "key-1");
    assert_eq!(seen[0].input, "body");
}

#[tokio::test]
async fn execute_returns_a_text_result() {
    let (runtime, router) = start().await;
    let registry = registry(&runtime);
    let _echo = registry
        .register("echo", "Echo the arguments", &[], Arc::new(Echo))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/slash-command/execute",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"line":"/echo hello"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["type"], "text");
    assert_eq!(body["content"], "echo:hello");
    assert!(body["turn_id"].is_null(), "{body}");
}

#[tokio::test]
async fn execute_requires_a_session_to_submit() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let submission = submission_service(UserTurnReceipt::Accepted { turn_id: None }, &seen);
    let (runtime, router) = start_with(TestServices {
        submission: Some(submission),
        runtime: None,
    })
    .await;
    let registry = registry(&runtime);
    let _submit = registry
        .register("submit", "Submit a prompt", &[], Arc::new(Submit))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/slash-command/execute",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"line":"/submit"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request");
    assert_eq!(
        body["error"]["message"],
        "session_id is required to submit a slash command"
    );
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn execute_passes_admission_rejections_through_unchanged() {
    let rejection = serde_json::json!({
        "type": "https://codeagent/errors/queue_full",
        "title": "queue full",
        "status": 429,
        "code": "queue_full",
        "detail": "session queue is full",
        "instance": null,
        "request_id": "key-1",
        "retryable": true,
        "retry_after": null,
        "details": { "queue_capacity": "8" }
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let submission = submission_service(
        UserTurnReceipt::Rejected {
            status: StatusCode::TOO_MANY_REQUESTS.as_u16(),
            body: rejection.clone(),
        },
        &seen,
    );
    let (runtime, router) = start_with(TestServices {
        submission: Some(submission),
        runtime: None,
    })
    .await;
    let registry = registry(&runtime);
    let _submit = registry
        .register("submit", "Submit a prompt", &[], Arc::new(Submit))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/slash-command/execute",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"line":"/submit","session_id":"session-1","idempotency_key":"key-1"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body, rejection);
}

#[tokio::test]
async fn execute_falls_back_to_the_conversation_runtime_when_admission_does_not_know_the_session() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let submission = submission_service(
        UserTurnReceipt::Rejected {
            status: StatusCode::NOT_FOUND.as_u16(),
            body: serde_json::json!({
                "code": "not_found",
                "detail": "resource not found"
            }),
        },
        &seen,
    );
    let runtime = Arc::new(AgentRuntimeService {
        api: Box::new(FakeRuntime {
            disposition: Ok(RunDisposition::Started {
                run_id: "run-1".into(),
            }),
        }),
    });
    let (runtime_handle, router) = start_with(TestServices {
        submission: Some(submission),
        runtime: Some(runtime),
    })
    .await;
    let registry = registry(&runtime_handle);
    let _submit = registry
        .register("submit", "Submit a prompt", &[], Arc::new(Submit))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/slash-command/execute",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"line":"/submit","session_id":"session-1"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["type"], "submit");
    assert_eq!(body["turn_id"], "run-1");
}

#[tokio::test]
async fn execute_returns_the_admission_not_found_when_the_runtime_also_rejects_the_session() {
    let not_found = serde_json::json!({
        "code": "not_found",
        "detail": "resource not found"
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let submission = submission_service(
        UserTurnReceipt::Rejected {
            status: StatusCode::NOT_FOUND.as_u16(),
            body: not_found.clone(),
        },
        &seen,
    );
    let runtime = Arc::new(AgentRuntimeService {
        api: Box::new(FakeRuntime {
            disposition: Err(AgentError::SessionLoadFailed),
        }),
    });
    let (runtime_handle, router) = start_with(TestServices {
        submission: Some(submission),
        runtime: Some(runtime),
    })
    .await;
    let registry = registry(&runtime_handle);
    let _submit = registry
        .register("submit", "Submit a prompt", &[], Arc::new(Submit))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v2/slash-command/execute",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"line":"/submit","session_id":"session-1"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body, not_found);
}

#[tokio::test]
async fn execute_reports_a_missing_conversation_runtime_after_an_admission_not_found() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let submission = submission_service(
        UserTurnReceipt::Rejected {
            status: StatusCode::NOT_FOUND.as_u16(),
            body: serde_json::json!({ "code": "not_found", "detail": "resource not found" }),
        },
        &seen,
    );
    let (runtime, router) = start_with(TestServices {
        submission: Some(submission),
        runtime: None,
    })
    .await;
    let registry = registry(&runtime);
    let _submit = registry
        .register("submit", "Submit a prompt", &[], Arc::new(Submit))
        .unwrap();

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/slash-command/execute",
        Some(RequestPrincipal::Launcher),
        Some(r#"{"line":"/submit","session_id":"session-1"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "service_unavailable");
    assert_eq!(body["error"]["message"], "agent runtime is unavailable");
}

#[tokio::test]
async fn both_session_command_versions_require_auth_and_a_command() {
    let (_runtime, router) = start().await;
    for version in ["v1", "v2"] {
        let path = format!("/api/{version}/session/session-1/command");
        let (status, _) = call(&router, "POST", &path, None, Some("{}")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, body) = call(
            &router,
            "POST",
            &path,
            Some(RequestPrincipal::Launcher),
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["message"], "Command is required");
        assert_eq!(
            body["error"]["details"]["validation_errors"][0]["path"][0],
            "command"
        );
    }
}
