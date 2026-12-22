//! PR-9 消费方同槽验证（sdv_）：真实 session-controller 插件经同一
//! AgentRuntimeService 槽消费 kernel 背书 facade，无需改代码；公开载荷
//! （受理回执／状态映射／中止布尔）由消费方用同一契约 DTO 构造，逐字节钉死。
//!
//! 夹具与 session-controller/tests/plugin.rs 同构：HttpServerPlugin＋会话/cwd
//! 替身；Runtime 槽由 facade 提供（替代 FakeRuntime）。kernel 经真实四端口
//! 装配＋脚本模型驱动。

#[path = "support/kernel_cutover.rs"]
mod cutover_support;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::{SubmissionOutcome, VisibilityStatus};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeApi, AgentRuntimeService,
};
use axum::{Router, body::Body, extract::Request, http::StatusCode, response::Response};
use context_management_contracts::CancellationToken;
use context_management_contracts::session::service::{SessionMetaCwdService, SessionService};
use context_management_contracts::session::session::SessionApi;
use context_management_contracts::session::session_meta_cwd::{
    CwdChange, CwdError, SessionMetaCwdApi,
};
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, ForkError, InsertMessageError, ListSessionsParams, Message,
    MessageId, MessageRange, MessageRevision, MessageView, MessageWriteError, ReplaceMessageError,
    ResetMessagesError, RewindMessageError, SessionCloseReason, SessionError, SessionHandle,
    SessionInfo, SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::AppendReceipt;
use cordis_plugin_sdk::{
    FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility,
    sdk::PropertyContextExt,
};
use core_bootstrap::runtime_facade::KernelAgentRuntimeFacade;
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::responses::prompt::{AcceptedPromptResponse, AcceptedPromptResponseStatus};
use cutover_support::kernel_assembly::{KernelAssembly, binding_facts, text_round, tool_round};
use serde_json::json;
use tower::ServiceExt;

/// 会话服务替身：prompt_async／abort／status 路径不查询会话（会话由 Runtime
/// 获取或创建）；一律 NotFound 即可，与 session-controller 测试同构。
struct NoSessions;

impl SessionApi for NoSessions {
    fn create_session(
        &self,
        _params: CreateSessionParams,
    ) -> context_management_contracts::BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }
    fn open_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _cwd: Option<std::path::PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
    ) -> context_management_contracts::BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }
    fn get_cwd(&self, _session_id: &SessionId) -> Result<std::path::PathBuf, SessionError> {
        Err(SessionError::NotFound)
    }
    fn change_cwd(
        &self,
        _session_id: &SessionId,
        _target_dir: std::path::PathBuf,
    ) -> Result<std::path::PathBuf, SessionError> {
        Err(SessionError::NotFound)
    }
    fn close_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _reason: Option<SessionCloseReason>,
    ) -> context_management_contracts::BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }
    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> context_management_contracts::BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }
    fn list_sessions(
        &self,
        _params: ListSessionsParams,
    ) -> context_management_contracts::BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>>
    {
        Box::pin(async { Err(SessionError::NotFound) })
    }
    fn get_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> context_management_contracts::BoxFuture<'a, Result<SessionResponse, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }
    fn list_children<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> context_management_contracts::BoxFuture<'a, Result<Vec<SessionResponse>, ForkError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<CancellationToken>,
    ) -> context_management_contracts::BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>>
    {
        Box::pin(async { Err(SessionError::NotFound) })
    }
    fn check_cross_project_resume(
        &self,
        _session_id: &SessionId,
        _new_cwd: &std::path::Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        Err(SessionError::NotFound)
    }
    fn export_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _filename: Option<&'a str>,
    ) -> context_management_contracts::BoxFuture<'a, Result<ExportResponse, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }
    fn get_session_messages(
        &self,
        _session_id: &SessionId,
        _revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        Err(SessionError::NotFound)
    }
    fn append_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, AppendMessageError>>
    {
        Box::pin(async {
            Err(AppendMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }
    fn replace_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>>
    {
        Box::pin(async {
            Err(ReplaceMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }
    fn insert_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _before_message_id: Option<MessageId>,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, InsertMessageError>>
    {
        Box::pin(async {
            Err(InsertMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }
    fn delete_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _expected_revision: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>>
    {
        Box::pin(async {
            Err(DeleteMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }
    fn rewind_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _expected_revision: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, RewindMessageError>>
    {
        Box::pin(async {
            Err(RewindMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }
    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> context_management_contracts::BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async { Err(ResetMessagesError(MessageWriteError::SessionNotFound)) })
    }
}

/// cwd 替身：本用例不触发 cd。
struct NoCwd;

impl SessionMetaCwdApi for NoCwd {
    fn set_cwd<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _target_dir: std::path::PathBuf,
        _trust: Option<bool>,
    ) -> context_management_contracts::BoxFuture<'a, Result<CwdChange, CwdError>> {
        Box::pin(async { Err(CwdError::NotFound) })
    }
}

/// 依赖提供方：把 kernel facade 发布到 v2 的同一 AgentRuntimeService 槽。
struct FacadeDependencies;

impl Plugin for FacadeDependencies {
    type Config = KernelAgentRuntimeFacade;
    type Input = KernelAgentRuntimeFacade;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.pr9.facade_dependencies"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, facade: &Self::Input) -> std::io::Result<()> {
        ctx.provide(Arc::new(AgentRuntimeService {
            api: Box::new(facade.clone()),
        }))
        .map_err(std::io::Error::other)?;
        ctx.provide(Arc::new(SessionService {
            api: Box::new(NoSessions),
        }))
        .map_err(std::io::Error::other)?;
        ctx.provide(Arc::new(SessionMetaCwdService {
            api: Box::new(NoCwd),
        }))
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

struct Host {
    /// 持有 Cordis 运行时：宿主存活期间插件代次与路由才有效。
    _runtime: Runtime,
    router: Router,
}

async fn start(assembly: &KernelAssembly) -> (Host, KernelAgentRuntimeFacade) {
    let facade = KernelAgentRuntimeFacade::new(Arc::new(
        assembly.facade(binding_facts(assembly.catalog_digest.clone())),
    ));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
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
        .plugin(FacadeDependencies, facade.clone())
        .await
        .expect("facade dependencies");
    let router = context
        .reflect()
        .get::<codeagent_plugin_http_server::HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    context
        .plugin(codeagent_plugin_session_state::SessionStatePlugin, ())
        .await
        .unwrap();
    let plugin = context
        .plugin(
            codeagent_plugin_session_controller::SessionControllerPlugin,
            (),
        )
        .await
        .expect("session controller plugin");
    plugin.ready().await.expect("session controller ready");
    assert_eq!(plugin.state().state, FiberState::Active);
    (
        Host {
            _runtime: runtime,
            router,
        },
        facade,
    )
}

impl Host {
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

async fn body_bytes(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body")
        .to_vec()
}

fn prompt_body(text: &str) -> String {
    // 脚本 ModelPort 的固定路由：请求必须声明同一路由（与 PR-7 夹具一致）。
    json!({
        "parts": [{ "type": "text", "text": text }],
        "model": { "providerID": "script", "modelID": "script-model" },
    })
    .to_string()
}

async fn wait_visibility(
    facade: &KernelAgentRuntimeFacade,
    session: &SessionId,
    target: VisibilityStatus,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(snapshot) = facade.status(session)
            && snapshot.agent_state.status == target
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "visibility did not reach {target:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 消费方无改码：prompt_async 经 facade 同槽受理；公开回执字节与 v2 构造规则
/// 逐字节一致（同一契约 DTO＋同一消费方投影，黄金形状与 PR-7 钉死值同构）。
#[tokio::test]
async fn sdv_consumer_prompt_async_via_facade_same_slot() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let (host, facade) = start(&assembly).await;
    let response = host
        .send(
            axum::http::Method::POST,
            "/api/v2/session/session-facade/prompt_async",
            &prompt_body("hello"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let bytes = body_bytes(response).await;
    let receipt: AcceptedPromptResponse =
        serde_json::from_slice(&bytes).expect("accepted prompt response");
    assert_eq!(receipt.status, AcceptedPromptResponseStatus::Started);
    assert_eq!(receipt.session_id, "session-facade");
    assert!(
        receipt.prompt_id.starts_with("run-"),
        "kernel run id surfaces unchanged"
    );
    assert_eq!(receipt.workspace_id, "workspace-local");
    // 黄金字节：与 v2 路径同一 DTO 构造规则（PR-7 钉死形状），字段集不增不减。
    let expected = AcceptedPromptResponse {
        session_id: "session-facade".to_owned(),
        prompt_id: receipt.prompt_id.clone(),
        message_id: receipt.message_id.clone(),
        status: AcceptedPromptResponseStatus::Started,
        workspace_id: "workspace-local".to_owned(),
        command_uuid: None,
    };
    assert_eq!(bytes, serde_json::to_vec(&expected).expect("serialize"));
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    let mut keys: Vec<&str> = value
        .as_object()
        .expect("object")
        .keys()
        .map(|k| k.as_str())
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "message_id",
            "prompt_id",
            "session_id",
            "status",
            "workspace_id"
        ]
    );

    // 内核真实执行一次（不双执行）；message_id 缺省回落到提交标识。
    let session = SessionId::new("session-facade");
    let submissions = facade.list().expect("list");
    assert_eq!(submissions.len(), 1);
    let report = wait_report(&facade, &session).await;
    assert!(matches!(report.outcome, SubmissionOutcome::Executed(_)));
    assert_eq!(assembly.sends.load(std::sync::atomic::Ordering::SeqCst), 1);
    assembly.retire().await;
}

/// 领取 facade 登记簿中唯一提交的终态（测试辅助）。
async fn wait_report(
    facade: &KernelAgentRuntimeFacade,
    session: &SessionId,
) -> agent_runtime_contracts::execution_and_scheduling::SubmissionReport {
    // 经公开 status/list 无法取提交标识；从身份登记簿反查 prompt 键不可行，
    // 这里直接等待内核当前 Run 终态后，用注册表内唯一提交领取。
    let (_, run) = facade
        .identity()
        .current(session)
        .expect("current")
        .expect("registered");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let snapshot = facade
            .host_adapter()
            .snapshot(run.clone())
            .await
            .expect("snapshot");
        if matches!(
            snapshot.state,
            agent_runtime_contracts::agent_kernel::RunState::Terminated(_)
        ) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not terminate"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 提交标识 = 实例标识-s1（首个提交）。
    let snapshot = facade.status(session).expect("status");
    let submission = agent_runtime_contracts::execution_and_scheduling::SubmissionId::new(format!(
        "{}-s1",
        snapshot.identity.agent_instance_id.as_str()
    ));
    facade
        .wait_submission(session, &submission)
        .await
        .expect("wait")
}

/// 显式 message_id 优先；abort/status 的公开响应保持字段语义一致。
#[tokio::test]
async fn sdv_consumer_abort_status_and_message_id_bytes() {
    let assembly = KernelAssembly::gated_text(text_round("echo: hello")).await;
    let (host, facade) = start(&assembly).await;
    let body = json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "messageID": "message-1",
        "model": { "providerID": "script", "modelID": "script-model" },
    })
    .to_string();
    let response = host
        .send(
            axum::http::Method::POST,
            "/api/v2/session/session-bytes/prompt_async",
            &body,
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let receipt: AcceptedPromptResponse =
        serde_json::from_slice(&body_bytes(response).await).expect("receipt");
    assert_eq!(receipt.message_id, "message-1", "requested message id wins");

    let session = SessionId::new("session-bytes");
    wait_visibility(&facade, &session, VisibilityStatus::Busy).await;
    // status 映射：与 v2 同一投影（PR-7 黄金字节同构）。
    let status = host
        .send(axum::http::Method::GET, "/api/v2/session/status", "")
        .await;
    assert_eq!(status.status(), StatusCode::OK);
    assert_eq!(
        body_bytes(status).await,
        br#"{"session-bytes":{"type":"busy"}}"#.to_vec()
    );
    // abort：返回对象，并保留 accepted 语义。
    let abort = host
        .send(
            axum::http::Method::POST,
            "/api/v2/session/session-bytes/abort",
            "",
        )
        .await;
    assert_eq!(abort.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(&body_bytes(abort).await).unwrap();
    assert_eq!(body["id"], "session-bytes");
    assert_eq!(body["aborted"], true);
    let report = wait_report(&facade, &session).await;
    assert!(report.abort_requested);
    wait_visibility(&facade, &session, VisibilityStatus::Idle).await;
    let status = host
        .send(axum::http::Method::GET, "/api/v2/session/status", "")
        .await;
    assert_eq!(
        body_bytes(status).await,
        br#"{"session-bytes":{"type":"idle"}}"#.to_vec()
    );
    // 终态后再 abort：返回同一会话的未命中结果。
    let abort = host
        .send(
            axum::http::Method::POST,
            "/api/v2/session/session-bytes/abort",
            "",
        )
        .await;
    let body: serde_json::Value = serde_json::from_slice(&body_bytes(abort).await).unwrap();
    assert_eq!(body["id"], "session-bytes");
    assert_eq!(body["status"], "idle");
    assert_eq!(body["aborted"], false);
    if let Some(gate) = &assembly.gate {
        gate.notify_waiters();
    }
    assembly.retire().await;
}

/// 活动 Run 期间的第二次输入：排队受理（Queued）公开字节与 v2 同构
/// （prompt_id/message_id 为空、commandUuid=提交标识）。
#[tokio::test]
async fn sdv_consumer_queued_payload_bytes() {
    let tools = [(
        "tool-a",
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    )];
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round("need approval", &[("call-a", "tool-a", json!({"x":1}))]),
            text_round("done"),
            text_round("queued echo"),
        ],
        &tools,
        codeagent_plugin_authorization_and_approval::gateway::RiskLevel::High,
    )
    .await;
    let (host, facade) = start(&assembly).await;
    let first = host
        .send(
            axum::http::Method::POST,
            "/api/v2/session/session-queued/prompt_async",
            &prompt_body("hello"),
        )
        .await;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let session = SessionId::new("session-queued");
    let (_, run) = facade
        .identity()
        .current(&session)
        .expect("current")
        .expect("registered");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let snapshot = facade
            .host_adapter()
            .snapshot(run.clone())
            .await
            .expect("snapshot");
        if snapshot.state == agent_runtime_contracts::agent_kernel::RunState::WaitingExternal {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "run did not park");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let second = host
        .send(
            axum::http::Method::POST,
            "/api/v2/session/session-queued/prompt_async",
            &prompt_body("queued input"),
        )
        .await;
    assert_eq!(second.status(), StatusCode::ACCEPTED);
    let bytes = body_bytes(second).await;
    let receipt: AcceptedPromptResponse = serde_json::from_slice(&bytes).expect("receipt");
    assert_eq!(receipt.status, AcceptedPromptResponseStatus::Queued);
    let expected = AcceptedPromptResponse {
        session_id: "session-queued".to_owned(),
        prompt_id: String::new(),
        message_id: String::new(),
        status: AcceptedPromptResponseStatus::Queued,
        workspace_id: "workspace-local".to_owned(),
        command_uuid: Some(receipt.command_uuid.clone().expect("command uuid")),
    };
    assert_eq!(bytes, serde_json::to_vec(&expected).expect("serialize"));
    assert!(
        receipt
            .command_uuid
            .as_deref()
            .expect("uuid")
            .contains("-s2")
    );
    assembly.retire().await;
}

/// 消费方经同槽切换后内核不双执行：同一逻辑输入重复提交复用同一 Run。
#[tokio::test]
async fn sdv_consumer_repeat_prompt_no_double_execution() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: hello")]).await;
    let (host, facade) = start(&assembly).await;
    let body = json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "messageID": "message-repeat",
        "model": { "providerID": "script", "modelID": "script-model" },
    })
    .to_string();
    let first = host
        .send(
            axum::http::Method::POST,
            "/api/v2/session/session-repeat/prompt_async",
            &body,
        )
        .await;
    let first: AcceptedPromptResponse =
        serde_json::from_slice(&body_bytes(first).await).expect("first receipt");
    let second = host
        .send(
            axum::http::Method::POST,
            "/api/v2/session/session-repeat/prompt_async",
            &body,
        )
        .await;
    let second: AcceptedPromptResponse =
        serde_json::from_slice(&body_bytes(second).await).expect("second receipt");
    assert_eq!(
        first.prompt_id, second.prompt_id,
        "same logical input reuses the kernel run"
    );
    let session = SessionId::new("session-repeat");
    let report = wait_report(&facade, &session).await;
    assert!(matches!(report.outcome, SubmissionOutcome::Executed(_)));
    assert_eq!(assembly.sends.load(std::sync::atomic::Ordering::SeqCst), 1);
    assembly.retire().await;
}
