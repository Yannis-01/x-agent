//! 插件生命周期：在真实 Cordis 运行时上挂载，用契约层替身观察装配做了什么。
//!
//! 每个用例都先挂载一组"宿主已经装好"的服务（工具运行时、代理运行时、会话、会话元数据、代理定义
//! 目录、文件系统、存储；按需再加附件服务与特性开关），再用 `PreparedPlugin::prepare` 挂上
//! [`AgentCoordinationPlugin`]。断言落在三处：
//!
//! - **服务槽**：`reflect().get::<AgentCoordinationService>(Published)` 在挂载后可见、`dispose`
//!   后消失；
//! - **工具运行时**：替身记录注册、注销、排空与调用的事件顺序；
//! - **上游替身**：成员轮次是否还在等终态（[`FakeAgentRuntime::in_flight_waits`]）、静态段是否
//!   还在册（[`FakeAttachments::section_names`]）。
//!
//! "必需服务缺席"用**空槽位**表达（[`ProvidesEmpty`]）：依赖门禁对空槽位放行，`apply` 才会真的
//! 跑到取服务那一步；如果连槽位都不预留，框架会让插件停在 `Pending`，`apply` 根本不执行——那是
//! 依赖门禁的行为，不是本插件的行为。任务注册表是唯一按"必需"钉住的依赖：
//! `the_task_registry_is_a_required_dependency` 直接断言"不预留槽位 → 停在 `Pending`"，
//! [`TaskJobsMount::Absent`] 只归这条用例使用。

mod support;

use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_coordination_contracts::AgentCoordinationService;
use agent_coordination_contracts::subagent::{CallerContext, SubagentStatus};
use agent_coordination_contracts::team::{
    CreateMemberRequest, CreateTeamRequest, MemberStatus, SendMessageRequest, TeamManifest,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, RunId, ToolResult, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    self as ev, BlockLocation, EventEnvelope, LoopStageEvent, ToolCallCompleted,
    ToolCallCompletedEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use chrono::{Duration as ChronoDuration, Utc};
use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_sdk_integration::plugin::public_events::{
    PublicEventAdapterConfig, PublicEventAdaptersPlugin,
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use codeagent_plugin_task_jobs::plugin::jobs::{TaskJobsPlugin, TaskJobsPluginConfig};
use context_management_contracts::QuerySource;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentContext, CollectType,
    attachment_subtype,
};
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::session::AttachmentMessage;
use context_management_contracts::session::PartKind;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionDeletedEvent, SessionMetaService, SessionService,
};
use context_management_contracts::session::session::{
    SessionCloseReason, SessionClosedPayload, SessionDeletedPayload,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    Context, Event as _, FiberHandle, FiberState, PreparedPlugin, Runtime, Service,
    ServiceVisibility,
};
use core_contracts::{
    AgentId, CallContext, CancellationToken, ModelRef, RequestId, SessionId, SubjectId, ToolCallId,
    TraceId, TurnId,
};
use core_runtime_services::event_scopes::{EventScopesService, normalize_workspace};
use fs_contracts::FileSystemService;
use serde_json::{Value, json};
use storage_contracts::StorageService;
use subagent_management_contracts::SubagentCatalogService;
use task_jobs_contracts::services::TaskJobsService;
use task_jobs_contracts::{
    JobEvent, JobEventType, JobId, JobKind, JobStatus, OutputMode, StopCause, StopResult,
    Termination,
};
use tempfile::TempDir;
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolGateway, ToolName, ToolOutcome,
    ToolPreparation, ToolRuntimeService,
};

use codeagent_plugin_agent_coordination::{
    AgentCoordinationConfig, AgentCoordinationPlugin, GateSettings,
};

use support::cordis::{Provides, ProvidesEmpty};
use support::fake_http::{FakeHttpServer, http_service};
use support::fake_services::{
    DiskFileStore, DiskJsonl, FakeAgentRuntime, FakeAttachments, FakeCatalog, FakeFeatureFlags,
    FakeSession, FakeSessionMeta, FakeToolRuntime, agent_runtime_service, catalogue_service,
    session_meta_service, session_service, storage_service, tool_runtime_service,
};
use support::fake_task_jobs::FakeTaskJobs;

/// 测试用统一外层：会话标识写在 `session_id`，业务属性不再带会话。
fn session_envelope<P>(session_id: &str, properties: P) -> EventEnvelope<P> {
    EventEnvelope::new(
        "00000000-0000-7000-8000-000000000000",
        "test",
        "1970-01-01T00:00:00.000Z",
        properties,
    )
    .with_session_id(session_id)
}

/// 用例里的 leader 会话标识。
const LEADER_SESSION: &str = "parent-session";
/// 用例里的 leader 代理标识。
const LEADER_AGENT: &str = "lead";
/// 用例里的团队名。
const TEAM: &str = "refactor";
/// 用例里的成员名。
const MEMBER: &str = "explorer";
/// 不属于任何团队的会话标识。
const OTHER_SESSION: &str = "other-session";
/// 轮次/状态等待的上限：足够宽松，只用来在对实现不满意时报错而不是挂住。
const WAIT_TIMEOUT: Duration = Duration::from_secs(5);
/// 轮次/状态轮询间隔。
const WAIT_POLL: Duration = Duration::from_millis(5);

/// 一次 Cordis 装配：替身、临时目录与被挂载的插件。
///
/// `new()` 只准备替身（不碰 Cordis）；[`PluginHarness::mount`] 在 tokio 上下文里创建运行时、挂载
/// 服务提供者与被测插件。用例在这两步之间调整"宿主能力"（缺哪个服务、开关取值）。
struct PluginHarness {
    /// 工具运行时替身：记录登记、注销、排空与调用。
    tools: FakeToolRuntime,
    /// 代理运行时替身：记录受理、等待与中断/释放。
    agent: FakeAgentRuntime,
    /// 会话替身：记录建会话参数。
    session: FakeSession,
    /// 代理定义目录替身：提供 `reviewer` 定义。
    catalog: FakeCatalog,
    /// 直连磁盘的文件系统替身：团队档案与邮箱都落在临时目录上。
    fs: DiskFileStore,
    /// 直连磁盘的 JSONL 替身：邮箱分片。
    storage: DiskJsonl,
    /// 会话元数据替身：归属指针与邮箱游标。
    meta: FakeSessionMeta,
    /// 附件服务替身：静态段与序列化器。
    attachments: FakeAttachments,
    /// 特性开关替身：团队开关。
    flags: FakeFeatureFlags,
    /// 任务注册表替身：脚本化登记结果与启动闭包给出的输出位置。
    task_jobs: FakeTaskJobs,
    /// 任务注册表的挂载形状（见 [`TaskJobsMount`]）；默认挂替身，注册表是必需依赖。
    task_jobs_mount: TaskJobsMount,
    /// 真实任务注册表插件发布的服务槽：只在 [`TaskJobsMount::Real`] 下存在。
    published_task_jobs: Option<Arc<TaskJobsService>>,
    /// 真实任务注册表插件的代次句柄：与协同插件一起在用例结束时退役。
    task_jobs_fiber: Option<FiberHandle>,
    /// 真实任务注册表插件发布出去的事件：只在 [`TaskJobsMount::Real`] 下收集。
    ///
    /// 事件是“登记确实带上了生产方属性”的唯一外部证据：属性被登记簿展平进事件载荷，因此这里
    /// 断言的就是模型侧通知文本与对外事件看到的同一份形状。
    task_events: Arc<Mutex<Vec<JobEvent>>>,
    /// 临时目录：`Drop` 时清理。
    directory: TempDir,
    /// 宿主铸造的工具授权：注册范围与工具调用上下文都来自它。
    authority: Arc<ToolAuthority>,
    /// `SessionMetaService` 的挂载形状：正常发布 / 只留空槽 / 完全不挂。
    session_meta_mount: Mount,
    /// 是否挂载附件服务。
    mount_attachments: bool,
    /// 团队开关的挂载形状（见 [`TeamFlag`]）。
    team_flag: TeamFlag,
    /// Cordis 运行时；必须在整个用例里存活，因此只持有、不读取。
    _runtime: Option<Runtime>,
    /// 运行时上下文（根视图）。
    context: Option<Context>,
    /// 已挂载插件的代次句柄。
    fiber: Option<FiberHandle>,
    /// 挂载时用的工具运行时服务句柄：用例用它按真实路径调用工具。
    tool_runtime: Option<Arc<ToolRuntimeService>>,
    /// 是否挂载公开事件链路（作用域、事件总线与传输适配器）。
    ///
    /// 只在断言 SSE 投影的用例里打开：装配顺序是"作用域 → 总线 → 适配器 → 被测插件"，插件激活时
    /// 才能读到 `PublicEventMappingService` 并登记团队事件映射。
    public_events: bool,
    /// 事件总线服务句柄：只在 [`PluginHarness::public_events`] 打开时存在。
    bus: Option<SseEventBusService>,
}

/// 任务注册表的挂载形状。
///
/// 注册表是必需依赖，因此常规用例必须挂一个：替身用于断言适配器发出的登记/结算形状，真实插件
/// 用于验证适配器与真实注册表之间的接缝。`Absent` 只为"缺依赖时装配必须停住"这一条断言而留。
#[derive(Clone, Copy, Eq, PartialEq)]
enum TaskJobsMount {
    /// 不挂：装配停在依赖等待，不进入 `apply`。
    Absent,
    /// 挂脚本化替身：只验证适配器发出的调用。
    Fake,
    /// 挂真实插件：不替换 `TaskJobs`，也不替换 `TaskRuntimePort`。
    Real,
}

/// 一个必需服务的挂载形状。
#[derive(Clone, Copy, Eq, PartialEq)]
enum Mount {
    /// 正常发布。
    Published,
    /// 只预留空槽位：注入被满足，读取失败。
    Empty,
}

/// 团队开关的挂载形状。
///
/// 三种形状对应装配的三个分支：服务在位且显式关闭、服务在位但**没配这一项**、服务完全缺席。
/// "没配"与"缺席"都应当按打开处理——这正是"只有显式关闭才算关闭"的口径。
#[derive(Clone, Copy, Eq, PartialEq)]
enum TeamFlag {
    /// 挂特性开关服务，并把它脚本化成 `team.enabled = true`。
    On,
    /// 挂特性开关服务，但**不登记** `team.enabled`（未知键）。
    Undefined,
    /// 挂特性开关服务，并把它脚本化成 `team.enabled = false`。
    Off,
    /// 完全不挂特性开关服务。
    Absent,
}

impl PluginHarness {
    /// 准备替身与临时目录；此时还没有 Cordis 运行时。
    fn new() -> Self {
        let directory = TempDir::new().expect("a temporary directory is available");
        // 子代理元数据落在父会话的数据目录下：替身会话把根指向临时目录下的 `projects/`。
        let session = FakeSession::with_data_root(directory.path().join("projects"));
        Self {
            tools: FakeToolRuntime::new(),
            agent: FakeAgentRuntime::new(),
            session,
            catalog: FakeCatalog::new(),
            fs: DiskFileStore::new(),
            storage: DiskJsonl::new(),
            meta: FakeSessionMeta::new(),
            attachments: FakeAttachments::new(),
            flags: FakeFeatureFlags::new(),
            task_jobs: FakeTaskJobs::new(),
            task_jobs_mount: TaskJobsMount::Fake,
            published_task_jobs: None,
            task_jobs_fiber: None,
            task_events: Arc::new(Mutex::new(Vec::new())),
            directory,
            authority: Arc::new(ToolAuthority::new()),
            session_meta_mount: Mount::Published,
            mount_attachments: true,
            team_flag: TeamFlag::On,
            _runtime: None,
            context: None,
            fiber: None,
            tool_runtime: None,
            public_events: false,
            bus: None,
        }
    }

    /// 团队档案根目录（临时目录下的 `teams`）。
    fn teams_root(&self) -> std::path::PathBuf {
        self.directory.path().join("teams")
    }

    /// 挂载替身服务与被测插件；返回插件的代次句柄。
    async fn mount(&mut self) -> io::Result<FiberHandle> {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        // 七个必需服务。
        let tool_runtime = tool_runtime_service(self.tools.clone());
        let agent_runtime: Arc<AgentRuntimeService> =
            Arc::new(agent_runtime_service(self.agent.clone()));
        let session: Arc<SessionService> = Arc::new(session_service(self.session.clone()));
        let catalog: Arc<SubagentCatalogService> =
            Arc::new(catalogue_service(self.catalog.clone()));
        let fs: Arc<FileSystemService> = Arc::new(FileSystemService::new(self.fs.clone()));
        let storage: Arc<StorageService> = storage_service(self.storage.clone());
        mount_service(&context, tool_runtime.clone()).await?;
        mount_service(&context, agent_runtime).await?;
        mount_service(&context, session).await?;
        mount_service(&context, catalog).await?;
        mount_service(&context, fs).await?;
        mount_service(&context, storage).await?;
        match self.session_meta_mount {
            Mount::Published => {
                mount_service(&context, session_meta_service(self.meta.clone())).await?
            }
            Mount::Empty => mount_empty::<SessionMetaService>(&context).await?,
        }
        // HTTP 服务器是必需依赖（七条 REST 的挂载点）：装配只取它的 `registrar_for`，不监听端口。
        mount_service(&context, http_service(&FakeHttpServer::new())).await?;
        // 可选服务。
        if self.mount_attachments {
            mount_service(&context, self.attachments.service()).await?;
        }
        match self.task_jobs_mount {
            // 只给"缺必需依赖"的用例用：不发布服务槽，代次停在等待。
            TaskJobsMount::Absent => {}
            TaskJobsMount::Fake => {
                mount_service(
                    &context,
                    Arc::new(TaskJobsService::new(Arc::new(self.task_jobs.clone()))),
                )
                .await?;
            }
            TaskJobsMount::Real => {
                let prepared = PreparedPlugin::prepare(
                    TaskJobsPlugin,
                    TaskJobsPluginConfig {
                        activity: Default::default(),
                        enabled: true,
                        max_running_per_session: 4,
                        output_limit: 1024 * 1024,
                        termination_grace: Duration::from_millis(100),
                        output_root: self.directory.path().join("task-outputs"),
                        events: {
                            let recorded = Arc::clone(&self.task_events);
                            Arc::new(move |event: JobEvent| {
                                recorded
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .push(event);
                            })
                        },
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
                let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
                self.published_task_jobs = Some(
                    context
                        .reflect()
                        .get::<TaskJobsService>(ServiceVisibility::Published)
                        .expect("the reflection lookup succeeds")
                        .expect("the task registry service slot is published"),
                );
                self.task_jobs_fiber = Some(fiber);
            }
        }
        if let Some(on) = match self.team_flag {
            TeamFlag::On => Some(true),
            TeamFlag::Off => Some(false),
            TeamFlag::Undefined | TeamFlag::Absent => None,
        } {
            self.flags.set("team.enabled", on);
        }
        if self.team_flag != TeamFlag::Absent {
            mount_service(&context, self.flags.service()).await?;
        }
        // 公开事件链路先于被测插件挂载：插件激活时要能读到映射登记服务，才能把 5 条团队事件映射
        // 登记进事件目录。
        if self.public_events {
            self.mount_public_events(&context).await?;
        }
        // 被测插件。子代理元数据与派发台账的落点都由会话服务回答父会话数据目录，配置里没有
        // 它们的路径字段。
        let config = AgentCoordinationConfig {
            tool_authority: Arc::clone(&self.authority),
            teams_root: self.teams_root(),
            gates: GateSettings::from_pairs(&[]),
        };
        let prepared = PreparedPlugin::prepare(AgentCoordinationPlugin, config)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
        self._runtime = Some(runtime);
        self.context = Some(context);
        self.fiber = Some(fiber.clone());
        self.tool_runtime = Some(tool_runtime);
        Ok(fiber)
    }

    /// 挂载公开事件链路（作用域 → 总线 → 传输适配器）并把 leader 会话绑进作用域。
    ///
    /// 绑定是会话级团队事件能投递的前提：传输适配器只按已建立的 Scope 绑定发布，缺绑定时
    /// `NotificationScope::Session` 会以 `InvalidContext` 拒收——那正是"没有客户端在听"的形态。
    async fn mount_public_events(&mut self, context: &Context) -> io::Result<()> {
        let scopes_plugin = context
            .plugin(EventScopesPlugin, ())
            .await
            .map_err(io::Error::other)?;
        scopes_plugin.ready().await.map_err(io::Error::other)?;
        let scopes = context
            .get::<EventScopesService>()
            .map_err(|_| io::Error::other("the event scopes service is published"))?
            .call(|service, _| service.clone())
            .map_err(io::Error::other)?;
        let bus_plugin = context
            .plugin(
                SseEventBusPlugin,
                SseEventBusConfig {
                    catalog: PublicEventCatalog::default(),
                    options: EventBusOptions::default(),
                    scopes: Some(Arc::new(scopes.clone())),
                    output: None,
                },
            )
            .await
            .map_err(io::Error::other)?;
        bus_plugin.ready().await.map_err(io::Error::other)?;
        let adapter = context
            .plugin(
                PublicEventAdaptersPlugin,
                PublicEventAdapterConfig::default(),
            )
            .await
            .map_err(io::Error::other)?;
        adapter.ready().await.map_err(io::Error::other)?;
        // 绑定用的工作区只要求是绝对路径：本用例不落盘，取临时目录下一个固定名字。
        let workspace = normalize_workspace(
            &std::env::temp_dir()
                .join("agent-coordination-public-events")
                .to_string_lossy(),
        )
        .map_err(io::Error::other)?;
        scopes
            .0
            .bind_session(LEADER_SESSION, &workspace, 1)
            .map_err(io::Error::other)?;
        self.bus = Some(
            context
                .get::<SseEventBusService>()
                .map_err(|_| io::Error::other("the event bus service is published"))?
                .call(|service, _| service.clone())
                .map_err(io::Error::other)?,
        );
        Ok(())
    }

    /// 事件总线句柄：只在 [`PluginHarness::public_events`] 打开时存在。
    fn bus(&self) -> SseEventBusService {
        self.bus
            .as_ref()
            .expect("the harness mounts the public event bus")
            .clone()
    }

    /// 发布后的服务槽；没有发布时 `None`。
    fn published(&self) -> Option<Arc<AgentCoordinationService>> {
        self.context
            .as_ref()
            .expect("the harness is mounted")
            .reflect()
            .get::<AgentCoordinationService>(ServiceVisibility::Published)
            .expect("the reflection lookup succeeds")
    }

    /// 发布后的服务槽；用例的常规入口。
    fn service(&self) -> Arc<AgentCoordinationService> {
        self.published().expect("the service slot is published")
    }

    /// 运行时根上下文：用例在它上面派发附件收集 waterfall（与上游插件的入口一致）。
    fn context(&self) -> &Context {
        self.context.as_ref().expect("the harness is mounted")
    }

    /// 工具运行时服务句柄（挂载时交给插件的那一份）。
    fn tool_runtime(&self) -> Arc<ToolRuntimeService> {
        self.tool_runtime
            .as_ref()
            .expect("the harness is mounted")
            .clone()
    }

    /// 真实任务注册表插件的服务槽：只有 [`TaskJobsMount::Real`] 下才存在。
    fn task_jobs_service(&self) -> Arc<TaskJobsService> {
        self.published_task_jobs
            .as_ref()
            .expect("the real task-jobs plugin is mounted")
            .clone()
    }

    /// 真实注册表发布过的事件快照（按发布顺序）；只在 [`TaskJobsMount::Real`] 下有内容。
    fn recorded_task_events(&self) -> Vec<JobEvent> {
        self.task_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 某个任务某一类事件的第一条；没有时给出带任务编号的失败说明。
    fn task_event(&self, task_id: &str, event_type: JobEventType) -> JobEvent {
        self.recorded_task_events()
            .into_iter()
            .find(|event| event.task_id.as_str() == task_id && event.event_type == event_type)
            .unwrap_or_else(|| {
                panic!("the registry published no {event_type:?} event for task {task_id}")
            })
    }

    /// 卸载被测插件；真实任务注册表插件（如果挂了）在同一处退役。
    async fn dispose(&mut self) {
        let fiber = self.fiber.take().expect("the plugin is mounted");
        tokio::time::timeout(WAIT_TIMEOUT, fiber.dispose())
            .await
            .expect("the dispose completes: the defer cancels and joins every member round")
            .expect("the fiber disposes without an error");
        if let Some(fiber) = self.task_jobs_fiber.take() {
            let report = tokio::time::timeout(WAIT_TIMEOUT, fiber.dispose())
                .await
                .expect("the task-jobs dispose completes")
                .expect("the task-jobs fiber disposes without an error");
            assert!(
                report.cleanup_failures.is_empty(),
                "the task registry retires cleanly: {:?}",
                report.cleanup_failures
            );
        }
    }

    /// 当前工具名（在册，按登记顺序）。
    fn tool_names(&self) -> Vec<String> {
        let mut names = self.tools.active_names();
        names.sort_unstable();
        names
    }

    /// 一次工具调用的可信上下文：授权范围就是装配用的根范围。
    fn call_context(&self) -> ToolCallContext {
        let trusted = self
            .authority
            .caller(
                AgentId::from(LEADER_AGENT),
                SessionId::from(LEADER_SESSION),
                Vec::new(),
            )
            .expect("the caller is minted in this authority domain");
        let policy = ToolAccessPolicy::new(
            trusted,
            self.authority.root_scope(),
            None::<BTreeSet<ToolName>>,
            BTreeSet::new(),
        )
        .expect("the policy is in the same authority domain");
        let mut request = CallContext::new(
            RequestId::new("request"),
            TraceId::new("trace"),
            Instant::now() + Duration::from_secs(60),
            SubjectId::from("test"),
        );
        request.session_id = Some(SessionId::from(LEADER_SESSION));
        // 轮次与调用编号都会进任务事件：给一个非空轮次，断言才有意义。
        request.turn_id = Some(TurnId::from("turn-1"));
        ToolCallContext::new(request, policy)
            .expect("the request and the caller agree on the session")
    }

    /// 建队请求：leader 就是默认调用方。
    fn team_request(&self) -> CreateTeamRequest {
        CreateTeamRequest {
            name: TEAM.to_owned(),
            description: Some("a parallel refactor team".to_owned()),
            session_id: SessionId::from(LEADER_SESSION),
            leader_agent_id: AgentId::from(LEADER_AGENT),
            teammate_mode: None,
        }
    }

    /// 派生请求：调用方就是 leader。
    fn member_request(&self) -> CreateMemberRequest {
        CreateMemberRequest {
            team_name: TEAM.to_owned(),
            member_name: MEMBER.to_owned(),
            task_prompt: "explore the repository".to_owned(),
            model: None,
            cwd: None,
            force_plan: false,
            permission_mode: None,
            caller: CallerContext {
                session_id: SessionId::from(LEADER_SESSION),
                agent_id: AgentId::from(LEADER_AGENT),
                agent_type: None,
            },
        }
    }
}

/// 挂载一个服务提供者并等它进入活动状态。
async fn mount_service<S: cordis_plugin_sdk::Service>(
    context: &Context,
    value: Arc<S>,
) -> io::Result<()> {
    let prepared = PreparedPlugin::prepare(Provides::new(value), ())
        .map_err(|error| io::Error::other(error.to_string()))?;
    let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
    assert_eq!(
        fiber.state().state,
        FiberState::Active,
        "the fake provider becomes active"
    );
    Ok(())
}

/// 只把一个服务槽预留为空。
async fn mount_empty<S: cordis_plugin_sdk::Service>(context: &Context) -> io::Result<()> {
    let prepared = PreparedPlugin::prepare(ProvidesEmpty::<S>::new(), ())
        .map_err(|error| io::Error::other(error.to_string()))?;
    let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
    assert_eq!(
        fiber.state().state,
        FiberState::Active,
        "the empty slot becomes active"
    );
    Ok(())
}

/// 轮询直到条件成立；超时直接失败，避免用例挂在不确定的调度上。
async fn wait_until(label: &str, mut predicate: impl FnMut() -> bool) {
    let mut waited = Duration::ZERO;
    while waited < WAIT_TIMEOUT {
        if predicate() {
            return;
        }
        tokio::time::sleep(WAIT_POLL).await;
        waited += WAIT_POLL;
    }
    panic!("timed out waiting for {label}");
}

/// 一次附件求值的请求上下文。
fn attachment_context(session_id: &str) -> AttachmentContext {
    AttachmentContext {
        session_id: SessionId::from(session_id),
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 200_000,
        model: ModelRef {
            provider_id: Some("main".to_owned()),
            model_id: "model-x".to_owned(),
        },
    }
}

/// 经工具运行时调用一次 `Agent`，返回结构化载荷。
///
/// 走的是真实路径：工具运行时准备 → 调用注册的定义 → 返回结构化值。用例只关心载荷，因此把
/// "准备是即时的、结果是值"这两条前置断言收在这里，与既有同步派发用例保持同一口径。
async fn invoke_agent(harness: &PluginHarness, arguments: Value) -> Value {
    let runtime = harness.tool_runtime();
    let prepared = runtime
        .prepare(
            ToolCall {
                call_id: ToolCallId::new("call-agent"),
                name: ToolName::new("Agent").expect("constant tool name"),
                arguments,
            },
            harness.call_context(),
        )
        .await
        .expect("the tool runtime accepts the call");
    let ToolPreparation::Ready(prepared) = prepared else {
        panic!("a registered tool is prepared, not settled up front");
    };
    let result = runtime
        .invoke(prepared)
        .await
        .expect("the tool body returns a value");
    let Ok(ToolOutcome::Completed(tool_result)) = result.outcome() else {
        panic!("the agent call produces a value: {:?}", result.outcome());
    };
    tool_result
        .structured
        .as_ref()
        .expect("the produced payload is structured")
        .clone()
}

/// 按 agent-runtime 的发布方式给业务载荷套上统一外层：来源标签取运行时的 `SOURCE`，会话标识取自
/// 载荷，事件名取事件类型的常量。
fn runtime_event<T>(name: &'static str, session_id: &SessionId, properties: T) -> EventEnvelope<T> {
    EventEnvelope::new(
        "evt_agent_coordination_test",
        name,
        "2026-12-14T00:00:00.000Z",
        properties,
    )
    .with_source(ev::SOURCE)
    .with_session_id(session_id.to_string())
}

/// 一次工具调用完成的运行时事件；进度上报表据此记下"本轮最近工具"。
fn tool_call_completed(session_id: &SessionId, tool: &str) -> EventEnvelope<ToolCallCompleted> {
    runtime_event(
        ToolCallCompletedEvent::NAME,
        session_id,
        ToolCallCompleted {
            session_id: session_id.clone(),
            run_id: RunId::new("run-1"),
            turn_id: TurnId::new("turn-1"),
            call_id: format!("call-{tool}"),
            tool: tool.to_owned(),
            input: json!({}),
            block: BlockLocation {
                message_id: "message-1".to_owned(),
                part_id: "part-1".to_owned(),
                started_at_ms: 0,
            },
            // 流量事件只用来驱动进度：结果内容不参与上报，这里取最简单的终态值。
            result: ToolResult::Cancelled,
            ended_at_ms: 0,
        },
    )
}

/// 一轮结束的运行时事件；进度上报表据此把这一轮写进任务登记簿。
fn turn_end(session_id: &SessionId) -> EventEnvelope<LoopStageNotification> {
    runtime_event(
        LoopStageEvent::NAME,
        session_id,
        LoopStageNotification {
            session_id: session_id.clone(),
            run_id: RunId::new("run-1"),
            turn_id: Some(TurnId::new("turn-1")),
            stage: LoopStage::TurnEnd,
        },
    )
}

/// 只收集事件正文的 tracing 订阅器：用来断言固定诊断真的打出来了。
///
/// 用例跑在 `#[tokio::test]` 的 current_thread 运行时上，装配的 `apply` 与 defer 都在同一线程执行，
/// 因此线程局部的 `set_default` 能覆盖整段装配。断言按**正文片段**匹配，不依赖事件顺序。
#[derive(Clone, Default)]
struct CapturedWarnings(Arc<Mutex<Vec<String>>>);

impl CapturedWarnings {
    /// 构造一个空收集器。
    fn new() -> Self {
        Self::default()
    }

    /// 取出已经记录的事件正文。
    fn messages(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl tracing::Subscriber for CapturedWarnings {
    /// 全部级别都放行：装配里的固定诊断既有 WARN 也有 INFO。
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    /// 替身不跟踪 span：只给一个固定编号。
    fn new_span(&self, _attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    /// 替身不记录 span 字段。
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    /// 替身不追踪 span 关系。
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    /// 记录事件里 `message` 字段的文本。
    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = MessageText(String::new());
        event.record(&mut visitor);
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(visitor.0);
    }

    /// 替身不追踪 span 进入。
    fn enter(&self, _span: &tracing::span::Id) {}

    /// 替身不追踪 span 退出。
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// 事件访问者：只保留 `message` 字段。
struct MessageText(String);

impl tracing::field::Visit for MessageText {
    /// `message` 字段的调试渲染；其余字段忽略。
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

#[tokio::test]
async fn mounting_publishes_the_slot_and_registers_four_tools() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    let service = harness.service();
    assert!(
        service
            .subagent
            .list_subagents(&SessionId::from(LEADER_SESSION))
            .await
            .expect("the dispatch ledger answers")
            .is_empty(),
        "a fresh generation has no dispatched subagents"
    );
    assert_eq!(
        harness.tool_names(),
        vec![
            "Agent".to_owned(),
            "SendMessage".to_owned(),
            "TeamCreate".to_owned(),
            "TeamDelete".to_owned(),
        ],
        "exactly the four coordination tools are registered"
    );
    assert_eq!(
        harness.tools.events(),
        vec![
            "register:Agent".to_owned(),
            "register:TeamCreate".to_owned(),
            "register:TeamDelete".to_owned(),
            "register:SendMessage".to_owned(),
        ],
        "the definitions are registered in assembly order"
    );
    assert!(
        harness.tools.all_enabled(),
        "every registration is enabled: a disabled one is invisible to the model"
    );

    // 静态段：附件服务在位时注册一次静态段与三个序列化服务（名册、邮箱、存活状态）。
    assert_eq!(
        harness.attachments.section_names(),
        vec!["team_context".to_owned()],
        "the team context section is registered once"
    );
    assert_eq!(
        harness.attachments.serializer_subtypes(),
        vec![
            attachment_subtype::TEAM_CONTEXT.to_owned(),
            attachment_subtype::TEAMMATE_MAILBOX.to_owned(),
            attachment_subtype::TEAMMATE_HEARTBEAT_STATUS.to_owned(),
        ],
        "every team attachment subtype gets its serializer once"
    );

    // 建队会经真实求值端口刷新缓存，静态段因此对本会话产出一个附件。
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    let emitted = harness
        .attachments
        .static_attachments(&attachment_context(LEADER_SESSION))
        .expect("every registered section evaluates");
    assert_eq!(
        emitted.len(),
        1,
        "the cached leader session yields one attachment"
    );
    assert_eq!(emitted[0].subtype, attachment_subtype::TEAM_CONTEXT);
    assert_eq!(emitted[0].part_kind, Some(PartKind::Text));
    let text = emitted[0]
        .content
        .as_str()
        .expect("the attachment carries the rendered roster text");
    assert!(text.contains(&format!("team: {TEAM}\n")), "{text}");
    assert!(
        !text.contains("- "),
        "a team without members renders an empty roster: {text}"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn disposing_withdraws_the_slot_and_unregisters_everything_in_order() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();

    // 布置一个停在后台的成员轮次：`hold_waits` 让结算 future 挂在终态等待上。
    harness.agent.hold_waits();
    harness.agent.script_status(VisibilityStatus::Busy);
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    service
        .team
        .create_member(harness.member_request())
        .await
        .expect("the member is spawned");
    wait_until("the member round is waiting for its terminal state", || {
        harness.agent.in_flight_waits() == 1
    })
    .await;

    harness.dispose().await;

    assert!(
        harness.published().is_none(),
        "the service slot is withdrawn on dispose"
    );
    assert!(
        harness.tool_names().is_empty(),
        "every coordination tool is unregistered"
    );
    // 先注销、后排空：两步各自覆盖四个工具，顺序在事件记录里可见。
    let events = harness.tools.events();
    let cleanup = &events[4..];
    assert_eq!(
        cleanup.len(),
        8,
        "four unregister steps and four drains: {cleanup:?}"
    );
    assert!(
        cleanup[..4]
            .iter()
            .all(|event| event.starts_with("unregister:")),
        "the registration surface is withdrawn before draining: {cleanup:?}"
    );
    assert!(
        cleanup[4..].iter().all(|event| event.starts_with("drain:")),
        "each receipt is drained after unregistering: {cleanup:?}"
    );
    assert!(
        harness.attachments.section_names().is_empty(),
        "the static section is unregistered"
    );
    assert_eq!(
        harness.agent.in_flight_waits(),
        0,
        "dispose cancels and joins the member round instead of leaving it waiting"
    );
}

#[tokio::test]
async fn a_missing_required_service_fails_apply_without_publishing() {
    let mut harness = PluginHarness::new();
    // 只预留空槽位：依赖门禁放行，`apply` 取服务时失败。
    harness.session_meta_mount = Mount::Empty;
    let fiber = harness.mount().await.expect("the fiber is admitted");

    assert_eq!(
        fiber.state().state,
        FiberState::Failed,
        "apply fails instead of publishing a partial assembly"
    );
    assert!(
        harness.published().is_none(),
        "nothing is published when a required service is missing"
    );
    assert!(
        harness.tools.registered_names().is_empty(),
        "no tool is registered when the assembly fails"
    );
    assert!(
        harness.attachments.section_names().is_empty(),
        "no static section is registered when the assembly fails"
    );
}

#[tokio::test]
async fn the_team_tools_are_absent_when_the_feature_is_explicitly_off() {
    let mut harness = PluginHarness::new();
    harness.team_flag = TeamFlag::Off;
    harness.mount().await.expect("the assembly succeeds");

    assert_eq!(
        harness.tool_names(),
        vec!["Agent".to_owned()],
        "only the dispatch tool is registered when the team feature is off"
    );
    assert_eq!(
        harness.tools.events(),
        vec!["register:Agent".to_owned()],
        "the three team tools are never registered"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn an_undefined_team_flag_still_registers_the_team_tools() {
    // 宿主接了开关基础设施但没配 `team.enabled`：按打开处理（缺省值），不是静默关闭。
    let mut harness = PluginHarness::new();
    harness.team_flag = TeamFlag::Undefined;
    harness.mount().await.expect("the assembly succeeds");

    assert_eq!(
        harness.tool_names(),
        vec![
            "Agent".to_owned(),
            "SendMessage".to_owned(),
            "TeamCreate".to_owned(),
            "TeamDelete".to_owned(),
        ],
        "an unconfigured team flag keeps the team capability"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn an_absent_feature_flag_service_keeps_the_team_tools_and_warns() {
    // 开关服务缺席：按打开处理，并记一条固定 WARN。WARN 的正文也断言，免得"漏掉这条诊断"没人发现。
    let mut harness = PluginHarness::new();
    harness.team_flag = TeamFlag::Absent;
    let warnings = CapturedWarnings::new();
    let _guard = tracing::subscriber::set_default(warnings.clone());
    harness.mount().await.expect("the assembly succeeds");

    assert_eq!(
        harness.tool_names().len(),
        4,
        "a host without a feature flag service keeps the team capability"
    );
    assert!(
        warnings.messages().iter().any(|message| message
            .contains("the feature flag service is absent; the team tools are registered as if the feature were on")),
        "the absent switch service is reported: {:?}",
        warnings.messages()
    );

    drop(_guard);
    harness.dispose().await;
}

#[tokio::test]
async fn a_team_request_through_the_tool_runtime_is_denied_when_the_feature_is_off() {
    // 团队特性关闭时 `Agent` 仍然注册，但它的团队分支必须在做任何会话/团队工作之前拒绝。
    let mut harness = PluginHarness::new();
    harness.team_flag = TeamFlag::Off;
    harness.mount().await.expect("the assembly succeeds");

    let runtime = harness.tool_runtime();
    let prepared = runtime
        .prepare(
            ToolCall {
                call_id: ToolCallId::new("call-team"),
                name: ToolName::new("Agent").expect("constant tool name"),
                arguments: json!({
                    "description": "explore",
                    "prompt": "explore the repository",
                    "team_name": TEAM,
                    "member_name": MEMBER
                }),
            },
            harness.call_context(),
        )
        .await
        .expect("the tool runtime accepts the call");
    let ToolPreparation::Ready(prepared) = prepared else {
        panic!("a registered tool is prepared, not settled up front");
    };
    let result = runtime
        .invoke(prepared)
        .await
        .expect("the body returns a value");

    let Ok(ToolOutcome::Denied { reason, code }) = result.outcome() else {
        panic!("a disabled team request is denied: {:?}", result.outcome());
    };
    assert_eq!(code.as_deref(), Some("feature_disabled"));
    assert_eq!(reason, "the team feature is disabled in this host");
    assert!(
        harness.session.created_sessions().is_empty(),
        "a denied team request creates no session"
    );
    assert!(
        !harness.teams_root().exists(),
        "a denied team request touches no team directory"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn terminating_a_member_cancels_its_round_through_the_shared_ledger() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();

    harness.agent.hold_waits();
    harness.agent.script_status(VisibilityStatus::Busy);
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    service
        .team
        .create_member(harness.member_request())
        .await
        .expect("the member is spawned");
    wait_until("the member round is waiting for its terminal state", || {
        harness.agent.in_flight_waits() == 1
    })
    .await;

    // 终止走关闭协调器：它要取消的正是生命周期层派生的那一轮——只有共享同一份台账才做得到。
    let terminated = service
        .team
        .terminate_member(
            &CallerContext {
                session_id: SessionId::from(LEADER_SESSION),
                agent_id: AgentId::from(LEADER_AGENT),
                agent_type: None,
            },
            TEAM,
            MEMBER,
        )
        .await
        .expect("the member is terminated");
    assert_eq!(
        terminated.status,
        agent_coordination_contracts::team::MemberOperationStatus::Terminated,
        "the member leaves the roster"
    );
    wait_until("the terminated round stops waiting", || {
        harness.agent.in_flight_waits() == 0
    })
    .await;

    harness.dispose().await;
}

#[tokio::test]
async fn a_tool_call_through_the_tool_runtime_dispatches_a_sync_subagent() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness
        .agent
        .script_completed("the subagent finished the review");

    let runtime = harness.tool_runtime();
    let call = ToolCall {
        call_id: ToolCallId::new("call-1"),
        name: ToolName::new("Agent").expect("constant tool name"),
        arguments: json!({
            "description": "review",
            "prompt": "say hi"
        }),
    };
    let prepared = runtime
        .prepare(call, harness.call_context())
        .await
        .expect("the tool runtime accepts the call");
    let ToolPreparation::Ready(prepared) = prepared else {
        panic!("a registered tool is prepared, not settled up front");
    };
    let result = runtime
        .invoke(prepared)
        .await
        .expect("the tool body returns a value");

    let Ok(ToolOutcome::Completed(tool_result)) = result.outcome() else {
        panic!("a plain prompt produces a value: {:?}", result.outcome());
    };
    let payload = tool_result
        .structured
        .as_ref()
        .expect("the produced payload is structured");
    assert_eq!(
        payload["form"], "sync",
        "the assembly-level dispatch is synchronous: {payload}"
    );
    assert_eq!(payload["content"], "the subagent finished the review");
    assert!(
        payload["task_id"].is_null(),
        "a synchronous subagent never registers a task"
    );
    assert_eq!(
        harness.tools.invoked_names(),
        vec!["Agent".to_owned()],
        "the invocation went through the registered definition"
    );

    // 台账里正好一条已完成的记录：装配后的服务与工具调用看到的是同一份台账。
    let listed = harness
        .service()
        .subagent
        .list_subagents(&SessionId::from(LEADER_SESSION))
        .await
        .expect("the dispatch ledger answers");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].status,
        agent_coordination_contracts::subagent::SubagentStatus::Completed
    );

    harness.dispose().await;
}

#[tokio::test]
async fn the_task_registry_is_a_required_dependency() {
    // 任务注册表没有降级形态：宿主没发布 `TaskJobsService` 时代次停在等待，而不是装出一个
    // "看起来能派发、其实不登记"的协同层。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Absent;
    let fiber = harness.mount().await.expect("the fiber is admitted");

    let snapshot = fiber.state();
    assert_eq!(
        snapshot.state,
        FiberState::Pending,
        "the generation waits for the registry instead of applying"
    );
    assert!(
        snapshot
            .missing_dependencies
            .contains(&TaskJobsService::NAME),
        "the registry is the missing dependency: {:?}",
        snapshot.missing_dependencies
    );
    assert!(
        harness.published().is_none(),
        "nothing is published while the required registry is missing"
    );
    assert!(
        harness.tools.registered_names().is_empty(),
        "no tool is registered while the required registry is missing"
    );
}

#[tokio::test]
async fn a_sync_subagent_registers_a_foreground_task_with_the_agent_id() {
    // 同步派发也登记任务：以前台形态入册（不进入任务列表、不发 `task.started`），编号就是子代理
    // 标识，收场时发一条带 `foreground` 标记的通知。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Fake;
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("the review is done");

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "review",
            "prompt": "say hi"
        }),
    )
    .await;
    assert_eq!(payload["form"], "sync", "{payload}");
    assert!(
        payload["task_id"].is_null(),
        "a synchronous run has no task id in the tool payload: the result is the reply"
    );

    let specs = harness.task_jobs.started_specs();
    assert_eq!(
        specs.len(),
        1,
        "the synchronous dispatch registers exactly one task"
    );
    let spec = &specs[0];
    assert!(
        spec.foreground,
        "a synchronous dispatch is registered in the foreground form"
    );
    assert_eq!(
        spec.task_id.as_ref().map(|id| id.as_str()),
        payload["agent_id"].as_str(),
        "the task id is the subagent id, so the ledger and the child session share the key"
    );
    assert_eq!(
        spec.kind,
        JobKind::Managed,
        "the coordinated task is producer driven"
    );
    // 同步子代理与后台同形地可见，因此也必须能被通用取消接口停止：登记带取消钩子。
    assert_eq!(
        spec.termination,
        Termination::CancelClosure,
        "a synchronous subagent is stoppable through the generic task API"
    );
    assert!(
        spec.cancel.is_some(),
        "the registered cancel closure is what interrupts the run"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn a_background_subagent_reports_progress_once_per_tool_turn() {
    // task.progress 的唯一生产调用方是进度上报表：它观察子会话的工具调用与轮次事件，按轮把
    // "最近一次工具"写进任务登记簿。用例经真实的 Cordis 上下文发事件，断言端口收到的入参。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Fake;
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("the review is done");
    // 运行停在"已受理、未收场"：进度表项在收场时删除，必须先让它活着才能观察上报。
    harness.agent.hold_waits();

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    let session = SessionId::from(
        payload["agent_id"]
            .as_str()
            .expect("the payload names the subagent"),
    );

    // 一轮里两次工具调用 + 一次轮次结束：只在轮次结束时上报一次，工具名取这一轮的最后一次。
    harness
        .context()
        .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Bash"))
        .expect("the tool-completed event is dispatched");
    harness
        .context()
        .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Read"))
        .expect("the tool-completed event is dispatched");
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&session))
        .expect("the turn-end event is dispatched");

    let reports = harness.task_jobs.progress_reports();
    assert_eq!(
        reports.len(),
        1,
        "one tool turn produces exactly one progress report"
    );
    let (task_id, report) = &reports[0];
    assert_eq!(
        task_id.as_str(),
        "task-1",
        "the report targets the task handle the registry returned at registration"
    );
    assert_eq!(
        report.last_tool_name.as_deref(),
        Some("Read"),
        "the report carries the last tool of the turn"
    );
    assert!(
        report.description.is_none(),
        "the port has no description to carry"
    );
    assert!(
        report.usage.is_none(),
        "the port has no usage to carry at progress time"
    );

    // 没有工具调用的轮次不上报；未跟踪的会话也不会产生任何上报。
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&session))
        .expect("the turn-end event is dispatched");
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&SessionId::from(OTHER_SESSION)))
        .expect("the turn-end event is dispatched");
    assert_eq!(
        harness.task_jobs.progress_reports().len(),
        1,
        "a turn without tool calls and a stranger session report nothing"
    );

    // 收场之后迟到的事件不再产生上报：表项由监控台账删除。
    harness.agent.release_waits();
    wait_until("the background run settles in the task registry", || {
        !harness.task_jobs.finishes().is_empty()
    })
    .await;
    harness
        .context()
        .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Write"))
        .expect("the tool-completed event is dispatched");
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&session))
        .expect("the turn-end event is dispatched");
    assert_eq!(
        harness.task_jobs.progress_reports().len(),
        1,
        "a settled run reports no further progress"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn a_sync_subagent_reports_progress_through_its_foreground_task() {
    // 同步前台与后台在进度上报上一致（登记簿的约定）：等待期间发轮次事件应当写进登记簿；
    // 等待返回后表项随即删除，迟到事件不再上报。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Fake;
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("the review is done");
    harness.agent.hold_waits();

    let driver = async {
        wait_until(
            "the synchronous run is waiting for its terminal state",
            || harness.agent.in_flight_waits() >= 1,
        )
        .await;
        let session = harness
            .session
            .created_sessions()
            .first()
            .and_then(|params| params.session_id.clone())
            .expect("the child session carries its id");
        harness
            .context()
            .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Read"))
            .expect("the tool-completed event is dispatched");
        harness
            .context()
            .emit::<LoopStageEvent>(turn_end(&session))
            .expect("the turn-end event is dispatched");
        harness.agent.release_waits();
        session
    };
    let (payload, session) = tokio::join!(
        invoke_agent(
            &harness,
            json!({
                "description": "review",
                "prompt": "say hi"
            }),
        ),
        driver
    );
    assert_eq!(payload["form"], "sync", "{payload}");

    let reports = harness.task_jobs.progress_reports();
    assert_eq!(
        reports.len(),
        1,
        "the foreground task reports the tool turn like a background task"
    );
    assert_eq!(
        reports[0].1.last_tool_name.as_deref(),
        Some("Read"),
        "the report carries the last tool of the turn"
    );

    // 等待已经返回：表项删除，迟到事件不再上报。
    harness
        .context()
        .emit::<ToolCallCompletedEvent>(tool_call_completed(&session, "Bash"))
        .expect("the tool-completed event is dispatched");
    harness
        .context()
        .emit::<LoopStageEvent>(turn_end(&session))
        .expect("the turn-end event is dispatched");
    assert_eq!(
        harness.task_jobs.progress_reports().len(),
        1,
        "a settled foreground run reports no further progress"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn cancelling_a_background_task_aborts_the_run_and_settles_both_ledgers() {
    // 取消融合：通用任务取消接口直接调登记簿的 `stop`，生产方钩子负责中断 Run、释放实例并
    // 结算派发台账；任务终态由登记簿自己写成 `Terminated`，不再借 `finish(Failed)` 表达。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Real;
    harness.mount().await.expect("the assembly succeeds");
    harness.agent.script_completed("never observed");
    let registry = harness.task_jobs_service();
    let owner = SessionId::from(LEADER_SESSION);

    harness.agent.hold_waits();
    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    let agent_id = payload["agent_id"]
        .as_str()
        .expect("the payload names the subagent")
        .to_owned();

    let stopped = registry
        .registry()
        .stop(&JobId::new(agent_id.clone()), StopCause::User)
        .expect("the registry accepts the stop");
    assert!(
        matches!(stopped, StopResult::Requested),
        "the first stop is accepted: {stopped:?}"
    );

    let job = registry
        .registry()
        .get(&JobId::new(agent_id.clone()))
        .expect("the stopped task stays readable");
    assert_eq!(
        job.status,
        JobStatus::Terminated,
        "the registry settles the task itself: {job:?}"
    );

    let notification = harness.task_event(&agent_id, JobEventType::Notification);
    assert_eq!(
        notification.properties["status"], "stopped",
        "a cancelled task reports the stopped terminal: {}",
        notification.properties
    );
    assert_eq!(
        notification.properties["cancelled"], true,
        "a user cancel is flagged on the notification: {}",
        notification.properties
    );

    // 钩子是异步的：等它中断 Run、释放实例并结算派发台账。
    let mut waited = Duration::ZERO;
    loop {
        let aborted = harness
            .agent
            .aborts()
            .iter()
            .any(|session| session.as_str() == agent_id);
        let disposed = harness
            .agent
            .disposes()
            .iter()
            .any(|session| session.as_str() == agent_id);
        let record = harness
            .service()
            .subagent
            .get_subagent_result(&owner, &AgentId::from(agent_id.as_str()))
            .await
            .expect("the dispatch ledger answers");
        if aborted && disposed && record.status == SubagentStatus::Terminated {
            break;
        }
        assert!(
            waited < WAIT_TIMEOUT,
            "timed out waiting for the cancel hook to interrupt the run"
        );
        tokio::time::sleep(WAIT_POLL).await;
        waited += WAIT_POLL;
    }

    harness.agent.release_waits();
    harness.dispose().await;
}

#[tokio::test]
async fn a_background_request_registers_the_task_in_the_mounted_registry() {
    // 注册表在位的宿主：装配选真实适配器，后台请求经注册表登记，任务编号回到工具载荷。
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;

    assert_eq!(
        payload["form"], "background",
        "a mounted registry keeps the request in the background: {payload}"
    );
    assert_eq!(
        payload["task_id"], "task-1",
        "the id the registry allocated is carried into the tool payload"
    );

    let specs = harness.task_jobs.started_specs();
    assert_eq!(specs.len(), 1, "exactly one task is registered");
    let spec = &specs[0];
    assert_eq!(
        spec.kind,
        JobKind::Managed,
        "the coordinated task is producer driven"
    );
    assert_eq!(spec.label, "explore", "the description is the label");
    // 生产方指定的编号就是子代理标识：任务台账、`task.*` 事件与子会话共用同一个键。
    assert_eq!(
        spec.task_id.as_ref().map(|id| id.as_str()),
        payload["agent_id"].as_str(),
        "the task id is the subagent id"
    );
    assert!(
        !spec.foreground,
        "a background dispatch is not registered in the foreground form"
    );
    // 装配层只看得到派发链路的登记口径：后台派发把 `owner` 与 `parent_session_id` 都填成调用方
    // 会话，因此这里两者相等是**被测行为**，不是夹具偷懒；`owner` 与 `parent` 取值不同的守卫在
    // `tests/unit/ports/task_jobs/tests.rs` 的 `registration()` 夹具里。
    assert_eq!(
        spec.owner,
        SessionId::from(LEADER_SESSION),
        "the registry owner is the parent/leader session"
    );
    assert_eq!(
        spec.parent_session_id,
        Some(SessionId::from(LEADER_SESSION)),
        "the direct parent session is passed through"
    );
    assert_eq!(
        spec.output,
        OutputMode::Append,
        "the producer appends its own output"
    );
    // 子代理类型与父代理是登记时的两条自定义属性：请求没声明类型，解析结果是内置的通用代理；
    // 父代理固定是这次派发的调用方。
    assert_eq!(
        spec.attributes.get("agent_type"),
        Some(&json!("general-purpose")),
        "the subagent type rides along as a producer attribute: {}",
        Value::Object(spec.attributes.clone())
    );
    assert_eq!(
        spec.attributes.get("parent_agent_id"),
        Some(&json!(LEADER_AGENT)),
        "the dispatching agent rides along as a producer attribute: {}",
        Value::Object(spec.attributes.clone())
    );
    // 工具调用身份整份进登记簿：事件因此能带上调用编号、任务类型与轮次。
    let tool_call = spec
        .tool_call
        .as_ref()
        .expect("a tool-initiated dispatch registers its tool call");
    assert_eq!(tool_call.tool_use_id, "call-agent");
    assert_eq!(tool_call.task_type.as_deref(), Some("local_agent"));
    assert_eq!(
        tool_call.turn_id,
        Some(TurnId::from("turn-1")),
        "the turn comes from the tool call context"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn a_background_subagent_settles_the_real_task_registry_and_the_dispatch_record_together() {
    // 接缝用例：不替换 `TaskJobs`，也不替换 `TaskRuntimePort`。挂真实 `task-jobs` 插件与协同
    // 插件，后台派发 → 注册表登记 → 后台监控台账等终态并结算 → 两个台账对同一个终态达成一致。
    let mut harness = PluginHarness::new();
    harness.task_jobs_mount = TaskJobsMount::Real;
    harness.mount().await.expect("the assembly succeeds");
    harness
        .agent
        .script_completed("the subagent finished the review");
    let registry = harness.task_jobs_service();
    let owner = SessionId::from(LEADER_SESSION);

    // 把终态等待挂起：登记已经发生、结算还没有，因此可以观察两边都在跑。
    harness.agent.hold_waits();
    let payload = invoke_agent(
        &harness,
        json!({
            "description": "explore",
            "prompt": "explore the repository",
            "run_in_background": true
        }),
    )
    .await;
    assert_eq!(payload["form"], "background", "{payload}");
    let agent_id = AgentId::from(
        payload["agent_id"]
            .as_str()
            .expect("the payload names the subagent"),
    );
    let task_id = payload["task_id"]
        .as_str()
        .expect("the payload carries the task id")
        .to_owned();

    // 注册表里真的有一条同编号的任务，此刻仍在运行。
    let listed = registry.registry().list(&owner);
    assert_eq!(
        listed.len(),
        1,
        "the registry registered the dispatch: {listed:?}"
    );
    assert_eq!(
        listed[0].id.as_str(),
        task_id,
        "the task id in the tool payload is the registry id"
    );
    assert_eq!(
        listed[0].status,
        JobStatus::Running,
        "the run is still in flight: {listed:?}"
    );

    // 登记事件里带着子代理类型、父代理与工具调用身份：属性由登记簿展平进载荷，模型侧通知文本与
    // 对外事件读的是同一份。
    let started = harness.task_event(&task_id, JobEventType::Started);
    assert_eq!(
        started.properties["agent_type"], "general-purpose",
        "the producer attribute is flattened into the started event: {}",
        started.properties
    );
    assert_eq!(
        started.properties["parent_agent_id"], LEADER_AGENT,
        "the dispatching agent is part of the registration: {}",
        started.properties
    );
    assert_eq!(
        started.properties["tool_use_id"], "call-agent",
        "the tool call identity of the dispatch is part of the event: {}",
        started.properties
    );
    assert_eq!(
        started.properties["task_type"], "local_agent",
        "the tool declares its own task type: {}",
        started.properties
    );
    assert_eq!(
        started.properties["turn_id"], "turn-1",
        "the turn rides along with the tool call: {}",
        started.properties
    );

    let running = harness
        .service()
        .subagent
        .get_subagent_result(&SessionId::from(LEADER_SESSION), &agent_id)
        .await
        .expect("the dispatch ledger answers");
    assert_eq!(
        running.task_id.as_ref().map(|id| id.as_str()),
        Some(task_id.as_str()),
        "the dispatch record carries the same task id"
    );
    assert_eq!(
        running.status,
        SubagentStatus::Running,
        "the dispatch record is running while the round is held"
    );

    // 放行终态：后台监控台账等 `wait_submission`、结算注册表，然后写派发记录。
    harness.agent.release_waits();
    let mut waited = Duration::ZERO;
    loop {
        let job = registry.registry().get(&JobId::new(task_id.clone()));
        let record = harness
            .service()
            .subagent
            .get_subagent_result(&SessionId::from(LEADER_SESSION), &agent_id)
            .await
            .expect("the dispatch ledger answers");
        if job.as_ref().is_some_and(|job| job.status.is_terminal())
            && matches!(
                record.status,
                SubagentStatus::Completed | SubagentStatus::Failed | SubagentStatus::Terminated
            )
        {
            break;
        }
        assert!(
            waited < WAIT_TIMEOUT,
            "timed out waiting for the registry and the dispatch record to settle"
        );
        tokio::time::sleep(WAIT_POLL).await;
        waited += WAIT_POLL;
    }

    let job = registry
        .registry()
        .get(&JobId::new(task_id.clone()))
        .expect("the registry still lists the settled task");
    let record = harness
        .service()
        .subagent
        .get_subagent_result(&SessionId::from(LEADER_SESSION), &agent_id)
        .await
        .expect("the dispatch ledger answers");

    // 两个台账写出同一个终态与同一句摘要：适配器没有在两边各说各话。
    assert_eq!(
        record.status,
        SubagentStatus::Completed,
        "the dispatch record settles as completed"
    );
    assert_eq!(
        job.status,
        JobStatus::Completed,
        "the registry settles as completed"
    );
    assert_eq!(
        record.summary.as_deref(),
        Some("the subagent finished the review"),
        "the dispatch record keeps the run report's summary"
    );
    assert_eq!(
        job.summary.as_deref(),
        Some("the subagent finished the review"),
        "the registry keeps the same summary the adapter forwarded"
    );

    // 终态通知同样带着子代理类型：模型侧的 `task.notification` 文本按这个属性补 `agent_type` 行。
    let notification = harness.task_event(&task_id, JobEventType::Notification);
    assert_eq!(
        notification.properties["agent_type"], "general-purpose",
        "the producer attribute survives into the terminal notification: {}",
        notification.properties
    );
    // 登记簿不区分事件类型，`parent_agent_id` 一样带出；只有公开投影会按事件类型裁掉它
    // （见 `bootstrap` 的 `STARTED_ONLY_ATTRIBUTES`）。
    assert_eq!(
        notification.properties["parent_agent_id"], LEADER_AGENT,
        "the registry keeps every attribute on every event: {}",
        notification.properties
    );

    harness.dispose().await;
}

#[tokio::test]
async fn disposing_without_a_member_round_still_unregisters_everything() {
    // 没有成员轮次时清理也必须完整：defer 的每一步都不能依赖"有东西可清"。
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    assert_eq!(harness.agent.in_flight_waits(), 0);

    harness.dispose().await;

    assert!(harness.published().is_none());
    assert!(harness.tool_names().is_empty());
    assert!(harness.attachments.section_names().is_empty());
    assert_eq!(harness.tools.drained_names().len(), 4);
    assert_eq!(harness.tools.unregistered_names().len(), 4);
}

#[tokio::test]
async fn a_member_round_is_visible_on_the_roster_while_it_runs() {
    // 装配后的成员编排仍然可用：建队、派生、查询详情都经发布的服务端口。
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();
    harness.agent.hold_waits();
    harness.agent.script_status(VisibilityStatus::Busy);
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    service
        .team
        .create_member(harness.member_request())
        .await
        .expect("the member is spawned");

    let detail = service
        .team
        .get_member_detail(TEAM, MEMBER)
        .await
        .expect("the member is on the roster");
    assert_eq!(detail.member.name, MEMBER);
    assert_eq!(detail.status, MemberStatus::Running);
    assert_eq!(
        detail.running_rounds, 1,
        "the member ledger owns one in-flight round"
    );

    harness.dispose().await;
}

/// 在根上下文上派发一次 `context/attachments/collect` waterfall（上游插件的同一入口）。
///
/// 与直接调 `collect` 的单测不同，这里验证的是**接线**：事件类型、`global()` 选项与插件代次里的
/// Listener 都必须是活的，否则结果里不会出现团队附件。
async fn collect_attachments(
    harness: &PluginHarness,
    session: &str,
    phase: AttachmentCollectPhase,
) -> Vec<AttachmentMessage> {
    let payload = AttachmentCollectPayload {
        session_id: SessionId::from(session),
        query_source: QuerySource("main".to_owned()),
        model: ModelRef {
            provider_id: Some("main".to_owned()),
            model_id: "model-x".to_owned(),
        },
        messages: Vec::new(),
        cancellation: CancellationToken::new(),
        phase,
        attachments: Vec::new(),
    };
    harness
        .context()
        .waterfall::<AttachmentCollectEvent, _, _>(payload, |payload| async move {
            Ok::<Vec<AttachmentMessage>, cordis_plugin_sdk::CallbackError>(payload.attachments)
        })
        .await
        .expect("the attachment waterfall dispatches")
}

/// `TurnStart` 时机。
fn turn_start() -> AttachmentCollectPhase {
    AttachmentCollectPhase::TurnStart {
        turn_id: TurnId::from("turn-1"),
    }
}

/// `ContextAssembly` 时机。
fn context_assembly() -> AttachmentCollectPhase {
    AttachmentCollectPhase::ContextAssembly {
        context_window: 200_000,
        max_input: 180_000,
        max_output: 8_000,
    }
}

/// 结果里的邮箱附件。
fn mailboxes(attachments: &[AttachmentMessage]) -> Vec<&AttachmentMessage> {
    attachments
        .iter()
        .filter(|attachment| attachment.subtype == attachment_subtype::TEAMMATE_MAILBOX)
        .collect()
}

/// 结果里的存活状态附件。
fn heartbeats(attachments: &[AttachmentMessage]) -> Vec<&AttachmentMessage> {
    attachments
        .iter()
        .filter(|attachment| attachment.subtype == attachment_subtype::TEAMMATE_HEARTBEAT_STATUS)
        .collect()
}

#[tokio::test]
async fn the_turn_start_waterfall_injects_the_leader_mailbox_and_drains_it() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();
    let leader = SessionId::from(LEADER_SESSION);

    // 没有团队身份：不追加。
    assert!(
        mailboxes(&collect_attachments(&harness, OTHER_SESSION, turn_start()).await).is_empty(),
        "a session outside every team gets no mailbox attachment"
    );

    // 团队已建但邮箱为空：不追加。
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    assert!(
        mailboxes(&collect_attachments(&harness, LEADER_SESSION, turn_start()).await).is_empty(),
        "an empty mailbox yields nothing"
    );

    // 成员轮次结算会把一条 idle 汇报写进 leader 邮箱。
    harness.agent.script_status(VisibilityStatus::Idle);
    harness.agent.hold_waits();
    service
        .team
        .create_member(harness.member_request())
        .await
        .expect("the member is spawned");
    wait_until("the member round is waiting for its terminal state", || {
        harness.agent.in_flight_waits() == 1
    })
    .await;
    harness.agent.release_waits();
    wait_until("the settled round writes the leader report", || {
        harness
            .agent
            .requests_for(&leader)
            .iter()
            .any(|request| request.steer == Some(true))
    })
    .await;

    let injected = collect_attachments(&harness, LEADER_SESSION, turn_start()).await;
    let found = mailboxes(&injected);
    assert_eq!(found.len(), 1, "the leader mailbox yields one attachment");
    // 附件只保存渲染好的文本（表头、团队、收件人，再是每条消息一行）。
    let text = found[0]
        .content
        .as_str()
        .expect("the attachment carries the rendered mailbox text");
    assert!(text.contains(&format!("team: {TEAM}\n")), "{text}");
    assert!(text.contains("recipient: leader\n"), "{text}");
    assert!(
        text.contains("\n- from "),
        "the settled report is in the attachment: {text}"
    );

    // 游标在追加之后推进：同一批消息不会成为下一轮的新用户消息。
    assert!(
        mailboxes(&collect_attachments(&harness, LEADER_SESSION, turn_start()).await).is_empty(),
        "the injected messages were marked read"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn the_context_assembly_waterfall_injects_the_team_heartbeat() {
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();

    // 没有团队身份：不追问任何团队。
    assert!(
        heartbeats(&collect_attachments(&harness, OTHER_SESSION, context_assembly()).await)
            .is_empty(),
        "a session outside every team gets no heartbeat attachment"
    );

    // 团队已建但没有成员：报告为空，不追加。
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    assert!(
        heartbeats(&collect_attachments(&harness, LEADER_SESSION, context_assembly()).await)
            .is_empty(),
        "a team without members yields nothing"
    );

    // 派生一个成员并挂住它的轮次：存活巡检能看到一名在册成员。
    harness.agent.hold_waits();
    service
        .team
        .create_member(harness.member_request())
        .await
        .expect("the member is spawned");
    wait_until("the member round is waiting for its terminal state", || {
        harness.agent.in_flight_waits() == 1
    })
    .await;

    let injected = collect_attachments(&harness, LEADER_SESSION, context_assembly()).await;
    let found = heartbeats(&injected);
    assert_eq!(found.len(), 1, "the leader sees one heartbeat attachment");
    // 附件只保存渲染好的文本（表头、团队，再是每个成员一行）。
    let text = found[0]
        .content
        .as_str()
        .expect("the attachment carries the rendered heartbeat text");
    assert!(text.contains(&format!("team: {TEAM}\n")), "{text}");
    let reports: Vec<&str> = text.lines().filter(|line| line.starts_with("- ")).collect();
    assert_eq!(reports.len(), 1, "one report per roster member: {text}");
    assert!(reports[0].starts_with(&format!("- {MEMBER}:")), "{text}");

    harness.agent.release_waits();
    harness.dispose().await;
}

#[tokio::test]
async fn settling_a_member_round_wakes_the_idle_leader() {
    // 结算链路的最后一环：名册写 `idle`、写 idle 汇报之后，对**leader 会话**提交一次
    // `run_agent(steer = Some(true))`。协调器在建队时把 leader 的冻结选项交给生命周期层，leader
    // 会话由团队档案给出（裁决 96）——因此这里**不写任何归属指针**，唤醒仍然可达。
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();

    // 前提：leader 空闲（唤醒判定的第一条），成员轮次的终态等待被挂住。
    harness.agent.script_status(VisibilityStatus::Idle);
    harness.agent.hold_waits();
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    service
        .team
        .create_member(harness.member_request())
        .await
        .expect("the member is spawned");
    wait_until("the member round is waiting for its terminal state", || {
        harness.agent.in_flight_waits() == 1
    })
    .await;

    // 放行成员轮次：结算写档案与邮箱，随后唤醒空闲的 leader。
    harness.agent.release_waits();
    let leader_session = SessionId::from(LEADER_SESSION);
    wait_until("the settled round wakes the idle leader", || {
        harness
            .agent
            .requests_for(&leader_session)
            .iter()
            .any(|request| request.steer == Some(true))
    })
    .await;

    let leader_requests = harness.agent.requests_for(&leader_session);
    assert_eq!(
        leader_requests.len(),
        1,
        "one settled round produces exactly one leader wake-up"
    );
    assert_eq!(
        leader_requests[0].steer,
        Some(true),
        "the wake-up steers instead of queueing"
    );
    assert_eq!(
        leader_requests[0].agent_options.agent_id,
        agent_runtime_contracts::execution_and_scheduling::AgentId::from(LEADER_AGENT),
        "the wake-up reuses the leader's frozen instance identity"
    );
    // 成员自己的首轮提交仍在自己的会话上：两次受理分属两个会话，不是同一条被数了两遍。
    let member_requests = harness
        .agent
        .requests()
        .into_iter()
        .filter(|request| request.session_id != leader_session)
        .count();
    assert_eq!(
        member_requests, 1,
        "the member round is submitted on the member session"
    );

    harness.dispose().await;
}

/// 团队事件确实走完"发射 → 公开投影 → 事件总线"：会话级事件带 leader 会话，全局事件不带。
///
/// 断言的是端到端形状（帧里的 `type`、`session_id` 与 `properties`），而不是中间对象：映射漏登记、
/// 可见性写错、载荷塞了 wire 信封，都会让这里的断言失败。
#[tokio::test]
async fn team_events_reach_the_public_event_bus() {
    let mut harness = PluginHarness::new();
    harness.public_events = true;
    harness.mount().await.expect("the assembly succeeds");
    let bus = harness.bus();
    let mut events = bus.subscribe();
    let service = harness.service();

    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    service
        .team
        .create_member(harness.member_request())
        .await
        .expect("the member is spawned");

    // 成员受理之后先到的是 `running`；结算的 `idle` 可能紧跟着来，按类型筛掉。
    let running = loop {
        let event = tokio::time::timeout(WAIT_TIMEOUT, events.recv())
            .await
            .expect("a team event arrives")
            .expect("the bus is alive");
        if event.event_type == "team.member.status.changed" {
            break event;
        }
    };
    assert_eq!(running.session_id.as_deref(), Some(LEADER_SESSION));
    assert_eq!(running.payload["team_name"], TEAM);
    assert_eq!(running.payload["member_name"], MEMBER);
    assert_eq!(running.payload["member_status"], "running");
    assert!(
        running.payload["member_agent_id"].is_string(),
        "the member agent id is present in the payload"
    );
    assert!(
        running.payload.get("properties").is_none(),
        "the payload is the properties body, not the wire envelope"
    );

    service
        .team
        .send_message(SendMessageRequest {
            team_name: TEAM.to_owned(),
            recipient_name: MEMBER.to_owned(),
            message: "explore the tests".to_owned(),
            sender_name: None,
            caller: CallerContext {
                session_id: SessionId::from(LEADER_SESSION),
                agent_id: AgentId::from(LEADER_AGENT),
                agent_type: None,
            },
        })
        .await
        .expect("the message is delivered");

    let message = loop {
        let event = tokio::time::timeout(WAIT_TIMEOUT, events.recv())
            .await
            .expect("a team event arrives")
            .expect("the bus is alive");
        if event.event_type == "team.inbox.message" {
            break event;
        }
    };
    assert!(
        message.session_id.is_none(),
        "the inbox message is a process-level fact and carries no session"
    );
    assert_eq!(message.payload["team_name"], TEAM);
    assert_eq!(message.payload["recipient_name"], MEMBER);
    assert_eq!(message.payload["message_text"], "explore the tests");

    harness.dispose().await;
}

#[tokio::test]
async fn closing_a_session_reclaims_its_teams_and_leaves_other_sessions_alone() {
    // 三时机之一：会话销毁时收尾本会话登记的团队——终止成员、删除团队目录，并保持别的会话的
    // 团队原样。事件经真实 Cordis 上下文派发，验证的是"装配真的订阅了它"。
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();
    harness.agent.hold_waits();
    harness.agent.script_status(VisibilityStatus::Busy);
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    service
        .team
        .create_member(harness.member_request())
        .await
        .expect("the member is spawned");
    let detail = service
        .team
        .get_member_detail(TEAM, MEMBER)
        .await
        .expect("the member is on the roster");
    let member_session = SessionId::from(detail.member.member_agent_id.as_str());
    service
        .team
        .create_team(CreateTeamRequest {
            name: "other-team".to_owned(),
            description: None,
            session_id: SessionId::from(OTHER_SESSION),
            leader_agent_id: AgentId::from("other-lead"),
            teammate_mode: None,
        })
        .await
        .expect("a team of another session is created");

    let teams_root = harness.teams_root();
    assert!(teams_root.join(TEAM).join("team.json").exists());

    harness
        .context()
        .emit::<SessionClosedEvent>(session_envelope(
            LEADER_SESSION,
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::UserRequest,
            },
        ))
        .expect("the closed event is dispatched");

    wait_until("the closed session's team directory is removed", || {
        !teams_root.join(TEAM).exists()
    })
    .await;
    assert!(
        teams_root.join("other-team").join("team.json").exists(),
        "another session's team is not touched"
    );
    assert!(
        harness.agent.aborts().contains(&member_session),
        "the member run is aborted before the directory is removed"
    );
    assert!(
        harness.agent.disposes().contains(&member_session),
        "the member instance is disposed before the directory is removed"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn an_already_disposed_member_is_not_a_session_cleanup_failure() {
    // `agent-runtime` 也订阅 `SessionClosedEvent`：监听器顺序没有约定时，成员实例可能先被它释放。
    // 此时团队收尾的 `abort` 报 `Disposed` 是正常形状——不记 WARN，且名册/指针/任务照样收敛。
    let warnings = CapturedWarnings::new();
    let _guard = tracing::subscriber::set_default(warnings.clone());
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();
    harness.agent.hold_waits();
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    service
        .team
        .create_member(harness.member_request())
        .await
        .expect("the member is spawned");
    harness.agent.fail_abort(AgentError::Disposed);

    let teams_root = harness.teams_root();
    let stops_before = harness.task_jobs.stop_calls().len();
    harness
        .context()
        .emit::<SessionClosedEvent>(session_envelope(
            LEADER_SESSION,
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::UserRequest,
            },
        ))
        .expect("the closed event is dispatched");

    wait_until("the team directory is removed", || {
        !teams_root.join(TEAM).exists()
    })
    .await;
    assert!(
        !warnings.messages().iter().any(
            |message| message.contains("could not be terminated while its session was closing")
        ),
        "an already released instance is not reported as a failure"
    );
    assert!(
        harness.task_jobs.stop_calls().len() > stops_before,
        "the fallback convergence still requests the member task's terminal state"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn deleting_a_session_reclaims_its_teams() {
    // 第二个事件入口：删除完成后的 `session/next/deleted` 同样收尾该会话登记的团队。
    let mut harness = PluginHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();
    service
        .team
        .create_team(CreateTeamRequest {
            name: "deleted-team".to_owned(),
            description: None,
            session_id: SessionId::from(OTHER_SESSION),
            leader_agent_id: AgentId::from("other-lead"),
            teammate_mode: None,
        })
        .await
        .expect("the team is created");

    let teams_root = harness.teams_root();
    assert!(teams_root.join("deleted-team").join("team.json").exists());

    harness
        .context()
        .emit::<SessionDeletedEvent>(session_envelope(OTHER_SESSION, SessionDeletedPayload {}))
        .expect("the deleted event is dispatched");

    wait_until("the deleted session's team directory is removed", || {
        !teams_root.join("deleted-team").exists()
    })
    .await;

    harness.dispose().await;
}

#[tokio::test]
async fn an_old_orphan_team_is_reclaimed_when_the_plugin_mounts() {
    // 三时机之三：装配期扫描。装配时本进程还没有会话，因此不排除任何会话；保留期是唯一的时间
    // 边界——30 天前、无成员的团队被整目录删除，保留期内的团队保持原样。
    let mut harness = PluginHarness::new();
    let teams_root = harness.teams_root();
    let old = orphan_manifest("old-team", Utc::now() - ChronoDuration::days(30));
    write_manifest(&teams_root, "old-team", &old);
    let fresh = orphan_manifest("fresh-team", Utc::now());
    write_manifest(&teams_root, "fresh-team", &fresh);

    harness.mount().await.expect("the assembly succeeds");

    wait_until("the old orphan team is reclaimed at startup", || {
        !teams_root.join("old-team").exists()
    })
    .await;
    assert!(
        teams_root.join("fresh-team").join("team.json").exists(),
        "a team within the retention window is not reclaimed"
    );

    harness.dispose().await;
}

/// 一份不属于任何活跃会话的团队档案：无成员，只有名字与创建时间随入参变化。
fn orphan_manifest(team_name: &str, created_at: chrono::DateTime<Utc>) -> TeamManifest {
    TeamManifest {
        team_id: format!("team-id-{team_name}"),
        name: team_name.to_owned(),
        description: None,
        created_at,
        updated_at: created_at,
        leader_id: AgentId::from("dead-lead"),
        leader_session: Some(SessionId::from("dead-session")),
        allowed_paths: Vec::new(),
        hidden_terminal_pages: Vec::new(),
        revision: 0,
        members: Vec::new(),
    }
}

/// 在团队根目录下直接写一份档案（模拟上一次进程留下的团队目录）。
fn write_manifest(root: &std::path::Path, team_name: &str, manifest: &TeamManifest) {
    let directory = root.join(team_name);
    std::fs::create_dir_all(&directory).expect("the temporary directory accepts a team directory");
    let text = serde_json::to_string(manifest).expect("the manifest serialises");
    std::fs::write(directory.join("team.json"), text)
        .expect("the temporary directory accepts the manifest");
}
