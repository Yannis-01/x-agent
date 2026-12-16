//! `agent_coordination` 的 Cordis 适配器。
//!
//! 适配层只声明上游依赖与生命周期；子代理派发、门控、团队编排、工具注册都在业务模块里。
//! Service 名不是插件身份：逻辑插件身份见 [`crate::DESCRIPTOR`]。
//!
//! # 装配顺序
//!
//! [`apply`](Plugin::apply) 固定按下列顺序执行，任何一步失败都不留下"半个装配"：
//!
//! 1. **取上游 `Arc`**：九个必需服务全部解析成功才开始（缺席即失败），可选服务缺席按能力降级。
//! 2. **造一次代次取消令牌**：团队档案层、消息箱层、成员台账、在途 activation 表与关闭协调器共用它；
//!    代次退出时 `cancel` 它，在途成员轮次与后台监控随之收场。
//! 2.1 **装配进度上报表**：`SubagentProgress` 持有"子会话 → 任务句柄"的表，并在本代次挂两个全局
//!    监听器（工具调用完成、轮次结束），按轮把进度写进任务登记簿。监听器登记失败只记 WARN：
//!    进度是旁路能力，缺了它后台与继承型照样可派发。
//! 3. **子代理各层 + 执行形态 + 任务运行时端口**：定义、门控、派发、三种执行形态、派发台账与
//!    后台监控台账；任务注册表是必需依赖，端口直接映射到真实登记簿。
//! 4. **团队六层 + 协调器**：档案、邮箱、身份、位置、生命周期、关闭协调器与孤儿回收器按端口
//!    组装；同一代次的静态段求值与协调器共享一份名册缓存。
//! 4.1 **订阅会话销毁**：`SessionClosedEvent` / `SessionDeletedEvent` 到达时收尾该会话登记的团队
//!    （终止成员、删团队目录、清缓存）。监听器注册失败只记 WARN：会话销毁本身不能因为团队收尾
//!    装不上而失败。
//! 5. **发布服务槽**：`context.provide(AgentCoordinationService { subagent, team })`。
//! 6. **注册四个工具**：`Agent` 恒注册；`TeamCreate`/`TeamDelete`/`SendMessage` 只在团队特性
//!    开关打开时注册。`SendMessage` 同时服务团队邮箱与既有子代理：给了团队名走邮箱，省略团队名
//!    按子代理的标识或注册名投递（运行中排队、已收场开新一轮）。开关的取值口径是"只有显式关闭
//!    才算关闭"：未配置（含开关服务缺席）按打开处理，开关服务缺席时另记一条 WARN。团队特性关闭时
//!    `Agent` 的团队分支固定拒绝（`feature_disabled`），不会走到建队/派生。四个回执留着给清理用。
//! 7. **注册静态段与序列化器**：上下文附件服务在位时登记团队名册静态段与三个序列化器（名册、
//!    邮箱、存活状态）。序列化器重复登记按幂等处理，第二代的 `apply` 不会因此失败。
//! 8. **注册两个动态 Mapper**：附件服务在位时把邮箱（`TurnStart`）与存活状态（`ContextAssembly`）
//!    挂到 `context/attachments` waterfall 上；失败只降级。
//! 9. **注册七条 REST**：五条团队 + 两条子代理恢复（见 [`crate::http`]）；路由按代次生效，代次
//!    退役即不可达，因此不需要额外的注销回执。
//! 10. **登记一个有序 defer**：注销工具 → 排空注册 → 取消并 join 成员轮次与后台监控 → 注销静态段 →
//!    清缓存。
//! 11. **装配期全量回收孤儿团队**：`apply` 时本进程还没有会话，因此用 `sweep_all`（不排除任何
//!    会话）扫一次团队根目录，删除"可解析 + 无活跃成员 + 超过保留期"的团队。回收放在代次拥有的
//!    任务里执行，代次退役会取消它，不阻塞装配；失败只记 WARN。
//!
//! # 为什么取 `Arc` 而不是 `ServiceRef`
//!
//! 这些句柄要交给**长期存活**的层（执行器、协调器、台账、以及代次退出时才会跑到的清理闭包），
//! 它们的生命周期比一次调用长得多；`ServiceRef` 的租约按调用边界设计，装进层里会一直占着
//! provider 的资源，直到整代退出。宿主在 `apply` 里取一次 `Arc`，等价于"这一代钉住这份服务
//! 实例"，与本插件不支持 `apply` 后热重载的事实一致。
//!
//! # 不做的事
//!
//! - **不接审批桥接与成员模式切换**：`PendingPermissionAsksService`、
//!   `SessionPermissionModeSwitchService`、`SessionPermissionModeQueryService` 仍在
//!   [`inject`](Plugin::inject) 里声明（装配期解析一次以暴露缺席事实），但本代次没有消费者；
//!   审批桥接与成员模式切换随各自的工具/编排任务接线。

use std::io;
use std::sync::{Arc, Mutex};

use agent_coordination_contracts::ports::TaskRuntimePort;
use agent_coordination_contracts::subagent::{Subagent, SubagentMetadataStore};
use agent_coordination_contracts::team::AgentTeam;
use agent_coordination_contracts::{
    AgentCoordinationService, DisabledWorkspace, SubagentMetadataService, SubagentWorkspacePort,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use configuration_and_feature_flags_contracts::FeatureFlagSdk;
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionDeletedEvent, SessionMetaService, SessionService,
    SessionWorktreeService,
};
use context_management_contracts::session::session::{SessionClosedPayload, SessionDeletedPayload};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{
    CallbackError, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service,
};
use core_runtime_services::http_server::HttpServerService;
use core_runtime_services::lifecycle::LaunchContextService;
use core_runtime_services::public_events::PublicEventMappingService;
use fs_contracts::FileSystemService;
use model_selection_contracts::services::ModelSelector;
use permission_contracts::{
    PendingPermissionAsksService, QuerySessionPermissionMode, SessionPermissionModeQueryService,
    SessionPermissionModeSwitchService,
};
use storage_contracts::StorageService;
use subagent_management_contracts::SubagentCatalogService;
use task_jobs_contracts::services::TaskJobsService;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolDefinition, ToolRegistration, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolRuntimeService, ToolSourceId,
};

use crate::http::{self, HttpServices};
use crate::ports::TaskJobsRuntime;
use crate::ports::session_worktree::SessionWorktreeWorkspace;
use crate::subagent::definition::DefinitionLayer;
use crate::subagent::dispatch::gate::DispatchGate;
use crate::subagent::result::ledger::LedgerStoreLayer;
use crate::subagent::{
    Activations, BackgroundExecution, DeliverTracking, DispatchLayer, ForkExecution,
    MetadataStoreLayer, RecoveryLayer, ResultLayer, SubagentCoordinator, SubagentPorts,
    SubagentProgress, SubagentResults, SyncExecution,
};
use crate::team::{
    ArchiveLayer, CoordinatorTeamContext, HostEnvironment, IdentityLayer, LifecycleLayer, Mailbox,
    MailboxLayer, MapperServices, MemberLedger, OrphanSweeper, ProbingLocation,
    ShutdownCoordinator, StaticProbe, TeamArchive, TeamContextCache, TeamContextSource,
    TeamCoordinator, TeamEventSink, TeamPaths, TeamPorts, current_os,
};
use crate::tools::{agent_tool, message_tool, team_tools, tool_source_id};

/// 团队特性开关的键：`false` 时不注册三个团队工具（`Agent` 的团队分支随之不可达）。
const TEAM_FEATURE: &str = "team.enabled";

/// 孤儿团队保留期（天）；`0` 表示不看创建时间。
///
/// 装配契约（[`crate::AgentCoordinationConfig`]）当前没有这个字段，因此取一个保守的默认值：
/// 回收只在宿主显式调用时发生，而"太新"的目录宁可留着。保留期的来历见
/// [`OrphanSweeper::new`](crate::team::OrphanSweeper::new) 的文档。
const ORPHAN_RETENTION_DAYS: u64 = 7;

/// 代次清理的标签：每一代只登记这一个 defer。
const DEFER_LABEL: &str = "agent-coordination";

/// 协同插件本体。
pub struct AgentCoordinationPlugin;

impl Plugin for AgentCoordinationPlugin {
    type Config = crate::AgentCoordinationConfig;
    type Input = crate::AgentCoordinationConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    /// 配置校验即准备：团队目录必须是绝对路径，门控阈值必须非零。
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.validate()?;
        Ok(config)
    }

    /// 上游依赖声明。
    ///
    /// 九个必需服务构成协同层的工作面：工具注册与执行、代理运行、会话与元数据、代理定义
    /// 目录、文件与存储承载、HTTP 服务器（七条 REST 的挂载点），以及任务注册表（后台任务的
    /// 登记与结算）。会话服务同时是继承型 fork 的分叉入口（`fork_session`）。其余是可选能力：
    /// 附件（leader 注入与邮箱排空）、会话权限模式（成员模式切换与查询）、审批（高危操作）、
    /// 特性开关（团队开关）、选模服务（定义里的角色别名解析）、会话 worktree（请求隔离时的
    /// 副本建立与收尾）。可选服务缺席时对应能力降级或关闭，不阻塞装配：选模服务缺席时只有
    /// 声明了角色别名的派发被拒绝
    /// （[`agent_coordination_contracts::AgentCoordinationError::ModelAliasUnresolved`]）；
    /// worktree 服务缺席时只有请求隔离的派发被拒绝。
    ///
    /// 任务注册表没有降级形态：宿主没有发布 `TaskJobsService` 时本代次停在 `Pending`、不进入
    /// `apply`，而不是装出一个"看起来能派发、其实不登记"的半成品。
    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<AgentRuntimeService>()
            .require::<SessionService>()
            .require::<SessionMetaService>()
            .require::<SubagentCatalogService>()
            .require::<FileSystemService>()
            .require::<StorageService>()
            .require::<HttpServerService>()
            .require::<TaskJobsService>()
            .optional::<ContextAttachmentsService>()
            .optional::<SessionPermissionModeSwitchService>()
            .optional::<SessionPermissionModeQueryService>()
            .optional::<PendingPermissionAsksService>()
            .optional::<FeatureFlagSdk>()
            // 传输适配器在场时登记 5 条团队事件的公开投影；缺席时团队能力照常可用。
            .optional::<PublicEventMappingService>()
            .optional::<ModelSelector>()
            .optional::<SessionWorktreeService>()
            .optional::<LaunchContextService>()
    }

    /// 装配：发布服务槽、注册四个工具、团队名册静态段与七条 REST，并登记一个有序 defer。
    ///
    /// 顺序与失败语义见模块文档。必需的九个服务缺席时返回 [`io::Error`] 且**不**发布任何东西；
    /// 已经注册到工具运行时上的回执会在返回错误之前注销，避免外部注册表留下无主的工具。
    ///
    /// 缺失的必需依赖通常到不了这里：依赖门禁会把代次停在 `Pending`，只有"槽已预留、读取失败"
    /// 这类装配期才暴露的缺口才会让本函数返回错误。
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), io::Error> {
        // 1. 必需服务：任何一个缺席都直接失败，不进入下面的半装配路径。
        let tool_runtime = required::<ToolRuntimeService>(&context)?;
        let agent_runtime = required::<AgentRuntimeService>(&context)?;
        let session = required::<SessionService>(&context)?;
        let session_meta = required::<SessionMetaService>(&context)?;
        let catalog = required::<SubagentCatalogService>(&context)?;
        let fs = required::<FileSystemService>(&context)?;
        let storage = required::<StorageService>(&context)?;
        // 任务注册表：没有降级形态——后台任务必须真的被登记，缺它就不装配。
        let task_jobs = required::<TaskJobsService>(&context)?;
        // 可选服务：缺席即降级（附件静态段、团队工具开关）。
        let attachments = optional::<ContextAttachmentsService>(&context);
        // 模式查询已接入子代理派发：定义未声明权限模式时继承调用方会话当前模式。
        // 其余两个服务仍只做装配期探测（见模块文档"不做的事"）。
        let _permission_switch = optional::<SessionPermissionModeSwitchService>(&context);
        let permission_query: Option<Arc<SessionPermissionModeQueryService>> =
            optional::<SessionPermissionModeQueryService>(&context);
        let _pending_asks = optional::<PendingPermissionAsksService>(&context);
        let feature_flags = optional::<FeatureFlagSdk>(&context);
        // 选模服务只在定义里出现角色别名时消费；缺席时别名按不可解析失败。
        let model_selection = optional::<ModelSelector>(&context);
        // 会话的 worktree 服务：在位时请求隔离的子代理真的在临时工作副本里运行；缺席时派发在
        // 任何会话动作之前按不可用拒绝，而不是静默退回共享工作目录。
        let session_worktree = optional::<SessionWorktreeService>(&context);

        // 2. 一次代次的取消令牌：团队三层、成员台账、在途 activation 表与关闭协调器共用。
        let signal = core_contracts::CancellationToken::new();
        // 2.1 团队事件的唯一发射出口：三条路径共用同一个事件序号计数器（见 `team::events`）。
        let events = TeamEventSink::new(&context);
        // 2.2 公开投影：传输适配器在场时先登记 5 条团队事件映射，再进入任何可能发事件的路径。
        //     适配器缺席时跳过——协调能力本身不依赖事件，与运行时、会话控制器的口径一致。
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            public_events::register(&context, &registry)?;
        }

        // 准入监听：本层实例的身份由本插件守护，Runtime 只做默认合并。
        //
        // 只注册一次：同一条准入 waterfall 上挂两个监听会让同一次输入被校验两遍。
        crate::admission::register(&context)?;

        // 3. 子代理各层实现 + 执行形态 + 任务运行时端口。
        //
        // 注册表是必需依赖，端口直接映射到真实登记簿（后台能力恒打开）：后台子代理、继承型
        // fork 与团队成员轮次都登记真实任务。
        let task_runtime: Arc<dyn TaskRuntimePort> =
            Arc::new(TaskJobsRuntime::new(task_jobs.registry().clone()));
        // 子代理进度上报：观察子会话的轮次与工具调用事件，按轮把这些事实翻译成任务登记簿的进度。
        // 监听器登记失败只记一条 WARN：进度是旁路能力，不能因此让整代装配失败。
        let progress = Arc::new(SubagentProgress::new(task_runtime.clone()));
        if crate::subagent::execution::task::progress::register(&context, Arc::clone(&progress))
            .is_err()
        {
            tracing::warn!(
                target: crate::LOG_TARGET,"the subagent progress listeners could not be registered");
        }
        // 隔离工作副本端口：有会话 worktree 服务就真的建副本，否则用不可用桩——请求隔离的派发
        // 因此在任何会话动作之前被拒绝，未请求隔离的派发不受影响。
        let workspace: Arc<dyn SubagentWorkspacePort> = match session_worktree {
            Some(service) => Arc::new(SessionWorktreeWorkspace::new(service)),
            None => Arc::new(DisabledWorkspace),
        };
        let gates = config.gates;
        let gate = Arc::new(DispatchGate::new(gates));
        let dispatch = DispatchLayer::new(gate.clone(), gates, task_runtime.is_available());
        // 跨重启派发台账：每个子代理一个文件，落在**父会话自己的会话目录**下、与子代理元数据和
        // 转录同一个 `subagents/` 目录（`agent-<id>.ledger.json`）。父会话的数据目录由会话服务
        // 回答（`SessionApi::get_session_data_dir`），本层只做路径运算之外的落盘；记录在终态写盘后
        // 从内存删除，读取时按需回读。
        let ledger_store = Arc::new(LedgerStoreLayer::new(
            fs.clone(),
            session.clone(),
            signal.clone(),
        ));
        // 元数据存储一份：三种执行形态在建出子会话之后、提交运行之前把派发元数据落到父会话的
        // `subagents/` 目录；结果层在子代理收场时读回同一份文件补终态。父会话的数据目录由会话
        // 服务回答（`SessionApi::get_session_data_dir`），本层只做路径运算之外的落盘。
        let metadata_store: Arc<dyn SubagentMetadataStore> = Arc::new(MetadataStoreLayer::new(
            fs.clone(),
            session.clone(),
            signal.clone(),
        ));
        // 结果层一份：三种执行形态在 `run_agent` 返回后都要把 submission 标识写回同一份台账，
        // 协调器与恢复层读的也是它；终态回写也走它手里的同一份元数据存储，终态落盘走 ledger。
        let results: Arc<dyn SubagentResults> = Arc::new(ResultLayer::with_ledger(
            gate.clone(),
            ledger_store.clone(),
            metadata_store.clone(),
        ));
        // 在途 activation 表一份：受理后的后台/继承型运行由它等终态并结算；代次退出时在 defer 里
        // 取消并 join 它的监控任务。进度上报表与隔离工作副本端口也交给它：监控任务收场时删除
        // 这次运行的表项，并按有无未提交变更收尾工作副本。
        let activations = Arc::new(Activations::new(signal.clone()));
        let subagent: Arc<dyn Subagent> = Arc::new(SubagentCoordinator::new(SubagentPorts {
            definition: Arc::new(DefinitionLayer::new(
                catalog.as_ref().clone(),
                model_selection,
            )),
            dispatch: Arc::new(dispatch),
            sync: Arc::new(SyncExecution::new(
                agent_runtime.clone(),
                session.clone(),
                task_runtime.clone(),
                results.clone(),
                Arc::clone(&progress),
                metadata_store.clone(),
                Arc::clone(&workspace),
            )),
            background: Arc::new(BackgroundExecution::new(
                agent_runtime.clone(),
                session.clone(),
                task_runtime.clone(),
                results.clone(),
                activations.clone(),
                Arc::clone(&progress),
                metadata_store.clone(),
                Arc::clone(&workspace),
            )),
            // 继承型 fork：分叉父会话、写台账与元数据、登记任务。
            inherited: Arc::new(ForkExecution::tracked(
                agent_runtime.clone(),
                session.clone(),
                task_runtime.clone(),
                results.clone(),
                activations.clone(),
                Arc::clone(&progress),
                metadata_store.clone(),
                Arc::clone(&workspace),
            )),
            // 静默 fork：同一个分叉骨架，但不写 meta、不登记任务、不写派发台账。
            silent_fork: Arc::new(ForkExecution::silent(
                agent_runtime.clone(),
                session.clone(),
                results.clone(),
                activations.clone(),
                Arc::clone(&workspace),
            )),
            results,
            recovery: Arc::new(RecoveryLayer::with_ledger(
                gate,
                ledger_store,
                agent_runtime.clone(),
                session.clone(),
                metadata_store.clone(),
                // 唤醒轮次的跟踪端口包：与后台执行形态共用同一份在途 activation 表、任务端口、
                // 进度上报表与工作副本端口——投递与续命因此走和首轮派发同一条登记、跟踪、
                // 结算链路。
                Some(DeliverTracking {
                    activations: activations.clone(),
                    task_runtime: task_runtime.clone(),
                    progress: progress.clone(),
                    workspace: workspace.clone(),
                }),
            )),
            task_runtime: task_runtime.clone(),
            runtime: agent_runtime.clone(),
            parent_permission_mode: permission_query
                .map(|service| service as Arc<dyn QuerySessionPermissionMode>),
        }));

        // 4. 团队六层 + 协调器。台账只有一份：生命周期层派生轮次，关闭协调器取消轮次。
        let paths = TeamPaths::new(config.teams_root.clone());
        // 运行位置探测快照：启动期取一次，运行期不再重读，同一会话的两次派生因此不会落到不同
        // 后端。成员宿主尚未接通（见 `20-split-pane-backend.md` S2），`host_configured` 固定
        // `false`：`auto` 落进程内并记下降级原因，显式分屏按“这一版只支持进程内”拒绝。
        let environment = HostEnvironment {
            interactive: core_runtime_services::launch_mode(&context).is_interactive(),
            inside_tmux: crate::env_access::ENVIRONMENT.var("TMUX").is_ok(),
            // tmux 可执行文件探测要等成员宿主接通后与启动器一并接线；现在探测它没有消费方。
            tmux_available: false,
            inside_iterm2: crate::env_access::ENVIRONMENT
                .var("TERM_PROGRAM")
                .map(|program| program.eq_ignore_ascii_case("iTerm.app"))
                .unwrap_or(false),
            os: current_os(),
        };
        let location: Arc<dyn crate::team::LocationAdapter> = Arc::new(ProbingLocation::hostless(
            Arc::new(StaticProbe(environment)),
        ));
        let archive: Arc<dyn TeamArchive> =
            Arc::new(ArchiveLayer::new(fs.clone(), paths.clone(), signal.clone()));
        let mailbox: Arc<dyn Mailbox> = Arc::new(MailboxLayer::new(
            storage,
            fs,
            session_meta.clone(),
            paths.clone(),
            signal.clone(),
        ));
        let identity = Arc::new(IdentityLayer::new(session_meta, archive.clone()));
        // 邮箱 Mapper 的依赖：它在代次内一直持有这个端口的克隆（协调器也要用）。
        let mapper_mailbox: Arc<dyn Mailbox> = mailbox.clone();
        let ledger = Arc::new(Mutex::new(MemberLedger::new(
            signal.clone(),
            task_runtime.clone(),
        )));
        let lifecycle = LifecycleLayer::new(
            agent_runtime.clone(),
            session.clone(),
            archive.clone(),
            mailbox.clone(),
            identity.clone(),
            ledger.clone(),
            task_runtime.clone(),
            events.clone(),
        );
        let shutdown = Arc::new(ShutdownCoordinator::new(
            agent_runtime.clone(),
            session,
            archive.clone(),
            mailbox.clone(),
            identity.clone(),
            ledger.clone(),
            task_runtime,
            signal.clone(),
            events.clone(),
        ));
        let sweeper = Arc::new(OrphanSweeper::new(
            archive.clone(),
            paths.clone(),
            agent_runtime.clone(),
            ORPHAN_RETENTION_DAYS,
        ));
        // 名册快照缓存：求值端口写、静态段读，两边必须是同一份。
        let cache = Arc::new(TeamContextCache::new());
        let team_context = Arc::new(CoordinatorTeamContext::new(
            archive.clone(),
            agent_runtime.clone(),
            cache.clone(),
        ));
        // 投递路由要从档案反查 leader 身份来铸造 `CallerContext`，因此档案句柄留一份给 HTTP 层。
        let http_archive = Arc::clone(&archive);
        let team = Arc::new(TeamCoordinator::with_cache(
            TeamPorts {
                archive,
                mailbox,
                identity,
                location,
                lifecycle: Arc::new(lifecycle.clone()),
                shutdown,
                sweeper,
                events,
                attachments: attachments.clone(),
                team_context: team_context.clone(),
                runtime: agent_runtime,
                paths,
            },
            cache.clone(),
        ));
        let team_port: Arc<dyn AgentTeam> = Arc::<TeamCoordinator>::clone(&team);
        // 存活状态 Mapper 要看的是同一份团队端口（同一个协调器实例）。
        let mapper_team: Arc<dyn AgentTeam> = Arc::clone(&team_port);
        // HTTP 层还要一份团队端口：工具定义会拿走 `team_port` 的最后一份，路由需要自己的克隆。
        let http_team = Arc::clone(&team_port);

        // 4.1 会话销毁清理：本会话登记的团队由这两个事件收尾（三时机里的第一时机）。注册失败只
        //     记 WARN：团队收尾是旁路能力，不能让会话关闭本身失败。
        if register_session_cleanup(&context, Arc::clone(&team)).is_err() {
            tracing::warn!("the team session cleanup listeners could not be registered");
        }

        // 5. 发布服务槽：此后本代次对外可见。
        context
            .provide(Arc::new(AgentCoordinationService {
                subagent: subagent.clone(),
                team: team_port.clone(),
            }))
            .map_err(|_| {
                io::Error::other("the agent coordination service could not be published")
            })?;
        // 元数据存储单独发布：只读消费方（`session.children`）不需要派发与团队能力。
        context
            .provide(Arc::new(SubagentMetadataService {
                metadata_store: metadata_store.clone(),
            }))
            .map_err(|_| {
                io::Error::other("the subagent metadata service could not be published")
            })?;

        // 6. 注册四个工具。团队特性关闭时只注册 `Agent`，并且它的团队分支固定拒绝
        //    `feature_disabled`（见 tools::agent_tool::definition 的 `team_enabled` 入参）。
        let team_on = team_enabled(feature_flags.as_deref());
        let scope = config.tool_authority.root_scope();
        let source = tool_source_id()
            .map_err(|_| io::Error::other("the coordination tool source is invalid"))?;
        let mut registrations: Vec<ToolRegistration> = Vec::new();
        let agent = agent_tool::definition(subagent.clone(), team_port.clone(), team_on)
            .map_err(|_| io::Error::other("the Agent tool definition is invalid"))?;
        register_tool(&tool_runtime, &scope, &source, agent, &mut registrations)?;
        if team_on {
            let team_tools = [
                team_tools::create_definition(team_port.clone()),
                team_tools::delete_definition(team_port.clone()),
                // 投递工具同时服务团队邮箱与既有子代理：两条路径都在定义内分流。
                message_tool::send_message_definition(team_port, subagent.clone()),
            ];
            for definition in team_tools {
                let definition = match definition {
                    Ok(definition) => definition,
                    Err(_) => {
                        retire_tools(&tool_runtime, &registrations).await;
                        return Err(io::Error::other("a team tool definition is invalid"));
                    }
                };
                if let Err(error) = register_tool(
                    &tool_runtime,
                    &scope,
                    &source,
                    definition,
                    &mut registrations,
                ) {
                    retire_tools(&tool_runtime, &registrations).await;
                    return Err(error);
                }
            }
        }

        // 7. 静态段与三个序列化器：附件服务在位才注册；失败只降级（见模块文档），不让整代
        //    装配失败。序列化器的"已注册"按幂等处理，第二代不会因此拿不到静态段。
        let section = match &attachments {
            Some(service) => {
                let source: Arc<dyn TeamContextSource> = team_context;
                match crate::team::attachments::register(service, source) {
                    Ok(handle) => Some(handle),
                    Err(error) => {
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            code = error.code(),
                            "the team context attachment section could not be registered"
                        );
                        None
                    }
                }
            }
            None => {
                // 设计 §7.5：服务缺席时整块跳过，只留一条 WARN。
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    "the context attachments service is absent; the team attachments are skipped"
                );
                None
            }
        };

        // 8. 两个动态 Mapper：与静态段同一个"附件服务在位"前提。失败只降级——收集本身是尽力
        //    而为的输入，缺了它本轮仍然可以继续。
        if attachments.is_some() {
            let services = MapperServices {
                mailbox: mapper_mailbox,
                team: mapper_team,
            };
            if crate::team::attachments::register_mappers(&context, services).is_err() {
                tracing::warn!(
                    target: crate::LOG_TARGET,"the team attachment mappers could not be registered");
            }
        }

        // 9. 七条 REST：挂在 HTTP 服务器的本次代次上，代次退役即不可达（不需要注销回执）。
        //    失败时按工具注册的同一方式回滚：外部注册表与静态段都不能留下"半个装配"。
        if let Err(error) = http::register(
            &context,
            &HttpServices {
                team: http_team,
                subagent: subagent.clone(),
                archive: http_archive,
            },
        ) {
            retire_tools(&tool_runtime, &registrations).await;
            if let (Some(service), Some(handle)) = (&attachments, section.clone()) {
                crate::team::attachments::unregister(service, handle);
            }
            return Err(error);
        }

        // 10. 一个有序 defer。各步彼此隔离：一步失败只记日志，后续步骤照常执行完。
        let cleanup_runtime = tool_runtime.clone();
        let cleanup_registrations = registrations.clone();
        let cleanup_attachments = attachments.clone();
        let cleanup_section = section.clone();
        let cleanup_lifecycle = lifecycle;
        let cleanup_ledger = ledger;
        let cleanup_background = activations;
        let cleanup_signal = signal;
        let cleanup_cache = cache;
        let deferred = context.defer(DEFER_LABEL, move || async move {
            // (a) 注销四个工具：先撤注册面，新的调用不再被受理。
            for registration in &cleanup_registrations {
                if cleanup_runtime.unregister(registration).is_err() {
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        "a coordination tool registration could not be withdrawn on dispose"
                    );
                }
            }
            // (b) 排空各自的在途调用：注销只撤注册面，不等待已经受理的调用。
            for registration in &cleanup_registrations {
                if cleanup_runtime
                    .drain_registration(registration)
                    .await
                    .is_err()
                {
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        "a coordination tool registration could not be drained on dispose"
                    );
                }
            }
            // (c) 代次令牌 → 成员台账 / 在途 activation 表 → 各自 drain：取消在途成员轮次与后台监控，
            //     并 join 它们。
            //
            // 这里的 `drain_rounds` 是代次退出的唯一调用点（它关闭共享台账）；成员终止走的是
            // `ShutdownCoordinator::terminate → cancel_member`，不经过这里。join **没有超时**：
            // 已经受理的同步工具调用可能仍在跑，代次退出必须等它们真的结束。
            cleanup_signal.cancel();
            {
                let ledger = crate::team::lock(&cleanup_ledger);
                ledger.cancel_all();
            }
            cleanup_lifecycle.drain_rounds().await;
            // 在途 activation 表与成员台账同一位置、同一套写法：先取消（在途等待各自丢弃），再 join
            // 全部监控任务。它不取消代次令牌——那是上面这一步的职责。
            cleanup_background.cancel_all();
            cleanup_background.drain().await;
            // (d) 注销静态段：此后不再有新请求求值本段。
            if let (Some(service), Some(handle)) = (&cleanup_attachments, cleanup_section) {
                crate::team::attachments::unregister(service, handle);
            }
            // (e) 清空名册快照：下一代不能读到上一代的名册。
            cleanup_cache.clear_all();
            // 各步都已自行吞掉失败并记日志；整段以 `Ok` 收场，避免框架把"部分清理失败"升级为
            // 一次代次退出失败（那会掩盖已经完成的清理事实）。
            Ok::<(), io::Error>(())
        });
        if deferred.is_err() {
            retire_tools(&tool_runtime, &registrations).await;
            if let (Some(service), Some(handle)) = (&attachments, section) {
                crate::team::attachments::unregister(service, handle);
            }
            return Err(io::Error::other(
                "the agent coordination cleanup could not be registered",
            ));
        }

        // 11. 启动期孤儿回收（三时机里的"下次启动"）：本进程还没有会话，因此不排除任何会话。
        //     回收跑在代次拥有的任务里：代次退役会取消它，装配本身不等一次目录扫描。
        let sweep_team = Arc::clone(&team);
        let sweep = context.spawn_task(async move {
            match sweep_team.sweep_orphans_as().await {
                Ok(deleted) if !deleted.is_empty() => {
                    tracing::info!(
                        teams = deleted.len(),
                        "orphan teams were reclaimed at startup"
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(code = error.code(), "the startup orphan team sweep failed");
                }
            }
        });
        if sweep.is_err() {
            tracing::warn!("the startup orphan team sweep could not be scheduled");
        }
        Ok(())
    }
}

/// 解析一个必需服务并钉住它的 `Arc`；缺席时的错误文案固定，只带服务名。
fn required<S: Service>(context: &PluginRunContext) -> Result<Arc<S>, io::Error> {
    context
        .get::<S>()
        .map(|reference| {
            reference
                .trace(context.context().clone())
                .original()
                .clone()
        })
        .map_err(|_| io::Error::other(format!("the required {} service is not published", S::NAME)))
}

/// 解析一个可选服务；缺席返回 `None`（对应的能力降级或关闭）。
fn optional<S: Service>(context: &PluginRunContext) -> Option<Arc<S>> {
    context.get::<S>().ok().map(|reference| {
        reference
            .trace(context.context().clone())
            .original()
            .clone()
    })
}

/// 团队特性是否打开。
///
/// 取值口径是"**只有显式关闭才算关闭**"：用一个缺省为 `true` 的布尔读开关，而不是 `is_on`
/// （`is_on` 把未知键读成 `false`）。两者的差别正是"宿主接了开关基础设施但没配这一项"：
/// - 开关服务在位、键未配置 → 按打开处理（与缺省值一致，不会悄悄丢掉三个团队工具）；
/// - 开关服务在位、显式 `false` → 关闭；
/// - 开关服务**缺席** → 按打开处理并记一条 WARN（宿主没有接开关基础设施时，团队能力是设计上的
///   默认能力；静默关闭会让"没配开关"变成"功能消失"）。
fn team_enabled(flags: Option<&FeatureFlagSdk>) -> bool {
    match flags {
        Some(flags) => flags.get_feature_value::<bool>(TEAM_FEATURE, true),
        None => {
            tracing::warn!(
                target: crate::LOG_TARGET,
                feature = TEAM_FEATURE,
                "the feature flag service is absent; the team tools are registered as if the feature were on"
            );
            true
        }
    }
}

/// 订阅两个会话销毁事件：在该会话关闭或删除后收尾它登记的团队。
///
/// 两个事件都可能到达（删除通常伴随一次关闭），收尾本身幂等（见
/// [`TeamCoordinator::reclaim_session_teams_as`]）。监听器是全局的：团队属于哪个会话由档案里的
/// `leader_session` 决定，不能按注册代次的会话过滤。
fn register_session_cleanup(
    context: &PluginRunContext,
    team: Arc<TeamCoordinator>,
) -> Result<(), io::Error> {
    let closed = Arc::clone(&team);
    context
        .on::<SessionClosedEvent>(
            Listener::observer(move |_, envelope: EventEnvelope<SessionClosedPayload>| {
                let team = Arc::clone(&closed);
                async move {
                    reclaim_session_teams(&team, &envelope.session_id()).await;
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(|_| {
            io::Error::other("the team session closed listener could not be registered")
        })?;
    context
        .on::<SessionDeletedEvent>(
            Listener::observer(move |_, envelope: EventEnvelope<SessionDeletedPayload>| {
                let team = Arc::clone(&team);
                async move {
                    reclaim_session_teams(&team, &envelope.session_id()).await;
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(|_| {
            io::Error::other("the team session deleted listener could not be registered")
        })?;
    Ok(())
}

/// 收尾一个会话登记的团队；失败只记一条 WARN。
///
/// 事件是通知型的：收尾失败不能让会话关闭/删除的调用方失败，也不重试——下一次启动的扫描会继续
/// 处理残留目录。
async fn reclaim_session_teams(team: &TeamCoordinator, session_id: &core_contracts::SessionId) {
    match team.reclaim_session_teams_as(session_id).await {
        Ok(reclaimed) if !reclaimed.is_empty() => tracing::info!(
            session_id = session_id.as_str(),
            teams = reclaimed.len(),
            "the teams of a closed session were reclaimed"
        ),
        Ok(_) => {}
        Err(error) => tracing::warn!(
            session_id = session_id.as_str(),
            code = error.code(),
            "the teams of a closed session could not be reclaimed"
        ),
    }
}

/// 注册一个工具：每次注册用自己的 owner（回执互相独立）与同一个来源标识。
fn register_tool(
    runtime: &ToolRuntimeService,
    scope: &ScopeKey,
    source: &ToolSourceId,
    definition: ToolDefinition,
    registrations: &mut Vec<ToolRegistration>,
) -> Result<(), io::Error> {
    let options = ToolRegistrationOptions::new(ToolRegistrationOwner::new(), source.clone());
    let registration = runtime
        .register(scope, definition, options)
        .map_err(|_| io::Error::other("a coordination tool could not be registered"))?;
    registrations.push(registration);
    Ok(())
}

/// 回滚已经注册的工具：先注销、再逐个排空，与代次清理的顺序一致（裁决 88）。
///
/// 装配失败时工具运行时是外部的注册表，框架不会替我们撤掉这些登记；只注销不排空会留下"注册面
/// 已撤、在途调用还没结束"的窗口，因此这里按 defer 的同一顺序把两步都做完。失败只记固定告警：
/// 回滚是尽力而为的收尾，原始错误才是调用方要看的东西。
async fn retire_tools(runtime: &ToolRuntimeService, registrations: &[ToolRegistration]) {
    for registration in registrations {
        if runtime.unregister(registration).is_err() {
            tracing::warn!(
                target: crate::LOG_TARGET,
                "a coordination tool registration could not be withdrawn after a failed assembly"
            );
        }
    }
    for registration in registrations {
        if runtime.drain_registration(registration).await.is_err() {
            tracing::warn!(
                target: crate::LOG_TARGET,
                "a coordination tool registration could not be drained after a failed assembly"
            );
        }
    }
}

mod factory;
mod public_events;
pub use factory::{Activation, Factory};
