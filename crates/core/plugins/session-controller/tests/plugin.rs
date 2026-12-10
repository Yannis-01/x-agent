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
use context_management_contracts::CancellationToken;
use context_management_contracts::session::service::{
    SessionArchiveService, SessionMetaTagService, SessionService,
};
use context_management_contracts::session::session::SessionApi;
use context_management_contracts::session::session_archive::{
    ArchiveError, CleanupResult, DeleteReport, SessionArchiveApi,
};
use context_management_contracts::session::session_meta::MetaError;
use context_management_contracts::session::session_meta_tag::SessionMetaTagApi;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, InsertMessageError, ListSessionsParams, Message, MessageId,
    MessageRange, MessageRevision, MessageView, MessageWriteError, ReplaceMessageError,
    ResetMessagesError, RewindMessageError, SessionError, SessionHandle, SessionInfo,
    SessionLogEntry, SessionResponse, SessionTime,
};
use context_management_contracts::transcript::AppendReceipt;
use cordis_plugin_sdk::{
    FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility,
    sdk::PropertyContextExt,
};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use futures_util::future::BoxFuture;
use std::{convert::Infallible, io, sync::Arc, time::Duration};
use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentFields, AgentProvider, AgentProviderId,
    AgentSource, SubagentCatalogBackend, SubagentCatalogService,
};
use tower::ServiceExt;

const SESSION: &str = "session-1";
/// 替身会话服务里唯一能读到的会话：`session.update` 的字段分发用例以它为目标。
const KNOWN: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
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

    fn prepare(&self, dependencies: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(dependencies)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, dependencies: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(AgentRuntimeService {
            api: Box::new(dependencies.clone()),
        }))
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(SessionService {
            api: Box::new(NoSessions),
        }))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 定义目录的替身：只回答查询，写入与来源注册按不支持处理。
struct FakeCatalog {
    /// 目录里的全部定义；[`SubagentCatalogBackend::get`] 按名称查找。
    definitions: Vec<AgentDefinition>,
}

impl SubagentCatalogBackend for FakeCatalog {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        Ok(self.definitions.clone())
    }

    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.definitions
            .iter()
            .find(|definition| definition.name == name)
            .cloned()
            .ok_or_else(|| AgentCatalogError::NotFound(name.to_owned()))
    }

    fn create(
        &self,
        _source: AgentSource,
        _name: &str,
        _fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(AgentCatalogError::Unsupported(
            "this source is read only".to_owned(),
        ))
    }

    fn update(
        &self,
        _source: AgentSource,
        _name: &str,
        _fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(AgentCatalogError::Unsupported(
            "this source is read only".to_owned(),
        ))
    }

    fn remove(
        &self,
        _source: AgentSource,
        _name: &str,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(AgentCatalogError::Unsupported(
            "this source is read only".to_owned(),
        ))
    }

    fn register_provider(&self, _provider: Arc<dyn AgentProvider>) -> AgentProviderId {
        0
    }

    fn unregister_provider(&self, _id: AgentProviderId) {}
}

/// 在会话路由之前向宿主发布定义目录，供带 `agent` 的输入解析定义。
struct CatalogPlugin;

impl Plugin for CatalogPlugin {
    type Config = Vec<AgentDefinition>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.session_controller.catalog"
    }

    fn prepare(&self, definitions: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(definitions)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, definitions: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(SubagentCatalogService::new(FakeCatalog {
            definitions: definitions.clone(),
        })))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 会话服务的替身：这里的请求不经过会话接口，所有操作一律报会话不存在，只有读取
/// [`KNOWN`] 时返回一个会话，供 `session.update` 的字段分发用例使用。
struct NoSessions;

impl SessionApi for NoSessions {
    fn create_session(
        &self,
        _params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn open_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _cwd: Option<std::path::PathBuf>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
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
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn list_sessions(
        &self,
        _params: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn get_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        Box::pin(async move {
            (session_id.as_str() == KNOWN)
                .then(|| known_session(session_id))
                .ok_or(SessionError::NotFound)
        })
    }

    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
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
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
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
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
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
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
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
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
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
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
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
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        Box::pin(async {
            Err(RewindMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }

    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async { Err(ResetMessagesError(MessageWriteError::SessionNotFound)) })
    }
}

/// [`KNOWN`] 对应的会话：只有身份信息，标题与标签都为空。
fn known_session(session_id: &SessionId) -> SessionResponse {
    SessionResponse {
        info: SessionInfo {
            id: session_id.clone(),
            directory: std::path::PathBuf::from("."),
            project_id: "default".to_owned(),
            version: None,
            time: SessionTime::default(),
            parent_id: None,
        },
        title: None,
        tag: None,
        metadata: Default::default(),
        file_size: None,
        message_count: None,
    }
}

/// 标签服务替身：记录收到的 `(会话, 标签)`，并按脚本决定是否失败。
struct FakeTags {
    calls: Arc<std::sync::Mutex<Vec<(String, Option<String>)>>>,
    failure: Option<MetaError>,
}

impl Clone for FakeTags {
    fn clone(&self) -> Self {
        Self {
            calls: Arc::clone(&self.calls),
            failure: self.failure.clone(),
        }
    }
}

impl SessionMetaTagApi for FakeTags {
    fn get_tag<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<String>, MetaError>> {
        Box::pin(async move { Ok(None) })
    }

    fn set_tag<'a>(
        &'a self,
        session_id: &'a SessionId,
        tag: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .expect("tag calls lock")
                .push((session_id.to_string(), tag.map(str::to_owned)));
            match &self.failure {
                Some(error) => Err(error.clone()),
                None => Ok(()),
            }
        })
    }

    fn set_archived<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _archived: bool,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(async move { Ok(()) })
    }
}

/// 归档服务替身：记录收到的 `(会话, 是否归档)`，一律成功。
struct FakeArchive {
    calls: Arc<std::sync::Mutex<Vec<(String, bool)>>>,
}

impl Clone for FakeArchive {
    fn clone(&self) -> Self {
        Self {
            calls: Arc::clone(&self.calls),
        }
    }
}

impl SessionArchiveApi for FakeArchive {
    fn archive_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        archived: bool,
    ) -> BoxFuture<'a, Result<(), ArchiveError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .expect("archive calls lock")
                .push((session_id.to_string(), archived));
            Ok(())
        })
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<DeleteReport, ArchiveError>> {
        Box::pin(async move { Err(ArchiveError::NotFound) })
    }

    fn cleanup_expired_sessions<'a>(
        &'a self,
        _older_than: Duration,
    ) -> BoxFuture<'a, CleanupResult> {
        Box::pin(async move { CleanupResult::default() })
    }
}

/// 向宿主发布标签与归档服务的替身。
struct FieldServices {
    tags: Arc<FakeTags>,
    archive: Arc<FakeArchive>,
}

impl Plugin for FieldServices {
    type Config = Self;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.session_controller.field_services"
    }

    fn prepare(&self, services: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(services)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, services: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(SessionMetaTagService {
            api: Box::new((*services.tags).clone()),
        }))
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(SessionArchiveService {
            api: Box::new((*services.archive).clone()),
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

/// 以默认替身启动宿主，并在挂载会话路由之前发布标签与归档服务的替身。
///
/// 标签服务替身按 `tag_failure` 决定写入是否失败；返回的句柄用来读取两个替身收到的调用。
async fn start_with_fields(
    tag_failure: Option<MetaError>,
) -> (Host, Arc<FakeTags>, Arc<FakeArchive>) {
    let host = start().await;
    let tags = Arc::new(FakeTags {
        calls: Arc::default(),
        failure: tag_failure,
    });
    let archive = Arc::new(FakeArchive {
        calls: Arc::default(),
    });
    let plugin = FieldServices {
        tags: Arc::clone(&tags),
        archive: Arc::clone(&archive),
    };
    let services = FieldServices {
        tags: Arc::clone(&tags),
        archive: Arc::clone(&archive),
    };
    host.host
        .context()
        .plugin(plugin, services)
        .await
        .expect("field services plugin")
        .ready()
        .await
        .expect("field services ready");
    (host, tags, archive)
}

/// 以默认替身启动宿主，并在挂载会话路由之前发布定义目录。
async fn start_with_catalog(definitions: Vec<AgentDefinition>) -> Host {
    let host = start().await;
    host.host
        .context()
        .plugin(CatalogPlugin, definitions)
        .await
        .expect("catalog plugin")
        .ready()
        .await
        .expect("catalog ready");
    host
}

/// 一份定义：系统提示由名称派生，工具约束与模型由用例给出。
fn definition(
    name: &str,
    tools: Option<&[&str]>,
    disallowed: &[&str],
    model: Option<&str>,
) -> AgentDefinition {
    AgentDefinition {
        name: name.to_owned(),
        description: format!("the {name} definition"),
        source: AgentSource::Project,
        path: format!(".cac/agents/{name}.md"),
        system_prompt: format!("You are the {name} agent."),
        config: AgentConfig {
            tools: tools.map(|names| names.iter().map(|name| (*name).to_owned()).collect()),
            disallowed_tools: disallowed.iter().map(|name| (*name).to_owned()).collect(),
            model: model.map(str::to_owned),
            ..AgentConfig::default()
        },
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
        interactive: true,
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

/// 同一会话第二次带不同模型：HTTP 层不拦、不丢参数，交给 Runtime 的准入阶段处理。
#[tokio::test]
async fn prompt_async_accepts_a_second_model_for_the_same_session() {
    let host = start().await;
    host.mount().await;
    for (text, model) in [("hello", "model-a"), ("again", "model-b")] {
        let response = host
            .send(
                axum::http::Method::POST,
                PROMPT_PATH,
                &prompt_body_with_model(text, "provider", model),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::ACCEPTED,
            "a changed model must not be rejected by the HTTP boundary"
        );
    }
    let runs = host.runtime.runs.lock().expect("runs lock");
    assert_eq!(runs.len(), 2);
    assert_eq!(
        runs[1].2.model,
        Some(ModelRef::new("provider", "model-b")),
        "the runtime is the only place that decides how a changed model is applied"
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

/// `session_update` 在 v1 和 v2 都已注册：会话不存在时返回 404，而不是报告更新成功；
/// 没有写入路径的字段在分发之前就被拒绝。凭据校验由宿主统一完成，不在这里重复。
#[tokio::test]
async fn session_update_is_served_on_both_versions() {
    let host = start().await;
    host.mount().await;

    for path in [
        format!("/api/v2/session/{SESSION}"),
        format!("/api/v1/session/{SESSION}"),
    ] {
        let response = host
            .send(
                axum::http::Method::PATCH,
                &path,
                r#"{"permission_mode":"plan"}"#,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            body_json(response).await["error"]["error_code"],
            "session.not_found",
            "{path}"
        );
    }

    // 标题有写入路径：先确认会话存在，不存在时报 404 而不是"更新成功"或"字段不支持"。
    let response = host
        .send(
            axum::http::Method::PATCH,
            &format!("/api/v2/session/{SESSION}"),
            r#"{"title":"renamed"}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        body_json(response).await["error"]["error_code"],
        "session.not_found"
    );

    // 没有写入路径的契约字段在分发之前按无效请求拒绝。
    let response = host
        .send(
            axum::http::Method::PATCH,
            &format!("/api/v2/session/{SESSION}"),
            r#"{"metadata":{"k":"v"}}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// `session.update` 把 `tag` 交给标签服务：字符串是写入，显式 `null` 是移除。
#[tokio::test]
async fn session_update_hands_the_tag_to_the_tag_service() {
    let (host, tags, _archive) = start_with_fields(None).await;
    host.mount().await;
    let path = format!("/api/v2/session/{KNOWN}");

    let response = host
        .send(axum::http::Method::PATCH, &path, r#"{"tag":"foo"}"#)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_json(response).await["id"], KNOWN);

    let response = host
        .send(axum::http::Method::PATCH, &path, r#"{"tag":null}"#)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        tags.calls.lock().expect("tag calls lock").as_slice(),
        [
            (KNOWN.to_owned(), Some("foo".to_owned())),
            (KNOWN.to_owned(), None),
        ],
    );
}

/// 标签服务的拒绝与会话未激活都是请求问题：400 并带回原因。
#[tokio::test]
async fn session_update_reports_tag_rejections_as_invalid_requests() {
    for (failure, message) in [
        (
            MetaError::Rejected {
                plugin_name: "session-meta-tag".to_owned(),
                name: "tag".to_owned(),
                reason: "tag is reserved: archived".to_owned(),
            },
            "tag is reserved: archived",
        ),
        (
            MetaError::NotActive {
                session_id: KNOWN.to_owned(),
            },
            "session is not active",
        ),
    ] {
        let (host, _tags, _archive) = start_with_fields(Some(failure)).await;
        host.mount().await;
        let response = host
            .send(
                axum::http::Method::PATCH,
                &format!("/api/v1/session/{KNOWN}"),
                r#"{"tag":"foo"}"#,
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{message}");
        assert_eq!(body_json(response).await["error"]["message"], message);
    }
}

/// 标签服务或归档服务没有挂载时，带对应字段的请求不能报告成功。
#[tokio::test]
async fn session_update_fails_when_a_field_service_is_unavailable() {
    let host = start().await;
    host.mount().await;
    for body in [r#"{"tag":"foo"}"#, r#"{"time":{"archived":1}}"#] {
        let response = host
            .send(
                axum::http::Method::PATCH,
                &format!("/api/v2/session/{KNOWN}"),
                body,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{body}"
        );
    }
}

/// `time.archived` 有值即归档，缺省即取消归档；显式 `null` 被契约的解析器按非法请求体拒绝。
#[tokio::test]
async fn session_update_hands_time_archived_to_the_archive_service() {
    let (host, _tags, archive) = start_with_fields(None).await;
    host.mount().await;
    let path = format!("/api/v2/session/{KNOWN}");

    for body in [r#"{"time":{"archived":1}}"#, r#"{"time":{}}"#] {
        let response = host.send(axum::http::Method::PATCH, &path, body).await;
        assert_eq!(response.status(), StatusCode::OK, "{body}");
    }
    let response = host
        .send(
            axum::http::Method::PATCH,
            &path,
            r#"{"time":{"archived":null}}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        archive.calls.lock().expect("archive calls lock").as_slice(),
        [(KNOWN.to_owned(), true), (KNOWN.to_owned(), false)],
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

/// `agent` 命中定义时，系统提示、工具约束与模型都写进交给 Runtime 的实例配置。
#[tokio::test]
async fn agent_selects_the_definition() {
    let host = start_with_catalog(vec![definition(
        "reviewer",
        Some(&["Read", "Grep"]),
        &["Bash"],
        Some("acme/opus"),
    )])
    .await;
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
    assert_eq!(options.system_prompt, "You are the reviewer agent.");
    assert_eq!(
        options.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["Grep".to_owned(), "Read".to_owned()]),
            deny: vec!["Bash".to_owned()],
        })
    );
    assert_eq!(options.model, Some(ModelRef::new("acme", "opus")));
}

/// 请求的白名单与定义的白名单取交集，黑名单取并集。
#[tokio::test]
async fn request_tools_are_intersected_with_the_definition() {
    let host = start_with_catalog(vec![definition(
        "reviewer",
        Some(&["Read", "Grep"]),
        &["Bash"],
        None,
    )])
    .await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "agent": "reviewer",
        "allowed_tools": ["Read", "Edit"],
        "tools": { "Grep": false },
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
            allow: Some(vec!["Read".to_owned()]),
            deny: vec!["Bash".to_owned(), "Grep".to_owned()],
        })
    );
}

/// 目录里没有这个名字时按请求问题拒绝，输入不会到达 Runtime。
#[tokio::test]
async fn an_unknown_agent_type_is_rejected_before_the_runtime() {
    let host = start_with_catalog(vec![definition("reviewer", None, &[], None)]).await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "agent": "absent",
    })
    .to_string();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body)
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = body_json(response).await;
    assert_eq!(body["code"], "validation");
    assert_eq!(body["detail"], "unknown agent type");
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());
}

/// 宿主没有发布定义目录时，带 `agent` 的输入按不可用拒绝，其余输入照常受理。
#[tokio::test]
async fn an_agent_type_without_a_catalogue_is_unavailable() {
    let host = start().await;
    host.mount().await;
    let body = serde_json::json!({
        "parts": [{ "type": "text", "text": "hello" }],
        "agent": "reviewer",
    })
    .to_string();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body)
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = body_json(response).await;
    assert_eq!(body["code"], "unavailable");
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());

    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &prompt_body("hello"))
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

/// 空白 `agent` 保持标签语义：不查目录，也不给实例补任何定义配置。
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
    assert!(options.system_prompt.is_empty());
    assert_eq!(options.tool_policy, None);
    assert_eq!(options.model, None);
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
