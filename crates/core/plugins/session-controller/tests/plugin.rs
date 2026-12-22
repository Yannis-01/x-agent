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
use context_management_contracts::context::system_prompt_request::SYSTEM_PROMPT_REQUEST_KEY;
use context_management_contracts::session::service::{
    SessionArchiveService, SessionMetaCwdService, SessionMetaService, SessionMetaTagService,
    SessionMetaTitleService, SessionService,
};
use context_management_contracts::session::session::SessionApi;
use context_management_contracts::session::session_archive::{
    ArchiveError, CleanupResult, DeleteReport, SessionArchiveApi,
};
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, MetaError, MetaReceipt, MetaSnapshot, MetaValue, SessionMetaApi,
    SessionMetaLifecycle, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_cwd::{
    CwdChange, CwdError, SessionMetaCwdApi,
};
use context_management_contracts::session::session_meta_tag::SessionMetaTagApi;
use context_management_contracts::session::session_meta_title::{SessionMetaTitleApi, TitleSource};
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, ForkError, InsertMessageError, ListSessionsParams, Message,
    MessageId, MessageRange, MessageRevision, MessageView, MessageWriteError, ParentType,
    ReplaceMessageError, ResetMessagesError, RewindMessageError, SessionCloseReason, SessionError,
    SessionHandle, SessionInfo, SessionLogEntry, SessionResponse, SessionTime,
};
use context_management_contracts::transcript::AppendReceipt;
use cordis_plugin_sdk::{
    FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility,
    sdk::PropertyContextExt,
};
use core_contracts::{ModelRef as SessionModelRef, ModelRouteScope, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use futures_util::future::BoxFuture;
use model_access_contracts::ModelSelectionError;
use model_selection_contracts::{
    ModelSync, SessionModelRequest, SessionModelUpdate, SessionModelUpdateFuture,
    TranscriptModelError, TranscriptModelSelect, TranscriptModelSelector, TranscriptModelWrite,
    TranscriptModelWriter,
};
use session_state_contracts::{
    AcquireRequest, AcquireTarget, EnqueueRequest, PromptMode, WorkCancelAction,
    WorkCancelDecision, WorkCancelRequest, WorkCancelWaterfall, WorkDisplay, WorkKind, WorkPayload,
    WorkSource,
};
use std::{
    convert::Infallible,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use subagent_contracts::SubagentError;
use subagent_contracts::SubagentMetadataService;
use subagent_contracts::subagent::{
    SubagentMetadata, SubagentMetadataLocation, SubagentMetadataStore, SubagentStatus,
};
use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentFields, AgentProvider, AgentProviderId,
    AgentSource, SubagentCatalogBackend, SubagentCatalogService,
};
use tower::ServiceExt;

const SESSION: &str = "session-1";
/// 替身会话服务里唯一能读到的会话：`session.update` 的字段分发用例以它为目标。
const KNOWN: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
/// 会话替身里登记了标题的会话：改名与权限模式共用同一个更新端点。
const TITLE_SESSION: &str = "session-title";
const PROMPT_PATH: &str = "/api/v2/session/session-1/prompt_async";
const ABORT_PATH: &str = "/api/v2/session/session-1/abort";
const OTHER_SESSION_ABORT_PATH: &str = "/api/v2/session/session-2/abort";
const STATUS_PATH: &str = "/api/v2/session/status";
/// cwd 替身里不存在的会话：`cd` 端点应报告 404。
const MISSING_SESSION: &str = "missing-session";
/// cwd 替身返回可选字段齐全的会话：`cd` 的会话映射必须原样搬运这些字段。
const RICH_SESSION: &str = "session-rich";
const CD_PATH: &str = "/api/v2/session/session-1/cd";
const PREEMPT_CANCEL_PATH: &str =
    "/api/v2/session/0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0/preempt_cancel";

/// 记录收到的请求并返回固定结果的 Runtime 替身；克隆之间共享同一份记录。
struct FakeRuntime {
    steering: Arc<std::sync::Mutex<Vec<Option<bool>>>>,
    runs: Arc<std::sync::Mutex<Vec<(String, Prompt, AgentOptions)>>>,
    aborts: Arc<std::sync::Mutex<Vec<String>>>,
    /// 收到的未确认撤销请求。
    cancel_works: Arc<std::sync::Mutex<Vec<WorkCancelRequest>>>,
    settled_prompts: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    snapshots: Arc<std::sync::Mutex<Vec<AgentSnapshot>>>,
    list_error: Option<AgentError>,
    run_error: Option<AgentError>,
}

impl Clone for FakeRuntime {
    fn clone(&self) -> Self {
        Self {
            runs: Arc::clone(&self.runs),
            steering: Arc::clone(&self.steering),
            aborts: Arc::clone(&self.aborts),
            cancel_works: Arc::clone(&self.cancel_works),
            settled_prompts: Arc::clone(&self.settled_prompts),
            snapshots: Arc::clone(&self.snapshots),
            list_error: self.list_error,
            run_error: self.run_error,
        }
    }
}

impl FakeRuntime {
    fn new() -> Self {
        Self {
            runs: Arc::new(std::sync::Mutex::new(Vec::new())),
            steering: Arc::default(),
            aborts: Arc::new(std::sync::Mutex::new(Vec::new())),
            cancel_works: Arc::new(std::sync::Mutex::new(Vec::new())),
            settled_prompts: Arc::new(std::sync::Mutex::new(Vec::new())),
            snapshots: Arc::new(std::sync::Mutex::new(Vec::new())),
            list_error: None,
            run_error: None,
        }
    }
}

impl AgentRuntimeApi for FakeRuntime {
    fn run_agent<'a>(
        &'a self,
        request: agent_runtime_contracts::execution_and_scheduling::RunAgentRequest,
    ) -> BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(async move {
            self.steering.lock().unwrap().push(request.steer);
            let mut runs = self.runs.lock().expect("runs lock");
            runs.push((
                request.session_id.to_string(),
                request.prompt,
                request.agent_options,
            ));
            if let Some(error) = self.run_error {
                return Err(error);
            }
            Ok(RunAgentReceipt {
                submission_id: format!("submission-{}", runs.len()).into(),
                instance_id: "instance-1".into(),
                disposition: RunDisposition::Queued {
                    position: runs.len(),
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
                disposition: AbortDisposition::NotRunning,
            })
        })
    }

    /// 模拟用户看到的执行已被替换，不能退化成当前目标中断。
    fn abort_run<'a>(
        &'a self,
        _sid: &'a SessionId,
        _expected: agent_runtime_contracts::execution_and_scheduling::RunId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(async { Err(AgentError::NotFound) })
    }

    /// 只返回 Runtime 当前持有的活动 Run。
    fn active_run(
        &self,
        sid: &SessionId,
    ) -> Result<Option<agent_runtime_contracts::execution_and_scheduling::RunId>, AgentError> {
        let status = self.status(sid)?.agent_state.status;
        Ok((status == VisibilityStatus::Busy).then(|| "observed-run".into()))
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
    type Config = (FakeRuntime, NoSessions);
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
        let runtime = dependencies.0.clone();
        ctx.on(cordis_plugin_sdk::Listener::<WorkCancelWaterfall>::around(
            move |_, request: WorkCancelRequest, _next| {
                let runtime = runtime.clone();
                Box::pin(async move {
                    let decision = match request.action {
                        WorkCancelAction::SettleRemoved => {
                            runtime
                                .settled_prompts
                                .lock()
                                .expect("settled prompts lock")
                                .push((request.session_id.to_string(), request.work_id));
                            WorkCancelDecision::Settled
                        }
                        WorkCancelAction::CancelUnconfirmed => {
                            let consumed = request.work_id == "prompt-running";
                            runtime
                                .cancel_works
                                .lock()
                                .expect("cancel works lock")
                                .push(request);
                            if consumed {
                                WorkCancelDecision::Consumed
                            } else {
                                WorkCancelDecision::NotFound
                            }
                        }
                    };
                    Ok::<_, cordis_plugin_sdk::CallbackError>(decision)
                })
            },
        )
        .options(cordis_plugin_sdk::ListenerOptions::global()))
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(AgentRuntimeService {
            api: Box::new(dependencies.0.clone()),
        }))
        .map_err(io::Error::other)?;
        // 会话与标题替身共用一份标题状态：改名之后重新读取会话就能看到生效的标题。
        let title = Arc::new(std::sync::Mutex::new(None::<String>));
        ctx.provide(Arc::new(SessionService {
            api: Box::new(NoSessions {
                title: Arc::clone(&title),
                ..dependencies.1.clone()
            }),
        }))
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(SessionMetaTitleService {
            api: Box::new(FakeTitles { title }),
        }))
        .map_err(io::Error::other)?;
        // 工作目录端点的 session-meta-cwd 是本插件的必选依赖：缺了它插件不激活，所以总是发布替身。
        // 替身按入参决定结果，不访问文件系统。
        ctx.provide(Arc::new(SessionMetaCwdService {
            api: Box::new(FakeCwd),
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

/// 会话服务的替身：默认所有操作一律报会话不存在，只有读取 [`KNOWN`] 时返回一个会话，供
/// `session.update` 的字段分发用例使用；读取 [`TITLE_SESSION`] 时返回带当前标题的会话，供改名
/// 用例使用。
///
/// 子会话用例可以预置 `children`（`list_children` 的返回值）与 `details`（`get_session` 按标识
/// 返回的详情）；两者分开是为了让用例构造"列表里有、详情里没有"的竞态，而不必改替身代码。
#[derive(Clone, Default)]
struct NoSessions {
    /// 创建用例记录传给会话服务的原始参数，未启用时仍返回 NotFound。
    created: Option<Arc<std::sync::Mutex<Vec<CreateSessionParams>>>>,
    /// 改名用例共享的当前标题。
    title: Arc<std::sync::Mutex<Option<String>>>,
    /// `list_children` 返回的下级会话。
    children: Vec<SessionResponse>,
    /// `get_session` 按标识返回的会话详情。
    details: Vec<SessionResponse>,
}

impl SessionApi for NoSessions {
    fn create_session(
        &self,
        params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        use context_management_contracts::session::{SessionContext, SessionDirectory};
        Box::pin(async move {
            let created = self.created.as_ref().ok_or(SessionError::NotFound)?;
            created.lock().unwrap().push(params);
            Ok(SessionHandle {
                context: SessionContext {
                    session_id: SessionId::from(KNOWN),
                    workspace: SessionDirectory {
                        id: None,
                        cwd: None,
                    },
                    original_cwd: Default::default(),
                    session_cwd: Default::default(),
                    session_project_dir: Default::default(),
                    parent_session_id: None,
                },
                generation: 1,
            })
        })
    }

    fn open_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _cwd: Option<std::path::PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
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
        _reason: Option<SessionCloseReason>,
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
            if session_id.as_str() == TITLE_SESSION {
                let mut session = known_session(session_id);
                session.title = self.title.lock().expect("title lock").clone();
                return Ok(session);
            }
            self.details
                .iter()
                .find(|response| &response.info.id == session_id)
                .cloned()
                .or_else(|| (session_id.as_str() == KNOWN).then(|| known_session(session_id)))
                .ok_or(SessionError::NotFound)
        })
    }

    fn list_children<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SessionResponse>, ForkError>> {
        Box::pin(async move { Ok(self.children.clone()) })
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
            parent_type: None,
        },
        title: None,
        tag: None,
        metadata: Default::default(),
        file_size: None,
        message_count: None,
    }
}

/// 标签服务替身记录的调用：会话与目标标签。
type TagCalls = Vec<(String, Option<String>)>;

/// 标签服务替身：记录收到的 `(会话, 标签)`，并按脚本决定是否失败。
struct FakeTags {
    calls: Arc<std::sync::Mutex<TagCalls>>,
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

/// 标题服务的替身：用户命名写进与 [`NoSessions`] 共用的标题状态，模拟 `custom_title`
/// 落盘后重新读取会话就能看到新标题。
struct FakeTitles {
    title: Arc<std::sync::Mutex<Option<String>>>,
}

impl SessionMetaTitleApi for FakeTitles {
    fn get_title<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<String>, MetaError>> {
        Box::pin(async { Ok(self.title.lock().expect("title lock").clone()) })
    }

    fn save_custom_title<'a>(
        &'a self,
        _session_id: &'a SessionId,
        title: &'a str,
        _source: TitleSource,
        _full_path: Option<std::path::PathBuf>,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        let title = title.trim().to_owned();
        Box::pin(async move {
            self.title.lock().expect("title lock").replace(title);
            Ok(())
        })
    }
}

/// 带插件路由、未启动监听的宿主路由器。
struct Host {
    host: Runtime,
    runtime: Arc<FakeRuntime>,
    /// 真实 Session State 服务，供测试预置和核对队列。
    state: Arc<session_state_contracts::SessionStateService>,
    router: Router,
}

/// session-meta-cwd 的替身：不访问文件系统，按入参决定结果。
///
/// - 会话 ID 为 [`MISSING_SESSION`] 时一律 `NotFound`；
/// - `cd` 的目标目录含 `not-a-directory` → `InvalidDirectory`；
/// - `cd` 显式 `trust=false` 且目录含 `untrusted` → `NotTrusted`；
/// - 其余按成功返回：`cd` 的会话目录就是目标目录，未经 `trust=true` 的未受信任目录 `trusted` 为假。
struct FakeCwd;

impl SessionMetaCwdApi for FakeCwd {
    fn set_cwd<'a>(
        &'a self,
        session_id: &'a SessionId,
        target_dir: std::path::PathBuf,
        trust: Option<bool>,
    ) -> BoxFuture<'a, Result<CwdChange, CwdError>> {
        Box::pin(async move {
            if session_id.as_str() == MISSING_SESSION {
                return Err(CwdError::NotFound);
            }
            let target = target_dir.to_string_lossy();
            if target.contains("not-a-directory") {
                return Err(CwdError::InvalidDirectory(target_dir));
            }
            if trust == Some(false) && target.contains("untrusted") {
                return Err(CwdError::NotTrusted(target_dir));
            }
            let trusted = trust == Some(true) || !target.contains("untrusted");
            Ok(CwdChange {
                session: session_response(session_id, target_dir.clone()),
                previous_directory: std::path::PathBuf::from("/previous-directory"),
                directory: target_dir,
                trusted,
            })
        })
    }
}

/// cwd 替身返回的会话：工作目录就是切换后的目录。
///
/// [`RICH_SESSION`] 额外带上所有可选的会话字段，其余会话只带必填字段——后者用来覆盖“没有值的可选
/// 字段不能写成显式 `null`”。
fn session_response(session_id: &SessionId, directory: std::path::PathBuf) -> SessionResponse {
    let rich = session_id.as_str() == RICH_SESSION;
    let mut metadata = serde_json::Map::new();
    if rich {
        metadata.insert("metadata".to_owned(), serde_json::json!({"meta": "value"}));
    }
    SessionResponse {
        info: SessionInfo {
            id: session_id.clone(),
            directory,
            project_id: "default".to_owned(),
            version: rich.then(|| "1.2.3".to_owned()),
            time: SessionTime {
                created: Some(1_700_000_000_000),
                updated: rich.then_some(1_700_000_001_000),
                archived: None,
            },
            parent_id: rich.then(|| SessionId::from("session-parent")),
            parent_type: None,
        },
        title: rich.then(|| "rich session".to_owned()),
        tag: rich.then(|| "team".to_owned()),
        metadata,
        file_size: rich.then_some(4096),
        message_count: rich.then_some(42),
    }
}

/// 以默认替身启动宿主：Runtime 正常受理。
async fn start() -> Host {
    start_with(FakeRuntime::new()).await
}

async fn start_with(runtime: FakeRuntime) -> Host {
    start_with_sessions(runtime, NoSessions::default()).await
}

/// 以指定的会话服务替身启动宿主：子会话用例据此预置下级会话。
async fn start_with_sessions(runtime: FakeRuntime, sessions: NoSessions) -> Host {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context = host.context();
    codeagent_plugin_session_state::SessionStatePlugin
        .activate(&context)
        .await
        .expect("session state plugin")
        .ready()
        .await
        .expect("session state ready");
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
        .plugin(Dependencies, ((*runtime).clone(), sessions))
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
    let state = context
        .reflect()
        .get::<session_state_contracts::SessionStateService>(ServiceVisibility::Published)
        .expect("session state lookup")
        .expect("session state published");
    Host {
        host,
        runtime,
        state,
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

/// 会话元数据的替身：只实现快照读取；写入与删除在 `session.children` 路径上不会发生。
#[derive(Clone, Default)]
struct FakeSessionMetas {
    /// `(plugin_name, name)` 到当前值的快照。
    snapshot: MetaSnapshot,
    /// 收到的写入参数。
    writes: Arc<std::sync::Mutex<Vec<SetSessionMetaParams>>>,
}

impl SessionMetaApi for FakeSessionMetas {
    fn set_session_meta<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        self.writes
            .lock()
            .expect("writes lock")
            .push(params.clone());
        Box::pin(async move {
            Ok(MetaReceipt {
                session_id: params.session_id,
                transcript_revision: 1,
                metadata_projection_revision: 1,
                projection_version: 1,
                changed_entries: Vec::new(),
                effective_snapshot: MetaSnapshot::default(),
            })
        })
    }

    fn get_session_meta<'a>(
        &'a self,
        _session_id: &'a SessionId,
        plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        Box::pin(async move {
            Ok(self
                .snapshot
                .get(&(plugin_name.to_owned(), name.to_owned()))
                .cloned())
        })
    }

    fn get_session_metas<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>> {
        Box::pin(async move { Ok(self.snapshot.clone()) })
    }

    fn delete_session_meta_key<'a>(
        &'a self,
        _params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        unreachable!("session.children never deletes session metadata")
    }

    fn delete_session_meta<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        unreachable!("session.children never deletes session metadata")
    }
}

/// 元数据门闩的替身：`session.children` 只读元数据，不经过生命周期。
struct NoMetaLifecycle;

impl SessionMetaLifecycle for NoMetaLifecycle {
    fn session_opened(&self, _session_id: &SessionId) -> u64 {
        0
    }

    fn begin_closing(&self, _session_id: &SessionId) -> Option<u64> {
        None
    }

    fn finish_closing<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _generation: u64,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// 子代理元数据存储的替身：按 `(父会话, 子代理)` 预置正文，读取只读。
#[derive(Clone, Default)]
struct FakeSubagentMetadata {
    /// 预置的元数据：位置与正文。
    records: Vec<((String, String), SubagentMetadata)>,
}

impl FakeSubagentMetadata {
    /// 追加一份预置元数据。
    fn with(mut self, parent: &str, agent: &str, metadata: SubagentMetadata) -> Self {
        self.records
            .push(((parent.to_owned(), agent.to_owned()), metadata));
        self
    }
}

impl SubagentMetadataStore for FakeSubagentMetadata {
    fn write_metadata<'a>(
        &'a self,
        _location: &'a SubagentMetadataLocation,
        _metadata: SubagentMetadata,
    ) -> BoxFuture<'a, Result<(), SubagentError>> {
        unreachable!("session.children only reads subagent metadata")
    }

    fn read_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
    ) -> BoxFuture<'a, Result<Option<SubagentMetadata>, SubagentError>> {
        Box::pin(async move {
            let key = (
                location.parent_session_id.to_string(),
                location.agent_id.to_string(),
            );
            Ok(self
                .records
                .iter()
                .find(|(recorded, _)| *recorded == key)
                .map(|(_, metadata)| metadata.clone()))
        })
    }
}

/// 在挂载会话路由之前发布会话元数据与子代理元数据的替身。
#[derive(Clone)]
struct MetaServices {
    /// 会话元数据替身。
    metas: FakeSessionMetas,
    /// 子代理元数据替身。
    metadata: FakeSubagentMetadata,
}

impl Plugin for MetaServices {
    type Config = Self;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.session_controller.meta_services"
    }

    fn prepare(&self, services: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(services)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, services: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(SessionMetaService {
            api: Box::new(services.metas.clone()),
            lifecycle: Box::new(NoMetaLifecycle),
        }))
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(SubagentMetadataService {
            metadata_store: Arc::new(services.metadata.clone()),
        }))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 以预置的下级会话、会话元数据与子代理元数据启动宿主。
async fn start_with_children(
    sessions: NoSessions,
    metas: FakeSessionMetas,
    metadata: FakeSubagentMetadata,
) -> Host {
    let host = start_with_sessions(FakeRuntime::new(), sessions).await;
    let plugin = MetaServices {
        metas: metas.clone(),
        metadata: metadata.clone(),
    };
    host.host
        .context()
        .plugin(plugin, MetaServices { metas, metadata })
        .await
        .expect("meta services plugin")
        .ready()
        .await
        .expect("meta services ready");
    host
}

/// 构造一条子会话详情：父会话、消息条数与创建/修改时间由用例给出。
fn child_session(
    id: &str,
    parent: &str,
    message_count: u64,
    created: u64,
    updated: u64,
) -> SessionResponse {
    SessionResponse {
        info: SessionInfo {
            id: SessionId::from(id),
            directory: std::path::PathBuf::from("."),
            project_id: "default".to_owned(),
            version: None,
            time: SessionTime {
                created: Some(created),
                updated: Some(updated),
                archived: None,
            },
            parent_id: Some(SessionId::from(parent)),
            parent_type: Some(ParentType::Parent),
        },
        title: None,
        tag: None,
        metadata: Default::default(),
        file_size: None,
        message_count: Some(message_count),
    }
}

/// 固定时刻：元数据里的时间是 RFC 3339，响应里是 Unix 毫秒。
fn utc(text: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(text)
        .expect("the fixture timestamp is RFC 3339")
        .with_timezone(&chrono::Utc)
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

/// 向真实 SessionState 登记一条可由公开接口撤销的 Prompt。
fn enqueue_pending_prompt(host: &Host, id: &str) {
    host.state
        .api
        .enqueue(EnqueueRequest {
            session_id: SessionId::from(KNOWN),
            id: id.to_owned(),
            owner: "agent_runtime".to_owned(),
            principal: "launcher".to_owned(),
            source: WorkSource::Client,
            kind: WorkKind::Prompt,
            payload: WorkPayload::Prompt {
                mode: PromptMode::NextRun,
                key: "default".to_owned(),
                data: Arc::new(()),
            },
            display: Some(WorkDisplay {
                text: id.to_owned(),
            }),
        })
        .expect("enqueue pending prompt");
}

/// 构造一份实例快照；`status` 即 Runtime 由实例事实与 Run/Loop 算出的 idle/busy。
fn snapshot(session: &str, status: VisibilityStatus) -> AgentSnapshot {
    AgentSnapshot {
        identity: AgentIdentity {
            runtime_id: "runtime-test".into(),
            session_id: SessionId::from(session),
            agent_instance_id: format!("{session}-instance").into(),
            agent_id: format!("{session}-agent").into(),
            agent_name: "agent".into(),
            agent_type: String::new(),
            source: None,
            main_session_id: SessionId::from(session),
            parent_session_id: None,
            main_agent_id: format!("{session}-agent").into(),
            parent_agent_id: None,
        },
        agent_state: AgentState {
            status,
            loop_status: LoopStatus::Idle,
            agent_status: AgentStatus::Idle,
        },
        interactive: true,
    }
}

/// 不接受伪造执行者，对其他主体隐藏就绪记录且拒绝跨主体撤销。
#[tokio::test]
async fn command_queue_checks_identity_and_command_allowlist() {
    use axum::http::Method;
    let host = start().await;
    host.mount().await;
    let path = format!("/api/v2/session/{KNOWN}/queue");
    let body = r#"{"kind":"command","name":"compact","arguments":{"providerID":"provider","modelID":"model"}}"#;
    for (invalid, message) in [
        (body.replace("compact", "other"), "invalid command"),
        (body.replace("command", "prompt"), "invalid command"),
        (body.replace("provider\"", "\""), "invalid command"),
        (
            body.replace("\"model\"", "\"model\",\"direction\":\"from\""),
            "invalid command",
        ),
        (
            body.replace("\"model\"", "\"model\",\"messageID\":\"m1\""),
            "invalid command",
        ),
        (
            body.replace("\"kind\"", "\"owner\":\"compact\",\"kind\""),
            "invalid JSON request body",
        ),
        (
            body.replace("\"compact\"", "42"),
            "invalid JSON request body",
        ),
    ] {
        let response = host.send(Method::POST, &path, &invalid).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            body_json(response).await["error"]["message"],
            message,
            "{invalid}"
        );
    }
    let accepted = body_json(host.send(Method::POST, &path, body).await).await;
    let id = accepted["commandUuid"].as_str().unwrap();
    let get = Request::builder()
        .uri(&path)
        .extension(RequestPrincipal::Device {
            owner_id: "other".into(),
        })
        .body(Body::empty())
        .unwrap();
    let view = body_json(host.router.clone().oneshot(get).await.unwrap()).await;
    assert!(view["readyCommand"].is_null());
    assert_eq!(view["items"], serde_json::json!([]));
    let delete = Request::builder()
        .method(Method::DELETE)
        .uri(format!("{path}/{id}"))
        .extension(RequestPrincipal::Device {
            owner_id: "other".into(),
        })
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        host.router.clone().oneshot(delete).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let view = body_json(host.send(Method::GET, &path, "").await).await;
    assert_eq!(view["readyCommand"], id);
}

/// 就绪命令可通过排队回执重连查询，在执行前可撤销且不能重复登记。
#[tokio::test]
async fn command_queue_recovers_and_removes_ready_command() {
    use axum::http::Method;
    let host = start().await;
    host.mount().await;
    let path = format!("/api/v2/session/{KNOWN}/queue");
    let body = r#"{"kind":"command","name":"compact","arguments":{"providerID":"provider","modelID":"model"}}"#;
    let accepted = host.send(Method::POST, &path, body).await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let receipt = body_json(accepted).await;
    assert_eq!(receipt.as_object().unwrap().len(), 2);
    assert!(receipt.get("position").is_some());
    let id = receipt["commandUuid"].as_str().unwrap();
    assert_eq!(
        host.send(Method::POST, &path, body).await.status(),
        StatusCode::CONFLICT
    );
    let response = host.send(Method::GET, &path, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let view = body_json(response).await;
    assert!(view["revision"].is_u64());
    assert_eq!(view["readyCommand"], id);
    assert_eq!(view["items"], serde_json::json!([]));
    let removed = host.send(Method::DELETE, &format!("{path}/{id}"), "").await;
    assert_eq!(removed.status(), StatusCode::OK);
    assert_eq!(body_json(removed).await, true);
    // 首条 Prompt 可立即执行，第二条才进入公开等待区。
    enqueue_pending_prompt(&host, "prompt-running");
    enqueue_pending_prompt(&host, "prompt-1");
    let view = body_json(host.send(Method::GET, &path, "").await).await;
    assert_eq!(view.get("readyCommand"), Some(&serde_json::Value::Null));
    let item = &view["items"][0];
    assert!(item["queuedAtMs"].is_u64(), "{view}");
    assert_eq!(
        item,
        &serde_json::json!({
            "commandUuid": "prompt-1", "kind": "prompt", "name": null,
            "status": "pending", "text": "prompt-1", "queuedAtMs": item["queuedAtMs"]
        })
    );
}

/// 插队撤销接口按输入顺序逐条删除仍在等待区的 Prompt。
#[tokio::test]
async fn preempt_cancel_removes_pending_prompts_in_input_order() {
    let host = start().await;
    host.mount().await;
    enqueue_pending_prompt(&host, "prompt-1");
    enqueue_pending_prompt(&host, "prompt-2");

    let response = host
        .send(
            axum::http::Method::POST,
            PREEMPT_CANCEL_PATH,
            r#"{"commandUuids":["prompt-1","prompt-2"]}"#,
        )
        .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        serde_json::json!({
            "results": [
                {"commandUuid": "prompt-1", "removed": true},
                {"commandUuid": "prompt-2", "removed": true}
            ]
        })
    );
    assert_eq!(
        *host.runtime.settled_prompts.lock().unwrap(),
        [
            (KNOWN.to_owned(), "prompt-1".to_owned()),
            (KNOWN.to_owned(), "prompt-2".to_owned()),
        ]
    );
}

/// 批量撤销逐条返回结果，失败项不影响同一请求中的其他条目。
#[tokio::test]
async fn preempt_cancel_reports_missing_and_duplicate_ids_without_failing_batch() {
    let host = start().await;
    host.mount().await;
    enqueue_pending_prompt(&host, "prompt-1");

    let response = host
        .send(
            axum::http::Method::POST,
            PREEMPT_CANCEL_PATH,
            r#"{"commandUuids":["prompt-1","missing","prompt-1"]}"#,
        )
        .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        serde_json::json!({
            "results": [
                {"commandUuid": "prompt-1", "removed": true},
                {"commandUuid": "missing", "removed": false, "reason": "not_found"},
                {"commandUuid": "prompt-1", "removed": false, "reason": "not_found"}
            ]
        })
    );
}

/// 已领取但尚未释放的 Prompt 不能再删除，并按契约报告为已消费。
#[tokio::test]
async fn preempt_cancel_reports_consumed_for_running_prompt() {
    let host = start().await;
    host.mount().await;
    enqueue_pending_prompt(&host, "prompt-running");
    host.state
        .api
        .acquire(AcquireRequest {
            session_id: SessionId::from(KNOWN),
            owner: "agent_runtime".to_owned(),
            principal: "launcher".to_owned(),
            target: AcquireTarget::StartPrompt {
                head: "prompt-running".to_owned(),
                cancel: CancellationToken::new(),
            },
        })
        .expect("acquire prompt");

    let response = host
        .send(
            axum::http::Method::POST,
            PREEMPT_CANCEL_PATH,
            r#"{"commandUuids":["prompt-running"]}"#,
        )
        .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        serde_json::json!({
            "results": [
                {"commandUuid": "prompt-running", "removed": false, "reason": "consumed"}
            ]
        })
    );
    assert_eq!(
        *host.runtime.cancel_works.lock().unwrap(),
        [WorkCancelRequest {
            session_id: SessionId::from(KNOWN),
            work_id: "prompt-running".into(),
            principal: "launcher".into(),
            action: WorkCancelAction::CancelUnconfirmed,
        }]
    );
}

/// 空数组和未知字段按请求校验失败，不进入队列操作。
#[tokio::test]
async fn preempt_cancel_rejects_invalid_request_body() {
    let host = start().await;
    host.mount().await;

    for body in [
        r#"{"commandUuids":[]}"#,
        r#"{"commandUuids":["x"],"extra":true}"#,
    ] {
        let response = host
            .send(axum::http::Method::POST, PREEMPT_CANCEL_PATH, body)
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            body_json(response).await["error"]["error_code"],
            "validation"
        );
    }
}

/// 普通 Prompt 的调度不取决于 queued；显式命令保留原有行为。
#[tokio::test]
async fn prompt_scheduling_ignores_queued_without_changing_explicit_commands() {
    let host = start().await;
    host.mount().await;
    for (mode, input_type) in [
        (Some(true), None),
        (Some(false), None),
        (None, None),
        (Some(true), Some("prompt")),
        (Some(true), Some("command")),
    ] {
        let mut input: serde_json::Value =
            serde_json::from_str(&prompt_body("same content")).unwrap();
        if let Some(queued) = mode {
            input["queued"] = serde_json::json!(queued);
        }
        if let Some(kind) = input_type {
            input["input_type"] = serde_json::json!(kind);
        }
        let reply = host
            .send(axum::http::Method::POST, PROMPT_PATH, &input.to_string())
            .await;
        assert_eq!(reply.status(), StatusCode::ACCEPTED);
    }
    assert_eq!(
        *host.runtime.steering.lock().unwrap(),
        [None, None, None, None, Some(false)]
    );
}

/// 首条与后续输入统一返回带稳定提交编号的排队回执。
#[tokio::test]
async fn prompt_async_accepts_input() {
    let host = start().await;
    host.mount().await;
    for (text, id) in [("hello", "submission-1"), ("next", "submission-2")] {
        let response = host
            .send(axum::http::Method::POST, PROMPT_PATH, &prompt_body(text))
            .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let receipt: core_wire::responses::prompt::AcceptedPromptResponse =
            serde_json::from_value(body_json(response).await).expect("accepted prompt response");
        assert_eq!(
            receipt.status,
            core_wire::responses::prompt::AcceptedPromptResponseStatus::Queued
        );
        assert_eq!(receipt.session_id, SESSION);
        assert_eq!(receipt.command_uuid.as_deref(), Some(id));
        assert!(receipt.prompt_id.is_empty());
    }
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (session, prompt, options) = &runs[0];
    assert_eq!(runs.len(), 2);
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
    assert!(options.presenter.tool_policy.is_none());
    assert!(
        options.presenter.model.is_none(),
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
        options.presenter.model,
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
        runs[1].2.presenter.model,
        Some(ModelRef::new("provider", "model-b")),
        "the runtime is the only place that decides how a changed model is applied"
    );
}

/// 请求显式给出的模型必须写成会话选模：后续不带模型的 Turn 与分叉都按它继承。
#[tokio::test]
async fn prompt_async_persists_the_requested_model_as_the_session_selection() {
    let (host, writer) = start_with_model_writer().await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_model("hello", "provider", "model"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        writer.writes(),
        [(
            SESSION.to_owned(),
            SessionModelRef {
                provider_id: Some("provider".to_owned()),
                model_id: "model".to_owned(),
            },
        )],
        "prompt_async must write the requested model back to the session selection"
    );
    // 本次 Run 仍按请求模型执行，不受写回影响。
    let runs = host.runtime.runs.lock().expect("runs lock");
    assert_eq!(
        runs[0].2.presenter.model,
        Some(ModelRef::new("provider", "model"))
    );
}

/// 没有显式模型时不触碰会话选模：沿用会话已保存的选择。
#[tokio::test]
async fn prompt_async_without_a_model_keeps_the_session_selection() {
    let (host, writer) = start_with_model_writer().await;
    host.mount().await;
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &prompt_body("hello"))
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(
        writer.writes().is_empty(),
        "a request without a model must not rewrite the session selection"
    );
}

/// 写回失败不回滚已经受理的输入：本次 Run 照常执行，下一次显式模型会重新写入。
#[tokio::test]
async fn prompt_async_keeps_the_accepted_input_when_the_selection_cannot_be_persisted() {
    let (host, writer) = start_with_model_writer().await;
    writer.fail();
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_model("hello", "provider", "model"),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::ACCEPTED,
        "persisting the selection is a follow-up fact, not part of acceptance"
    );
    assert!(writer.writes().is_empty());
}

#[tokio::test]
async fn prompt_async_rejects_empty_input_without_reaching_the_runtime() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &prompt_body("  "))
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        body_json(response).await["error"]["details"]["validation_errors"][0]["path"][0],
        "parts"
    );
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());
}

#[tokio::test]
async fn invalid_sdk_inputs_report_fields_without_starting_a_turn() {
    use axum::http::Method;
    let host = start().await;
    host.mount().await;
    for (method, path, payload, field, option) in [
        (
            Method::POST,
            "/api/v1/session",
            r#"{"permission_mode":"bogus"}"#,
            "permission_mode",
            Some("plan"),
        ),
        (
            Method::POST,
            "/api/v2/session?directory=%2Ftmp&workspace=demo",
            r#"{"permission_mode":"bogus"}"#,
            "permission_mode",
            Some("plan"),
        ),
        (
            Method::PATCH,
            "/api/v2/session/unknown",
            r#"{"permission_mode":"bogus"}"#,
            "permission_mode",
            Some("bypassPermissions"),
        ),
        (Method::POST, PROMPT_PATH, "{}", "parts", None),
        (Method::POST, PROMPT_PATH, r#"{"parts":[]}"#, "parts", None),
        (
            Method::POST,
            PROMPT_PATH,
            r#"{"parts":[{"type":"text","text":"hello"}],"input_type":"invalid_type"}"#,
            "input_type",
            Some("command"),
        ),
    ] {
        let response = host.send(method, path, payload).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path} {field}");
        let body = body_json(response).await;
        let error = &body["error"];
        assert_eq!(error["error_code"], "session.invalid_request", "{body}");
        let issue = &error["details"]["validation_errors"][0];
        assert_eq!(issue["path"][0], field, "{body}");
        if let Some(option) = option {
            assert_eq!(issue["message"], "Invalid option", "{body}");
            assert!(
                error["message"].as_str().unwrap().contains(option),
                "{body}"
            );
        }
    }
    assert!(host.runtime.runs.lock().unwrap().is_empty());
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
    assert_eq!(body["error"]["code"], "invalid_request");
    assert!(!body.to_string().contains("client-sent-value"));
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());
}

#[tokio::test]
/// 新会话由 Runtime 创建；没有领取任何工作时，Abort 不转发给 Runtime。
async fn prompt_creates_session_but_abort_only_checks_active_work() {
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
        body_json(abort).await,
        serde_json::json!({"id": "session-2", "status": "idle", "aborted": false})
    );
    assert!(host.runtime.aborts.lock().unwrap().is_empty());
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
            r#"{"permission":[]}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        body_json(response).await["error"]["error_code"],
        "session.invalid_request"
    );
}

#[tokio::test]
async fn model_update_restricts_access_before_resolving_the_selector() {
    use axum::http::Method;
    use core_runtime_services::http_server::NativeResidentClient;

    let host = start().await;
    host.mount().await;
    let path = format!("/api/v2/session/{TITLE_SESSION}");
    let restore = r#"{"model":null}"#;
    let device = || RequestPrincipal::Device {
        owner_id: "owner".into(),
    };
    // 测试宿主不提供选择服务。只有通过身份校验才应到达服务查询并返回 503。
    for (principal, native, status) in [
        (None, false, StatusCode::UNAUTHORIZED),
        (Some(device()), false, StatusCode::NOT_FOUND),
        (Some(device()), true, StatusCode::SERVICE_UNAVAILABLE),
        (
            Some(RequestPrincipal::Launcher),
            false,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let mut req = Request::builder()
            .method(Method::PATCH)
            .uri(&path)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(restore))
            .unwrap();
        if let Some(principal) = principal {
            req.extensions_mut().insert(principal);
        }
        if native {
            req.extensions_mut().insert(NativeResidentClient);
        }
        let response = host.router.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), status);
    }
    let v1 = format!("/api/v1/session/{TITLE_SESSION}");
    assert_eq!(
        host.send(Method::PATCH, &v1, restore).await.status(),
        StatusCode::BAD_REQUEST
    );
    for body in [
        r#"{"model":null,"tag":"mixed"}"#,
        r#"{"model":{"providerID":"provider"}}"#,
        r#"{"model":{"id":"model"}}"#,
        r#"{"unknown":true}"#,
    ] {
        assert_eq!(
            host.send(Method::PATCH, &path, body).await.status(),
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
}

/// 改名走 `PATCH /session/{sessionID}` 的 `title` 字段（core-wire 的 `SessionUpdateRequest`），
/// 响应里的标题是写入后的实际值。
#[tokio::test]
async fn session_title_can_be_renamed_on_both_versions() {
    let host = start().await;
    host.mount().await;

    for path in [
        format!("/api/v2/session/{TITLE_SESSION}"),
        format!("/api/v1/session/{TITLE_SESSION}"),
    ] {
        let response = host
            .send(
                axum::http::Method::PATCH,
                &path,
                r#"{"title":"  Fix login  "}"#,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = body_json(response).await;
        assert_eq!(
            body["title"], "Fix login",
            "响应里的标题必须是写入后的值：{path}"
        );
        // 会话投影同样不能把没有值的可选字段写成显式 `null`（契约用 `present` 解析）。
        assert_no_null(&body, "");
    }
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

/// `session.update` 的 `metadata` 按顶层键 assign 进 `session:metadata` JSON 对象。
#[tokio::test]
async fn session_update_assigns_metadata_into_the_session_metadata_object() {
    let mut snapshot = MetaSnapshot::default();
    snapshot.insert(
        ("session".to_owned(), "metadata".to_owned()),
        serde_json::json!({"keep": 1, "replace": "old"}),
    );
    let metas = FakeSessionMetas {
        snapshot,
        ..FakeSessionMetas::default()
    };
    let writes = Arc::clone(&metas.writes);
    let host = start_with_children(
        NoSessions::default(),
        metas,
        FakeSubagentMetadata::default(),
    )
    .await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::PATCH,
            &format!("/api/v2/session/{KNOWN}"),
            r#"{"metadata":{"new":2,"replace":"new"}}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let writes = writes.lock().expect("writes lock");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].plugin_name, "session");
    assert_eq!(writes[0].name, "metadata");
    assert_eq!(
        writes[0].value,
        serde_json::json!({"keep": 1, "replace": "new", "new": 2})
    );
}

/// 标签服务或归档服务没有挂载时，带对应字段的请求不能报告成功。
#[tokio::test]
async fn session_update_fails_when_a_field_service_is_unavailable() {
    let host = start().await;
    host.mount().await;
    for body in [
        r#"{"tag":"foo"}"#,
        r#"{"time":{"archived":1}}"#,
        r#"{"metadata":{"k":"v"}}"#,
    ] {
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

/// 没有实例回执时，HTTP 只按本次 State 是否命中运行命令答复。
#[tokio::test]
async fn abort_reports_command_cancellation_without_a_run_receipt() {
    use axum::http::Method;
    use codeagent_plugin_session_controller::compact_intent;
    use session_state_contracts::{AcquireRequest, AcquireTarget};
    let host = start().await;
    let state = &host.state;
    host.mount().await;
    let queue = format!("/api/v2/session/{KNOWN}/queue");
    let abort = format!("/api/v2/session/{KNOWN}/abort");
    let arguments = serde_json::json!({"providerID": "provider", "modelID": "model"});
    let body = serde_json::json!({"kind":"command", "name":"compact", "arguments":arguments});
    let response = host.send(Method::POST, &queue, &body.to_string()).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        body_json(host.send(Method::POST, &abort, "").await).await,
        serde_json::json!({"id": KNOWN, "status": "idle", "aborted": false})
    );
    let command = state
        .api
        .acquire(AcquireRequest {
            session_id: KNOWN.into(),
            owner: "compact".into(),
            principal: "launcher".into(),
            target: AcquireTarget::Command {
                name: "compact".into(),
                intent: compact_intent(&serde_json::from_value(arguments).unwrap()),
            },
        })
        .unwrap()
        .pop()
        .unwrap();
    let response = host.send(Method::POST, &abort, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        serde_json::json!({"id": KNOWN, "status": "idle", "aborted": true})
    );
    assert!(command.cancellation_token.is_cancelled());
    assert!(host.runtime.aborts.lock().unwrap().is_empty());
    state.api.release(command.work_token).unwrap();
    assert_eq!(
        body_json(host.send(Method::POST, &abort, "").await).await,
        serde_json::json!({"id": KNOWN, "status": "idle", "aborted": false})
    );
}

#[tokio::test]
async fn abort_reports_an_inactive_session_as_not_accepted() {
    let host = start().await;
    host.mount().await;
    let response = host.send(axum::http::Method::POST, ABORT_PATH, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        serde_json::json!({"id": SESSION, "status": "idle", "aborted": false})
    );
    assert!(host.runtime.aborts.lock().unwrap().is_empty());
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
    assert_eq!(body["error"]["error_code"], "resource_exhausted");
    assert_eq!(body["error"]["details"]["retryable"], true);
}

/// 普通 HTTP Abort 通过 State 命中 Run，不借助 Runtime 回执。
#[tokio::test]
async fn abort_reports_an_accepted_interruption() {
    use session_state_contracts::*;
    let host = start().await;
    host.mount().await;
    let state = &host.state.api;
    let sid = SessionId::from(SESSION);
    state
        .enqueue(EnqueueRequest {
            session_id: sid.clone(),
            id: "p1".into(),
            owner: "agent_runtime".into(),
            principal: "launcher".into(),
            source: WorkSource::Client,
            kind: WorkKind::Prompt,
            payload: WorkPayload::Prompt {
                mode: PromptMode::NextRun,
                key: "model".into(),
                data: Arc::new(()),
            },
            display: None,
        })
        .unwrap();
    let cancel = core_contracts::CancellationToken::new();
    let item = state
        .acquire(AcquireRequest {
            session_id: sid.clone(),
            owner: "agent_runtime".into(),
            principal: "launcher".into(),
            target: AcquireTarget::StartPrompt {
                head: "p1".into(),
                cancel: cancel.clone(),
            },
        })
        .unwrap()
        .pop()
        .unwrap();
    let response = host.send(axum::http::Method::POST, ABORT_PATH, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        serde_json::json!({"id": SESSION, "status": "busy", "aborted": true})
    );
    assert!(cancel.is_cancelled());
    assert!(host.runtime.aborts.lock().unwrap().is_empty());
    state.release(item.work_token).unwrap();
    state
        .transition_status(&sid, SessionStatus::Busy, SessionStatus::Idle)
        .unwrap();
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
        options.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["edit".to_owned()]),
            deny: vec!["bash".to_owned()],
            ..ToolPolicy::default()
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
        options.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["bash".to_owned(), "read".to_owned()]),
            deny: vec!["bash".to_owned()],
            ..ToolPolicy::default()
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
        options.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(Vec::new()),
            deny: Vec::new(),
            ..ToolPolicy::default()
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
        options.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["Grep".to_owned(), "Read".to_owned()]),
            deny: vec!["Bash".to_owned()],
            ..ToolPolicy::default()
        })
    );
    assert_eq!(options.presenter.model, Some(ModelRef::new("acme", "opus")));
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
        options.presenter.tool_policy,
        Some(ToolPolicy {
            allow: Some(vec!["Read".to_owned()]),
            deny: vec!["Bash".to_owned(), "Grep".to_owned()],
            ..ToolPolicy::default()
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
    assert_eq!(body["error"]["error_code"], "validation");
    assert_eq!(body["error"]["message"], "unknown agent type");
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
    assert_eq!(body["error"]["error_code"], "unavailable");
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
    assert_eq!(options.presenter.tool_policy, None);
    assert_eq!(options.presenter.model, None);
}

/// 迟到的定向中断不应取消新的运行或命令。
#[tokio::test]
async fn stale_abort_does_not_fall_back_to_current_target() {
    let host = start().await;
    host.mount().await;
    let request = Request::builder()
        .method("POST")
        .uri(ABORT_PATH)
        .extension(RequestPrincipal::Launcher)
        .header("x-codeagent-expected-run", "previous-run")
        .body(Body::empty())
        .unwrap();
    let response = host.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(host.runtime.aborts.lock().unwrap().is_empty());
}

/// 响应体忙闲状态读取 Session State，活动 Run 响应头单独读取 Runtime。
#[tokio::test]
async fn session_status_reads_state_and_active_run_separately() {
    let runtime = FakeRuntime::new();
    runtime
        .snapshots
        .lock()
        .unwrap()
        .push(snapshot(SESSION, VisibilityStatus::Busy));
    let host = start_with(runtime).await;
    host.mount().await;
    let request = Request::builder()
        .uri(STATUS_PATH)
        .extension(RequestPrincipal::Launcher)
        .header("x-codeagent-run-session", SESSION)
        .body(Body::empty())
        .unwrap();
    let response = host.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.headers()["x-codeagent-active-run"], "observed-run");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(body_json(response).await[SESSION]["type"], "idle");
}

/// 状态接口投影 State 保存的会话状态；Runtime 快照只用于枚举会话。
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
            "session-2": { "type": "idle" },
            "session-3": { "type": "idle" },
            "session-4": { "type": "idle" },
            "session-5": { "type": "idle" },
            "session-6": { "type": "idle" },
            "session-7": { "type": "idle" },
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
        core_wire::responses::session::SessionStatusMapValueValue::Idle(_)
    ));
    assert!(matches!(
        statuses["session-7"],
        core_wire::responses::session::SessionStatusMapValueValue::Idle(_)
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

/// 已登记但尚未提交 prompt 的会话也必须出现在状态映射中。
#[tokio::test]
async fn session_status_includes_registered_idle_sessions() {
    let host = start().await;
    host.mount().await;
    host.state
        .api
        .register_session(&SessionId::from(SESSION))
        .expect("register session state");

    let response = host.send(axum::http::Method::GET, STATUS_PATH, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_json(response).await,
        serde_json::json!({ SESSION: { "type": "idle" } })
    );
}

/// `session.status` 的 v1 与 v2 契约由同一控制器提供。
#[tokio::test]
async fn session_status_is_served_on_both_versions() {
    let host = start().await;
    host.mount().await;
    for path in ["/api/v1/session/status", "/api/v2/session/status"] {
        let response = host.send(axum::http::Method::GET, path, "").await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(body_json(response).await, serde_json::json!({}), "{path}");
    }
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
    assert_eq!(
        body_json(response).await["error"]["error_code"],
        "unavailable"
    );
}

/// `cd` 在 v1 和 v2 都已注册：成功时返回更新后的会话、原目录与新目录。
#[tokio::test]
async fn cd_switches_the_working_directory_on_both_versions() {
    let host = start().await;
    host.mount().await;

    for path in [
        CD_PATH.to_owned(),
        "/api/v1/session/session-1/cd".to_owned(),
    ] {
        let response = host
            .send(
                axum::http::Method::POST,
                &path,
                r#"{"directory":"/work/new"}"#,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let change: core_wire::responses::session::SessionCdResponse =
            serde_json::from_value(body_json(response).await)
                .expect("body matches the session cd contract");
        assert_eq!(change.directory, "/work/new", "{path}");
        assert_eq!(change.previous_directory, "/previous-directory", "{path}");
        assert_eq!(change.session.id, SESSION, "{path}");
        assert_eq!(change.session.directory, "/work/new", "{path}");
        assert!(change.trusted, "{path}");
    }
}

/// `cd` 响应里的会话必须能按 wire 契约解码：没有值的可选字段省略，而不是写成显式 `null`。
///
/// 契约用 `present` 解析可选字段：键缺席是“没有值”，显式 `null` 是类型错误。所以这条用例同时检查
/// 字段缺席与响应里没有任何 `null`。
#[tokio::test]
async fn cd_response_omits_optional_session_fields_without_a_value() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            CD_PATH,
            r#"{"directory":"/work/new"}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_no_null(&body, "");
    let session = &body["session"];
    for absent in [
        "parentID",
        "workspaceID",
        "path",
        "tag",
        "fileSize",
        "messageCount",
        "cost",
        "summary",
        "tokens",
        "permission",
        "revert",
        "status",
        "customTitle",
        "gitBranch",
        "firstPrompt",
    ] {
        assert!(session.get(absent).is_none(), "{absent} 没有值时必须省略");
    }
    // 必填字段仍然输出。
    assert_eq!(session["id"], SESSION);
    // `slug` 是会话 ID 去掉 `-` 后的前 8 个字符。
    assert_eq!(session["slug"], "session1");
    assert_eq!(session["projectID"], "default");
    assert_eq!(session["title"], "");
    assert_eq!(session["version"], "");
    assert_eq!(
        session["time"]["created"].as_f64(),
        Some(1_700_000_000_000.0)
    );
}

/// 会话上确实有值的可选字段按契约原样搬运，不会因为要避开 `null` 而丢掉。
#[tokio::test]
async fn cd_response_carries_optional_session_fields_with_a_value() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            &format!("/api/v2/session/{RICH_SESSION}/cd"),
            r#"{"directory":"/work/new"}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body["session"]["fileSize"].as_u64(), Some(4096));
    assert_eq!(body["session"]["messageCount"].as_u64(), Some(42));
    assert_no_null(&body, "");
    let change: core_wire::responses::session::SessionCdResponse =
        serde_json::from_value(body).expect("body matches the session cd contract");
    let session = &change.session;
    assert_eq!(session.id, RICH_SESSION);
    assert_eq!(session.version, "1.2.3");
    assert_eq!(session.title, "rich session");
    assert_eq!(session.parent_id.as_deref(), Some("session-parent"));
    // wire 的 `tag` 是可缺席、值本身也可为 null 的两层可选值：有标签时是“存在且非空”。
    assert_eq!(session.tag, Some(Some("team".to_owned())));
    assert_eq!(session.time.created, 1_700_000_000_000.0);
    assert_eq!(session.time.updated, Some(1_700_000_001_000.0));
    assert_eq!(session.file_size, Some(4096.0));
    assert_eq!(session.message_count, Some(42.0));
    assert_eq!(
        session
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("meta")),
        Some(&serde_json::json!("value"))
    );
}

/// 递归确认响应里没有显式 `null`：wire 的可选字段用 `present` 解析，`null` 会被当成类型错误。
fn assert_no_null(value: &serde_json::Value, path: &str) {
    match value {
        serde_json::Value::Null => panic!("{path} 不能是 null"),
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                assert_no_null(item, &format!("{path}[{index}]"));
            }
        }
        serde_json::Value::Object(fields) => {
            for (name, field) in fields {
                assert_no_null(field, &format!("{path}.{name}"));
            }
        }
        _ => {}
    }
}

/// 显式 `trust=false` 且目录未受信任时返回 403。
#[tokio::test]
async fn cd_refuses_an_untrusted_directory() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            CD_PATH,
            r#"{"directory":"/work/untrusted","trust":false}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        body_json(response).await["error"]["error_code"],
        "workspace.not_trusted"
    );
}

/// `trust` 缺省时不拦截（保持向后兼容），响应如实报告未受信任。
#[tokio::test]
async fn cd_allows_an_untrusted_directory_without_a_trust_declaration() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            CD_PATH,
            r#"{"directory":"/work/untrusted"}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let change: core_wire::responses::session::SessionCdResponse =
        serde_json::from_value(body_json(response).await)
            .expect("body matches the session cd contract");
    assert!(!change.trusted);
    assert_eq!(change.directory, "/work/untrusted");
}

/// `trust=true` 登记信任并继续，响应报告目录已受信任。
#[tokio::test]
async fn cd_trusts_the_directory_when_asked() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            CD_PATH,
            r#"{"directory":"/work/untrusted","trust":true}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let change: core_wire::responses::session::SessionCdResponse =
        serde_json::from_value(body_json(response).await)
            .expect("body matches the session cd contract");
    assert!(change.trusted);
    assert_eq!(change.directory, "/work/untrusted");
}

/// 目标目录不可访问属于请求问题：400，且响应不回报目录内容以外的信息。
#[tokio::test]
async fn cd_rejects_an_inaccessible_directory() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(
            axum::http::Method::POST,
            CD_PATH,
            r#"{"directory":"/work/not-a-directory"}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = body_json(response).await;
    assert_eq!(body["error"]["error_code"], "session.invalid_request");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("was not found")
    );
}

/// 会话不存在时 `cd` 报告 404，不返回“已切换”的成功响应。
#[tokio::test]
async fn cd_reports_an_unknown_session() {
    let host = start().await;
    host.mount().await;

    let response = host
        .send(
            axum::http::Method::POST,
            &format!("/api/v2/session/{MISSING_SESSION}/cd"),
            r#"{"directory":"/work/new"}"#,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = body_json(response).await;
    assert_eq!(body["error"]["error_code"], "session.not_found");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Session not found")
    );
}

/// 附加目录的增删不再由会话接口提供：对应的路径不再注册路由。
#[tokio::test]
async fn working_directory_routes_are_not_registered() {
    let host = start().await;
    host.mount().await;

    for (method, body) in [
        (axum::http::Method::POST, r#"{"path":"/work/extra"}"#),
        (axum::http::Method::DELETE, r#"{"path":"/work/extra"}"#),
    ] {
        let response = host
            .send(
                method.clone(),
                "/api/v2/session/session-1/working-directory",
                body,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method}");
    }
}

/// 子会话查询的父会话标识。
const CHILDREN_PARENT: &str = "parent-1";

/// 一条包含全部字段的子代理元数据：终态、时间与父会话都已落盘。
fn completed_metadata() -> SubagentMetadata {
    SubagentMetadata {
        agent_type: Some("reviewer".to_owned()),
        description: Some("review the change".to_owned()),
        parent_session_id: Some(SessionId::from(CHILDREN_PARENT)),
        status: Some(SubagentStatus::Completed),
        start_time: Some(utc("2026-12-10T12:00:00Z")),
        end_time: Some(utc("2026-12-10T12:05:00Z")),
        ..SubagentMetadata::default()
    }
}

/// 子会话列表的路径：v1 与 v2 处理相同。
fn children_path(version: &str) -> String {
    format!("{version}/session/{CHILDREN_PARENT}/children")
}

#[tokio::test]
async fn children_lists_subagent_sessions_on_both_versions() {
    let child = "child-1";
    let detail = child_session(child, CHILDREN_PARENT, 7, 1_000, 2_000);
    let sessions = NoSessions {
        children: vec![detail.clone()],
        details: vec![detail],
        ..NoSessions::default()
    };
    let mut snapshot = MetaSnapshot::default();
    snapshot.insert(
        (
            context_management_contracts::session::session_meta_title::TITLE_PLUGIN_NAME.to_owned(),
            context_management_contracts::session::session_meta_title::FIRST_PROMPT.to_owned(),
        ),
        serde_json::json!("do the task"),
    );
    let host = start_with_children(
        sessions,
        FakeSessionMetas {
            snapshot,
            ..FakeSessionMetas::default()
        },
        FakeSubagentMetadata::default().with(CHILDREN_PARENT, child, completed_metadata()),
    )
    .await;
    host.mount().await;

    for version in ["/api/v1", "/api/v2"] {
        let response = host
            .send(axum::http::Method::GET, &children_path(version), "")
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{version}");
        let body = body_json(response).await;
        // 响应必须就是契约的 `SessionArray`：能按 core-wire 类型原样解码。
        let sessions: core_wire::responses::session::SessionArray =
            serde_json::from_value(body.clone()).expect("body matches the session array contract");
        assert_eq!(sessions.len(), 1, "{version}");
        let item = &body[0];
        assert_eq!(item["id"], child);
        // `slug` 是会话 ID 去掉 `-` 后的前 8 个字符。
        assert_eq!(item["slug"], "child1");
        assert_eq!(item["projectID"], "default");
        assert_eq!(item["directory"], ".");
        assert_eq!(item["title"], "");
        assert_eq!(item["version"], "");
        assert_eq!(item["firstPrompt"], "do the task");
        assert_eq!(item["messageCount"].as_f64(), Some(7.0));
        assert_eq!(item["time"]["created"].as_f64(), Some(1_000.0));
        assert_eq!(item["time"]["updated"].as_f64(), Some(2_000.0));
        assert_eq!(item["parentID"], CHILDREN_PARENT);
        // 元数据里的 agentType/description/终态与起止时间不属于 `Session` 字段：
        // 它们不得作为顶层属性出现在响应里。
        for absent in [
            "agentType",
            "description",
            "status",
            "startTime",
            "endTime",
            "modified",
        ] {
            assert!(
                item.get(absent).is_none(),
                "{version}: {absent} must not be exposed"
            );
        }
        // 数组元素数固定为 1：本用例只预置了一个有元数据的子会话。
        assert_eq!(body.as_array().map(Vec::len), Some(1), "{version}");
    }
}

#[tokio::test]
async fn children_skips_sessions_without_matching_metadata() {
    let listed = child_session("child-1", CHILDREN_PARENT, 1, 10, 20);
    let orphan = child_session("child-2", CHILDREN_PARENT, 1, 11, 21);
    let mismatched = child_session("child-3", CHILDREN_PARENT, 1, 12, 22);
    let sessions = NoSessions {
        children: vec![listed.clone(), orphan.clone(), mismatched.clone()],
        details: vec![listed, orphan, mismatched],
        ..NoSessions::default()
    };
    // `child-1` 有匹配元数据；`child-2` 没有文件；`child-3` 的元数据声称另一个父会话。
    let wrong_parent = SubagentMetadata {
        parent_session_id: Some(SessionId::from("another-parent")),
        ..completed_metadata()
    };
    let host = start_with_children(
        sessions,
        FakeSessionMetas::default(),
        FakeSubagentMetadata::default()
            .with(CHILDREN_PARENT, "child-1", completed_metadata())
            .with(CHILDREN_PARENT, "child-3", wrong_parent),
    )
    .await;
    host.mount().await;

    let response = host
        .send(axum::http::Method::GET, &children_path("/api/v2"), "")
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body.as_array().map(Vec::len), Some(1));
    assert_eq!(body[0]["id"], "child-1");
    // 会话元数据服务在场但没有 first_prompt：该字段省略，不写 null。
    assert!(body[0].get("firstPrompt").is_none());
}

#[tokio::test]
async fn children_is_unavailable_without_the_subagent_metadata_service() {
    // 没有子代理元数据就无法判断哪些下级会话是子代理：返回空数组会把能力缺席伪装成"没有"。
    let host = start().await;
    host.mount().await;
    let response = host
        .send(axum::http::Method::GET, &children_path("/api/v2"), "")
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "service_unavailable", "{body}");
    assert_eq!(body["error"]["error_code"], "session.unavailable", "{body}");
    assert!(body["error"]["message"].is_string(), "{body}");
}

#[tokio::test]
async fn children_requests_without_a_principal_are_refused() {
    let host = start().await;
    host.mount().await;
    let request = Request::builder()
        .method(axum::http::Method::GET)
        .uri(children_path("/api/v2"))
        .body(Body::empty())
        .expect("valid request");
    let response = host
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "unauthorized", "{body}");
    assert_eq!(
        body["error"]["error_code"], "session.unauthorized",
        "{body}"
    );
    assert_eq!(body["error"]["message"], "Bearer token required", "{body}");
}

#[tokio::test]
async fn children_rejects_invalid_session_id_with_the_shared_error_envelope() {
    let host = start().await;
    host.mount().await;
    let response = host
        .send(axum::http::Method::GET, "/api/v2/session/%20/children", "")
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = body_json(response).await;
    assert_eq!(body["error"]["code"], "invalid_request", "{body}");
    assert_eq!(
        body["error"]["error_code"], "session.invalid_request",
        "{body}"
    );
    assert_eq!(body["error"]["message"], "invalid session id", "{body}");
}

#[tokio::test]
async fn children_resolves_a_metadata_service_mounted_after_the_controller() {
    // 生产装配顺序就是"controller 先挂载、agent-coordination 后挂载"：端点不能把早先解析不到
    // 当成永久缺席，必须在请求时重新解析。
    let child = "child-1";
    let detail = child_session(child, CHILDREN_PARENT, 1, 10, 20);
    let sessions = NoSessions {
        children: vec![detail.clone()],
        details: vec![detail],
        ..NoSessions::default()
    };
    let host = start_with_sessions(FakeRuntime::new(), sessions).await;
    host.mount().await;

    let plugin = MetaServices {
        metas: FakeSessionMetas::default(),
        metadata: FakeSubagentMetadata::default(),
    };
    host.host
        .context()
        .plugin(plugin.clone(), plugin)
        .await
        .expect("meta services plugin")
        .ready()
        .await
        .expect("meta services ready");

    let response = host
        .send(axum::http::Method::GET, &children_path("/api/v2"), "")
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    // 预置的元数据替身里没有 child-1：能返回空数组说明服务已被解析到，而不是 503。
    assert_eq!(body_json(response).await, serde_json::json!([]));
}

/// 带系统提示词参数的请求体：两项都可省略。
///
/// 字段名取自 `core-wire` 的 `PromptAsyncRequest`：`append_system_prompt` 没有 `rename`，
/// 线上的键就是它本身，写成 `appendSystemPrompt` 会被 `deny_unknown_fields` 拒绝。
fn prompt_body_with_system(text: &str, system: Option<&str>, append: Option<&str>) -> String {
    let mut body = serde_json::json!({ "parts": [{ "type": "text", "text": text }] });
    if let Some(system) = system {
        body["system"] = serde_json::Value::from(system);
    }
    if let Some(append) = append {
        body["append_system_prompt"] = serde_json::Value::from(append);
    }
    body.to_string()
}

/// Runtime 替身收到的最后一条输入里，实例配置扩展字段中约定键下的系统提示词请求。
fn system_prompt_request_of(host: &Host) -> Option<serde_json::Value> {
    let runs = host.runtime.runs.lock().expect("runs lock");
    let (_, _, options) = runs.last().expect("the runtime received one input");
    options.extras.get(SYSTEM_PROMPT_REQUEST_KEY).cloned()
}

#[tokio::test]
async fn prompt_async_carries_both_system_prompt_parameters_to_the_runtime() {
    let host = start().await;
    host.mount().await;

    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_system("hello", Some("CUSTOM"), Some("APPEND")),
        )
        .await;

    // 参数不再由本插件写进会话上下文，而是随实例配置交给 Runtime，
    // 由 context 插件在该 Run 的 `agent.loop_start` 上落地。
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        system_prompt_request_of(&host),
        Some(serde_json::json!({ "system": "CUSTOM", "append": "APPEND" }))
    );
}

#[tokio::test]
async fn prompt_async_carries_only_the_system_prompt_parameter_that_was_given() {
    let host = start().await;
    host.mount().await;

    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_system("hello", None, Some("APPEND")),
        )
        .await;

    // 只传追加时请求里只有追加项：context 插件据此不触碰替换项。
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        system_prompt_request_of(&host),
        Some(serde_json::json!({ "append": "APPEND" }))
    );
}

#[tokio::test]
async fn prompt_async_without_system_prompt_parameters_carries_no_request() {
    let host = start().await;
    host.mount().await;

    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_system("hello", None, None),
        )
        .await;

    // 两项都没传时不写约定键：context 插件在 `agent.loop_start` 上什么都不做。
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(system_prompt_request_of(&host), None);
}

/// 权限切换替身收到的请求：会话与目标模式。
#[derive(Clone, Debug, PartialEq, Eq)]
struct ModeSwitch {
    session: String,
    mode: String,
}

/// 权限插件的切换服务替身：记录收到的切换；`reject` 为真时拒绝目标模式。
#[derive(Clone, Default)]
struct FakePermissionSwitch {
    applied: Option<&'static str>,
    switches: Arc<std::sync::Mutex<Vec<ModeSwitch>>>,
    reject: bool,
}

impl FakePermissionSwitch {
    /// 记录下来的切换，按发生顺序。
    fn switches(&self) -> Vec<ModeSwitch> {
        self.switches.lock().expect("switches lock").clone()
    }
}

impl permission_contracts::SwitchSessionPermissionMode for FakePermissionSwitch {
    fn switch_session_permission_mode<'a>(
        &'a self,
        switch: permission_contracts::SessionModeSwitch,
    ) -> BoxFuture<'a, Result<String, permission_contracts::SessionModeSwitchError>> {
        Box::pin(async move {
            self.switches
                .lock()
                .expect("switches lock")
                .push(ModeSwitch {
                    session: switch.session,
                    mode: switch.mode,
                });
            if self.reject {
                return Err(permission_contracts::SessionModeSwitchError::Rejected(
                    "fake plugin refused the mode".to_owned(),
                ));
            }
            Ok(self.applied.unwrap_or("default").to_owned())
        })
    }
}

/// 把权限切换替身发布为当前代次的 `SessionPermissionModeSwitchService`。
struct PermissionSwitchPlugin;

impl Plugin for PermissionSwitchPlugin {
    type Config = Arc<FakePermissionSwitch>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.session_controller.permission_switch"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, service: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(
            permission_contracts::SessionPermissionModeSwitchService::new(Arc::new(
                (**service).clone(),
            )),
        ))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 在挂载会话路由之前发布权限切换替身。
async fn mount_fake_permission_switch(host: &Host, service: Arc<FakePermissionSwitch>) {
    host.host
        .context()
        .plugin(PermissionSwitchPlugin, service)
        .await
        .expect("permission switch plugin")
        .ready()
        .await
        .expect("permission switch ready");
}

/// 会话选模写入替身：记录 `prompt_async` 把请求模型写回会话选模的调用。
#[derive(Default)]
struct FakeModelSelection {
    writes: Mutex<Vec<(String, SessionModelRef)>>,
    fail: AtomicBool,
}

impl FakeModelSelection {
    fn writes(&self) -> Vec<(String, SessionModelRef)> {
        self.writes.lock().expect("writes lock").clone()
    }

    fn fail(&self) {
        self.fail.store(true, Ordering::SeqCst);
    }
}

impl TranscriptModelSelect for FakeModelSelection {
    fn update_session<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<ModelRouteScope>,
        target: Option<SessionModelRef>,
    ) -> SessionModelUpdateFuture<'a> {
        Box::pin(async move {
            Ok(SessionModelUpdate {
                model: target.unwrap_or_else(|| SessionModelRef {
                    provider_id: Some("provider".into()),
                    model_id: "default".into(),
                }),
                sync: Some(ModelSync {
                    preference: true,
                    ..Default::default()
                }),
            })
        })
    }
    fn select<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<ModelRouteScope>,
        _: SessionModelRequest,
    ) -> BoxFuture<'a, Result<SessionModelRef, ModelSelectionError>> {
        unreachable!("PATCH uses update_session")
    }
}

impl TranscriptModelWrite for FakeModelSelection {
    fn validate(
        &self,
        _routes: Option<&ModelRouteScope>,
        _model: &SessionModelRef,
    ) -> Result<(), ModelSelectionError> {
        Ok(())
    }

    fn set<'a>(
        &'a self,
        session_id: &'a SessionId,
        model: &'a SessionModelRef,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), TranscriptModelError>> + Send + 'a>>
    {
        Box::pin(async move {
            if self.fail.load(Ordering::SeqCst) {
                return Err(TranscriptModelError::Unavailable);
            }
            self.writes
                .lock()
                .expect("writes lock")
                .push((session_id.to_string(), model.clone()));
            Ok(())
        })
    }
}

/// 发布选模写入替身；必须在挂载会话路由之前调用，路由按请求从根上下文解析它。
struct ModelWriterPlugin;

impl Plugin for ModelWriterPlugin {
    type Config = Arc<FakeModelSelection>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.session_controller.model_writer"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    async fn apply(&self, ctx: PluginRunContext, service: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(TranscriptModelSelector(service.clone())))
            .map_err(io::Error::other)?;
        let concrete = Arc::clone(service);
        let writer: Arc<dyn TranscriptModelWrite> = concrete;
        ctx.provide(Arc::new(TranscriptModelWriter(writer)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 以默认替身启动宿主，并在挂载会话路由之前发布选模写入替身。
async fn start_with_model_writer() -> (Host, Arc<FakeModelSelection>) {
    let host = start().await;
    let writer = Arc::new(FakeModelSelection::default());
    host.host
        .context()
        .plugin(ModelWriterPlugin, Arc::clone(&writer))
        .await
        .expect("model writer plugin")
        .ready()
        .await
        .expect("model writer ready");
    (host, writer)
}

/// 带 `permission_mode` 的请求体；字段名取自 `core-wire` 的 `PromptAsyncRequest`。
fn prompt_body_with_permission_mode(text: &str, mode: &str) -> String {
    let mut body = serde_json::json!({ "parts": [{ "type": "text", "text": text }] });
    body["permission_mode"] = serde_json::Value::from(mode);
    body.to_string()
}

#[tokio::test]
async fn blocked_session_ready_leaves_shared_settings_and_runtime_untouched() {
    use cordis_plugin_sdk::{Listener, ResourceError, sdk::FunctionPlugin};
    use session_controller_contracts::{SessionReadyDecision, SessionReadyWaterfall};

    let host = start().await;
    let permissions = Arc::new(FakePermissionSwitch::default());
    mount_fake_permission_switch(&host, permissions.clone()).await;
    let gate = FunctionPlugin::new(
        "test.session_controller.ready",
        |ctx: PluginRunContext, _: Arc<()>| async move {
            ctx.on(Listener::<SessionReadyWaterfall>::around(
                |_, input, next| {
                    Box::pin(async move {
                        if input.model.as_deref() == Some("provider/blocked") {
                            return Ok(SessionReadyDecision::Block {
                                reason: "model blocked".into(),
                            });
                        }
                        next.run(input).await
                    })
                },
            ))?;
            Ok::<_, ResourceError>(())
        },
    );
    host.host
        .context()
        .plugin(gate, ())
        .await
        .unwrap()
        .ready()
        .await
        .unwrap();
    host.mount().await;
    let mut body: serde_json::Value =
        serde_json::from_str(&prompt_body_with_model("hello", "provider", "blocked")).unwrap();
    body["system"] = "should not persist".into();
    body["permission_mode"] = "plan".into();
    body["queued"] = true.into();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body.to_string())
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(permissions.switches().is_empty());
    assert!(host.runtime.runs.lock().unwrap().is_empty());

    body["model"]["modelID"] = "allowed".into();
    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &body.to_string())
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(permissions.switches().len(), 1);
    assert_eq!(*host.runtime.steering.lock().unwrap(), [None]);
}

/// 输入里的 `permission_mode` 经共享契约交给权限插件，目标会话就是路径里的会话；
/// 切换完成后输入才被 Runtime 受理。
#[tokio::test]
async fn prompt_async_switches_the_session_permission_mode_before_the_runtime_accepts() {
    let host = start().await;
    let service = Arc::new(FakePermissionSwitch::default());
    mount_fake_permission_switch(&host, Arc::clone(&service)).await;
    host.mount().await;

    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_permission_mode("hello", "plan"),
        )
        .await;

    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        service.switches(),
        vec![ModeSwitch {
            session: SESSION.to_owned(),
            mode: "plan".to_owned(),
        }]
    );
    assert_eq!(host.runtime.runs.lock().expect("runs lock").len(), 1);
}

/// 契约里的模式取值原样成为权限插件记录的模式 ID，不做别名映射。
#[tokio::test]
async fn prompt_async_forwards_the_contract_permission_mode_text() {
    let host = start().await;
    let service = Arc::new(FakePermissionSwitch::default());
    mount_fake_permission_switch(&host, Arc::clone(&service)).await;
    host.mount().await;

    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_permission_mode("hello", "acceptEdits"),
        )
        .await;

    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(service.switches()[0].mode, "acceptEdits");
}

/// 不带 `permission_mode` 的输入完全不触碰权限服务：没有挂载时也照常受理。
#[tokio::test]
async fn prompt_async_without_a_permission_mode_does_not_need_the_permission_service() {
    let host = start().await;
    let service = Arc::new(FakePermissionSwitch::default());
    mount_fake_permission_switch(&host, Arc::clone(&service)).await;
    host.mount().await;

    let response = host
        .send(axum::http::Method::POST, PROMPT_PATH, &prompt_body("hello"))
        .await;

    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(service.switches().is_empty());
}

/// 带 `permission_mode` 但宿主没有挂载权限插件：按能力缺席拒绝，输入不交给 Runtime。
#[tokio::test]
async fn prompt_async_reports_unavailable_when_the_permission_service_is_missing() {
    let host = start().await;
    host.mount().await;

    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_permission_mode("hello", "plan"),
        )
        .await;

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body_json(response).await["error"]["error_code"],
        "unavailable"
    );
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());
}

/// 权限插件拒绝目标模式：按无效请求拒绝，输入不交给 Runtime。
#[tokio::test]
async fn prompt_async_reports_validation_when_the_permission_plugin_rejects_the_mode() {
    let host = start().await;
    let service = Arc::new(FakePermissionSwitch {
        reject: true,
        ..FakePermissionSwitch::default()
    });
    mount_fake_permission_switch(&host, Arc::clone(&service)).await;
    host.mount().await;

    let response = host
        .send(
            axum::http::Method::POST,
            PROMPT_PATH,
            &prompt_body_with_permission_mode("hello", "plan"),
        )
        .await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        body_json(response).await["error"]["error_code"],
        "validation"
    );
    assert!(host.runtime.runs.lock().expect("runs lock").is_empty());
}

#[tokio::test]
async fn session_create_preserves_sdk_and_legacy_parameters() {
    use axum::http::Method;
    use serde_json::json;
    let created = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut detail = known_session(&SessionId::from(KNOWN));
    detail.file_size = Some(9_007_199_254_740_993);
    detail.message_count = Some(0);
    let host = start_with_sessions(
        FakeRuntime::new(),
        NoSessions {
            created: Some(created.clone()),
            details: vec![detail],
            ..Default::default()
        },
    )
    .await;
    host.mount().await;
    for version in ["v1", "v2"] {
        let path = format!("/api/{version}/session");
        let sdk = json!({
            "title": "demo", "parentID": "parent", "workspaceID": "work",
            "permission_mode": "plan", "metadata": {"key": 1},
            "permission": [{"permission":"read", "pattern":"*", "action":"allow"}]
        });
        let legacy = json!({
            "title": "demo", "parentId": "parent", "workspaceId": "work",
            "permissionMode": "plan", "model": "legacy", "disablePersistence": true, "extension": 42
        });
        for input in [sdk, legacy] {
            let response = host.send(Method::POST, &path, &input.to_string()).await;
            let status = response.status();
            let body = body_json(response).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["title"], "demo");
            assert_eq!(body["fileSize"].as_u64(), Some(9_007_199_254_740_993));
            assert_eq!(body["messageCount"].as_u64(), Some(0));
            serde_json::from_value::<core_wire::responses::session::SessionCreateResponse200>(body)
                .unwrap();
            let params = created.lock().unwrap().pop().unwrap();
            assert_eq!(json!(params.params), input);
            assert_eq!(params.parent_session_id.unwrap().as_str(), "parent");
            assert_eq!(params.workspace_id.unwrap().as_str(), "work");
            assert_eq!(
                params.disable_persistence,
                input.get("disablePersistence").is_some()
            );
            assert_eq!(params.model.as_deref(), input["model"].as_str());
            assert_eq!(params.permission.as_ref(), input.get("permission"));
        }
        let response = host
            .send(Method::PATCH, &format!("{path}/{KNOWN}"), "{}")
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let patched = body_json(response).await;
        assert_eq!(patched["fileSize"].as_u64(), Some(9_007_199_254_740_993));
        assert!(patched.get("permission_mode").is_none());
        serde_json::from_value::<core_wire::responses::session::SessionUpdateResponse200>(patched)
            .unwrap();
    }
}

#[tokio::test]
async fn session_update_returns_selected_model_and_sync_result() {
    let (host, _) = start_with_model_writer().await;
    host.mount().await;
    for (body, expected) in [
        (
            r#"{"model":{"providerID":"provider","id":"chosen"}}"#,
            "chosen",
        ),
        (r#"{"model":null}"#, "default"),
    ] {
        let response = host
            .send(
                axum::http::Method::PATCH,
                &format!("/api/v2/session/{KNOWN}"),
                body,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let reply = body_json(response).await;
        assert_eq!(
            reply["model"],
            serde_json::json!({"providerID":"provider","id":expected})
        );
        assert_eq!(
            reply["metadata"]["model_sync"],
            serde_json::json!({"preference":true,"user":false,"project":false})
        );
        serde_json::from_value::<core_wire::responses::session::SessionUpdateResponse200>(reply)
            .unwrap();
    }
}

#[tokio::test]
async fn session_update_preserves_the_effective_permission_mode() {
    for applied in ["default", "plugin-defined"] {
        let host = start().await;
        mount_fake_permission_switch(
            &host,
            Arc::new(FakePermissionSwitch {
                applied: Some(applied),
                ..Default::default()
            }),
        )
        .await;
        host.mount().await;
        for version in ["v1", "v2"] {
            let response = host
                .send(
                    axum::http::Method::PATCH,
                    &format!("/api/{version}/session/{KNOWN}"),
                    r#"{"permission_mode":"plan"}"#,
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(body_json(response).await["permission_mode"], applied);
        }
    }
}
