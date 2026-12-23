//! 插件装配集成用例：真实 Cordis 运行时 + 真实插件，宿主服务换成内存替身。
//!
//! 覆盖：服务槽发布、四个团队工具的注册面与清理顺序、开关三形态（显式关闭 / 未配置 / 服务
//! 缺席）、必需依赖缺席的行为、成员编排经发布端口可用、附件注入与 leader 唤醒、团队事件到
//! 公开总线、会话销毁收尾、启动期孤儿回收，以及与 `subagent` 插件在同一目录共存（跨插件
//! 装配隔离）。
//!
//! 拆分备注（2026-12-16）：原合并套件的子代理用例（派发、进度、任务注册表接缝）随 `subagent`
//! 插件迁移；本文件保留全部团队用例并新增跨插件共存用例（dev-dependency 挂真实
//! `codeagent-plugin-subagent`）。
//!
//! 替身会话把数据根指向临时目录下的 `projects/`；团队档案与邮箱按生产口径落在临时目录下的
//! `teams/`。

mod support;

use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::{AgentError, VisibilityStatus};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_team_contracts::AgentTeamService;
use agent_team_contracts::team::{
    CreateMemberRequest, CreateTeamRequest, MemberStatus, SendMessageRequest, TeamManifest,
};
use chrono::{Duration as ChronoDuration, Utc};
use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_sdk_integration::plugin::public_events::{
    PublicEventAdapterConfig, PublicEventAdaptersPlugin,
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use codeagent_plugin_subagent::{GateSettings, SubagentConfig, SubagentPlugin};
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
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    Context, Event as _, FiberHandle, FiberState, PreparedPlugin, Runtime, Service,
    ServiceVisibility,
};
use core_contracts::{
    AgentId, CallContext, CancellationToken, ModelRef, RequestId, SessionId, SubjectId, ToolCallId,
    TraceId, TurnId,
};
use core_runtime_services::event_scopes::{
    EventScopesService, SessionVisibility, normalize_workspace,
};
use fs_contracts::FileSystemService;
use serde_json::{Value, json};
use storage_contracts::StorageService;
use subagent_contracts::CallerContext;
use task_jobs_contracts::services::TaskJobsService;
use tempfile::TempDir;
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolGateway, ToolName, ToolOutcome,
    ToolPreparation, ToolRuntimeService,
};

use codeagent_plugin_agent_team::{AgentTeamConfig, AgentTeamPlugin};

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
    /// 代理定义目录替身：跨插件用例里 `subagent` 插件的必需依赖。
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
    /// 真实任务注册表插件的代次句柄：与团队插件一起在用例结束时退役。
    task_jobs_fiber: Option<FiberHandle>,
    /// 临时目录：`Drop` 时清理。
    directory: TempDir,
    /// 宿主铸造的工具授权：注册范围与工具调用上下文都来自它。
    authority: Arc<ToolAuthority>,
    /// `StorageService` 的挂载形状：正常发布 / 只留空槽（"缺必需依赖"用例）。
    storage_mount: Mount,
    /// 团队开关的挂载形状（见 [`TeamFlag`]）。
    team_flag: TeamFlag,
    /// 是否同时挂载真实的 `subagent` 插件（跨插件共存用例）。
    subagent_plugin: bool,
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
            directory,
            authority: Arc::new(ToolAuthority::new()),
            storage_mount: Mount::Published,
            team_flag: TeamFlag::On,
            subagent_plugin: false,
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
        // 团队插件的八个必需服务（定义目录是跨插件用例里 subagent 插件的必需依赖，多挂无害）。
        let tool_runtime = tool_runtime_service(self.tools.clone());
        let agent_runtime: Arc<AgentRuntimeService> =
            Arc::new(agent_runtime_service(self.agent.clone()));
        let session: Arc<SessionService> = Arc::new(session_service(self.session.clone()));
        let catalog: Arc<subagent_management_contracts::SubagentCatalogService> =
            Arc::new(catalogue_service(self.catalog.clone()));
        let fs: Arc<FileSystemService> = Arc::new(FileSystemService::new(self.fs.clone()));
        let storage: Arc<StorageService> = storage_service(self.storage.clone());
        mount_service(&context, tool_runtime.clone()).await?;
        mount_service(&context, agent_runtime).await?;
        mount_service(&context, session).await?;
        mount_service(&context, catalog).await?;
        mount_service(&context, fs).await?;
        match self.storage_mount {
            Mount::Published => {
                mount_service(&context, storage).await?;
            }
            Mount::Empty => mount_empty::<StorageService>(&context).await?,
        }
        mount_service(&context, session_meta_service(self.meta.clone())).await?;
        // HTTP 服务器是必需依赖（五条 REST 的挂载点）：装配只取它的 `registrar_for`，不监听端口。
        mount_service(&context, http_service(&FakeHttpServer::new())).await?;
        // 可选服务。
        mount_service(&context, self.attachments.service()).await?;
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
                        events: Arc::new(|_event: task_jobs_contracts::JobEvent| {}),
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
        // 被测插件。团队档案与邮箱的落点由配置给出。
        let config = AgentTeamConfig {
            tool_authority: Arc::clone(&self.authority),
            teams_root: self.teams_root(),
        };
        let prepared = PreparedPlugin::prepare(AgentTeamPlugin, config)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
        // 跨插件共存用例：同一个 Cordis 目录再挂真实的 subagent 插件——它的必需服务
        // （工具运行时、代理运行、会话、定义目录、文件、HTTP、任务注册表）都已就位。
        if self.subagent_plugin {
            let subagent_config = SubagentConfig {
                tool_authority: Arc::clone(&self.authority),
                gates: GateSettings::from_pairs(&[]),
            };
            let prepared = PreparedPlugin::prepare(SubagentPlugin, subagent_config)
                .map_err(|error| io::Error::other(error.to_string()))?;
            context.spawn(prepared).await.map_err(io::Error::other)?;
        }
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
                .join("agent-team-public-events")
                .to_string_lossy(),
        )
        .map_err(io::Error::other)?;
        scopes
            .0
            .bind_session(LEADER_SESSION, &workspace, 1, SessionVisibility::Public)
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
    fn published(&self) -> Option<Arc<AgentTeamService>> {
        self.context
            .as_ref()
            .expect("the harness is mounted")
            .reflect()
            .get::<AgentTeamService>(ServiceVisibility::Published)
            .expect("the reflection lookup succeeds")
    }

    /// 发布后的服务槽；用例的常规入口。
    fn service(&self) -> Arc<AgentTeamService> {
        self.published().expect("the service slot is published")
    }

    /// 运行时根上下文：用例在它上面派发附件收集 waterfall 与会话销毁事件。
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

    /// 当前工具名（在册，按字母序）。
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
            allowed_paths: Vec::new(),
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

/// 经工具运行时调用一次工具，返回结构化载荷或拒绝。
async fn invoke_tool(harness: &PluginHarness, name: &str, arguments: Value) -> Value {
    let runtime = harness.tool_runtime();
    let prepared = runtime
        .prepare(
            ToolCall {
                call_id: ToolCallId::new("call-agent"),
                name: ToolName::new(name).expect("constant tool name"),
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
        panic!("the {name} call produces a value: {:?}", result.outcome());
    };
    tool_result
        .structured
        .as_ref()
        .expect("the produced payload is structured")
        .clone()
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
    service
        .team
        .create_team(harness.team_request())
        .await
        .expect("the team is created");
    assert_eq!(
        harness.tool_names(),
        vec![
            "TeamCreate".to_owned(),
            "TeamDelete".to_owned(),
            "TeamMessage".to_owned(),
            "Teammate".to_owned(),
        ],
        "exactly the four team tools are registered"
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
        "every team tool is unregistered"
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
    harness.storage_mount = Mount::Empty;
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

    // 拆分（2026-12-16）：关闭即不注册——四个团队工具整体缺席，没有「注册后拒绝」的形态。
    assert!(
        harness.tool_names().is_empty(),
        "no team tool is registered when the team feature is off: {:?}",
        harness.tool_names()
    );
    assert!(
        harness.tools.events().is_empty(),
        "the team tools are never registered"
    );
    // 服务槽仍然发布：REST 与端口不随工具关闭。
    assert!(
        harness.published().is_some(),
        "the team service slot is published regardless of the tool switch"
    );

    harness.dispose().await;
}

#[tokio::test]
async fn an_undefined_team_flag_keeps_the_team_tools_on() {
    // 宿主接了开关基础设施但没配 `team.enabled`：按开启处理（缺省 true），需要显式 false 才关闭。
    let mut harness = PluginHarness::new();
    harness.team_flag = TeamFlag::Undefined;
    harness.mount().await.expect("the assembly succeeds");

    assert_eq!(
        harness.tool_names(),
        vec![
            "TeamCreate".to_owned(),
            "TeamDelete".to_owned(),
            "TeamMessage".to_owned(),
            "Teammate".to_owned(),
        ],
        "an unconfigured team flag keeps the default-on team capability: {:?}",
        harness.tool_names()
    );

    harness.dispose().await;
}

#[tokio::test]
async fn an_absent_feature_flag_service_keeps_the_team_tools_on_and_warns() {
    // 开关服务缺席：按开启处理，并记一条固定 WARN。WARN 的正文也断言，免得"漏掉这条诊断"没人发现。
    let mut harness = PluginHarness::new();
    harness.team_flag = TeamFlag::Absent;
    let warnings = CapturedWarnings::new();
    let _guard = tracing::subscriber::set_default(warnings.clone());
    harness.mount().await.expect("the assembly succeeds");

    assert_eq!(
        harness.tool_names(),
        vec![
            "TeamCreate".to_owned(),
            "TeamDelete".to_owned(),
            "TeamMessage".to_owned(),
            "Teammate".to_owned(),
        ],
        "a host without a feature flag service keeps the default-on team capability: {:?}",
        harness.tool_names()
    );
    assert!(
        warnings.messages().iter().any(|message| message.contains(
            "the feature flag service is absent; the team tools are registered as if the feature were on"
        )),
        "the absent switch service is reported: {:?}",
        warnings.messages()
    );

    drop(_guard);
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
        agent_team_contracts::team::MemberOperationStatus::Terminated,
        "the member leaves the roster"
    );
    wait_until("the terminated round stops waiting", || {
        harness.agent.in_flight_waits() == 0
    })
    .await;

    harness.dispose().await;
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

#[tokio::test]
async fn both_plugins_coexist_dispatch_and_team_spawn_side_by_side() {
    // 拆分（2026-12-16）的装配隔离反向断言：同一个 Cordis 目录挂真实 `subagent` 与
    // `agent_team` 两个插件——六个工具齐备，Agent 派发与团队成员派生互不干扰。
    let mut harness = PluginHarness::new();
    harness.subagent_plugin = true;
    harness.mount().await.expect("the assembly succeeds");
    let service = harness.service();
    harness.agent.script_completed("the review is done");

    assert_eq!(
        harness.tool_names(),
        vec![
            "Agent".to_owned(),
            "SendMessage".to_owned(),
            "TeamCreate".to_owned(),
            "TeamDelete".to_owned(),
            "TeamMessage".to_owned(),
            "Teammate".to_owned(),
        ],
        "both plugins register their own tools in one assembly"
    );

    // 子代理派发照常工作。
    let dispatch = invoke_tool(
        &harness,
        "Agent",
        json!({ "description": "review", "prompt": "say hi" }),
    )
    .await;
    assert_eq!(dispatch["form"], "sync", "{dispatch}");

    // 团队派生照常工作：建队 + 成员，两者在同一目录上并存。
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
    let detail = service
        .team
        .get_member_detail(TEAM, MEMBER)
        .await
        .expect("the member is on the roster");
    assert_eq!(detail.member.name, MEMBER);

    harness.agent.release_waits();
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
            allowed_paths: Vec::new(),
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
                parent_session_id: None,
                parent_type: None,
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
                parent_session_id: None,
                parent_type: None,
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
            allowed_paths: Vec::new(),
        })
        .await
        .expect("the team is created");

    let teams_root = harness.teams_root();
    assert!(teams_root.join("deleted-team").join("team.json").exists());

    harness
        .context()
        .emit::<SessionDeletedEvent>(session_envelope(
            OTHER_SESSION,
            SessionDeletedPayload {
                parent_session_id: None,
                parent_type: None,
            },
        ))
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
        teammate_default_model: None,
        teammate_backend: agent_team_contracts::team::TeamBackend::InProcess,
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
