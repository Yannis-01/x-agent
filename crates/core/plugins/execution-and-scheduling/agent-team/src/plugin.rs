//! `agent_team` 的 Cordis 适配器。
//!
//! 适配层只声明上游依赖与生命周期；团队编排、工具注册、事件与回收都在业务模块里。
//! Service 名不是插件身份：逻辑插件身份见 [`crate::DESCRIPTOR`]。
//!
//! # 装配顺序
//!
//! [`apply`](Plugin::apply) 固定按下列顺序执行，任何一步失败都不留下"半个装配"：
//!
//! 1. **取上游 `Arc`**：八个必需服务全部解析成功才开始（缺席即失败），可选服务缺席按能力降级。
//! 2. **造一次代次取消令牌**：团队档案层、消息箱层、成员台账与关闭协调器共用它；
//!    代次退出时 `cancel` 它，在途成员轮次随之收场。
//! 2.1 **团队事件出口与公开投影**：`TeamEventSink` 先建（三条路径共用同一份事件序号计数器）；
//!    传输适配器在场时登记 5 条团队事件的公开映射。
//! 2.2 **准入监听**：本层实例（团队成员）的身份由本插件守护，Runtime 只做默认合并。
//! 3. **团队各层 + 协调器**：档案、邮箱、身份、位置、生命周期、关闭协调器、孤儿回收器按端口
//!    组装；同一代次的静态段求值与协调器共享一份名册缓存。
//! 4. **订阅会话销毁**：`SessionClosedEvent` / `SessionDeletedEvent` 到达时收尾该会话登记的团队
//!    （终止成员、删团队目录、清缓存）。监听器注册失败只记 WARN：会话销毁本身不能因为团队收尾
//!    装不上而失败。
//! 5. **发布服务槽**：`context.provide(AgentTeamService { team })`。
//! 6. **注册四个工具**：`team.enabled` 打开才注册 `TeamCreate`/`Teammate`/`TeamMessage`/
//!    `TeamDelete`。开关的取值口径是"只有显式关闭才算关闭"：未配置（含开关服务缺席）按打开
//!    处理，开关服务缺席时另记一条 WARN。四个回执留着给清理用。
//! 7. **注册静态段与序列化器**：上下文附件服务在位时登记团队名册静态段与三个序列化器（名册、
//!    邮箱、存活状态）。序列化器重复登记按幂等处理，第二代的 `apply` 不会因此失败。
//! 8. **注册两个动态 Mapper**：附件服务在位时把邮箱（`TurnStart`）与存活状态（`ContextAssembly`）
//!    挂到 `context/attachments` waterfall 上；失败只降级。
//! 9. **注册五条团队 REST**（见 [`crate::http`]）；路由按代次生效，代次退役即不可达，因此不需要
//!    额外的注销回执。
//! 10. **登记一个有序 defer**：注销工具 → 排空注册 → 取消并 join 成员轮次 → 注销静态段 →
//!      清缓存。
//! 11. **装配期全量回收孤儿团队**：`apply` 时本进程还没有会话，因此用 `sweep_all`（不排除任何
//!      会话）扫一次团队根目录，删除"可解析 + 无活跃成员 + 超过保留期"的团队。回收放在代次拥有的
//!      任务里执行，代次退役会取消它，不阻塞装配；失败只记 WARN。
//!
//! # 为什么取 `Arc` 而不是 `ServiceRef`
//!
//! 这些句柄要交给**长期存活**的层（协调器、台账、以及代次退出时才会跑到的清理闭包），
//! 它们的生命周期比一次调用长得多；`ServiceRef` 的租约按调用边界设计，装进层里会一直占着
//! provider 的资源，直到整代退出。宿主在 `apply` 里取一次 `Arc`，等价于"这一代钉住这份服务
//! 实例"，与本插件不支持 `apply` 后热重载的事实一致。
//!
//! # 拆分备注（2026-12-16）
//!
//! - 与 `subagent` 插件之间没有依赖与运行时调用；共享的执行原语（调用方身份、任务端口
//!   取值类型）来自 `subagent-contracts`，任务端口适配器来自公共 crate
//!   `agent-task-jobs-adapter`。
//! - 子代理定义目录、模型选模、会话 worktree 与派发进度监听都是 `subagent` 插件的依赖，
//!   本插件不声明。

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_task_jobs_adapter::TaskJobsRuntime;
use agent_team_contracts::AgentTeamService;
use configuration_and_feature_flags_contracts::FeatureFlagSdk;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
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
use permission_contracts::{
    EditPermissionRulesService, PendingPermissionAsksService, SessionPermissionModeQueryService,
    SessionPermissionModeSwitchService,
};
use storage_contracts::StorageService;
use subagent_contracts::ports::TaskRuntimePort;
use task_jobs_contracts::services::TaskJobsService;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolDefinition, ToolRegistration, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolRuntimeService, ToolSourceId,
};

use crate::http::{self, HttpServices};
use crate::team::{
    ArchiveLayer, CoordinatorTeamContext, HostEnvironment, IdentityLayer, LifecycleLayer, Mailbox,
    MailboxLayer, MapperServices, MemberLedger, OrphanSweeper, ProbingLocation,
    ShutdownCoordinator, StaticProbe, TaskHistoryLayer, TeamArchive, TeamContextCache,
    TeamContextSource, TeamCoordinator, TeamEventSink, TeamPaths, TeamPorts, TeamProgress,
    current_os,
};
use crate::tools::{team_message_tool, team_tools, teammate_tool, tool_source_id};

/// 团队特性开关的键：`false` 时不注册四个团队工具。
const TEAM_FEATURE: &str = "team.enabled";

/// 孤儿团队保留期（天）；`0` 表示不看创建时间。
///
/// 装配契约（[`crate::AgentTeamConfig`]）当前没有这个字段，因此取一个保守的默认值：
/// 回收只在宿主显式调用时发生，而"太新"的目录宁可留着。保留期的来历见
/// [`OrphanSweeper::new`](crate::team::OrphanSweeper::new) 的文档。
const ORPHAN_RETENTION_DAYS: u64 = 7;

/// 代次清理的标签：每一代只登记这一个 defer。
const DEFER_LABEL: &str = "agent-team";

/// 团队插件本体。
pub struct AgentTeamPlugin;

impl Plugin for AgentTeamPlugin {
    type Config = crate::AgentTeamConfig;
    type Input = crate::AgentTeamConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    /// 配置校验即准备：团队目录必须是绝对路径。
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.validate()?;
        Ok(config)
    }

    /// 上游依赖声明。
    ///
    /// 八个必需服务构成团队层的工作面：工具注册与执行、代理运行、会话与元数据（成员身份指针
    /// 与邮箱游标都写会话元数据）、文件与存储承载（团队档案与邮箱分片）、HTTP 服务器（五条
    /// REST 的挂载点），以及任务注册表（成员轮次的登记与结算）。其余是可选能力：附件（leader
    /// 注入与邮箱排空）、会话权限模式（成员模式切换与查询）、审批（高危操作）、特性开关（团队
    /// 开关）、事件映射（公开投影）、启动方式（运行位置探测）。可选服务缺席时对应能力降级或
    /// 关闭，不阻塞装配。
    ///
    /// 任务注册表没有降级形态：宿主没有发布 `TaskJobsService` 时本代次停在 `Pending`、不进入
    /// `apply`，而不是装出一个"看起来能建队、其实不登记"的半成品。
    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<AgentRuntimeService>()
            .require::<SessionService>()
            .require::<SessionMetaService>()
            .require::<FileSystemService>()
            .require::<StorageService>()
            .require::<HttpServerService>()
            .require::<TaskJobsService>()
            .optional::<ContextAttachmentsService>()
            .optional::<SessionPermissionModeSwitchService>()
            .optional::<SessionPermissionModeQueryService>()
            .optional::<PendingPermissionAsksService>()
            .optional::<EditPermissionRulesService>()
            .optional::<SessionWorktreeService>()
            .optional::<FeatureFlagSdk>()
            .optional::<SettingsProvider>()
            // 传输适配器在场时登记 5 条团队事件的公开投影；缺席时团队能力照常可用。
            .optional::<PublicEventMappingService>()
            .optional::<LaunchContextService>()
    }

    /// 装配：发布服务槽、按开关注册四个工具、团队名册静态段与五条 REST，并登记一个有序 defer。
    ///
    /// 必需服务缺席时返回 [`io::Error`] 且**不**发布任何东西；已经注册到工具运行时上的回执
    /// 会在返回错误之前注销，避免外部注册表留下无主的工具。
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
        let fs = required::<FileSystemService>(&context)?;
        let storage = required::<StorageService>(&context)?;
        // 任务注册表：没有降级形态——成员轮次必须真的被登记，缺它就不装配。
        let task_jobs = required::<TaskJobsService>(&context)?;
        // 可选服务：缺席即降级（附件静态段、成员模式、审批、团队开关、事件投影）。
        let attachments = optional::<ContextAttachmentsService>(&context);
        let permission_switch = optional::<SessionPermissionModeSwitchService>(&context);
        let permission_query = optional::<SessionPermissionModeQueryService>(&context);
        let _pending_asks = optional::<PendingPermissionAsksService>(&context);
        let permission_rules = optional::<EditPermissionRulesService>(&context);
        let worktree = optional::<SessionWorktreeService>(&context);
        let feature_flags = optional::<FeatureFlagSdk>(&context);
        let settings = optional::<SettingsProvider>(&context);

        // 2. 一次代次的取消令牌：团队三层、成员台账与关闭协调器共用。
        let signal = core_contracts::CancellationToken::new();
        // 2.1 团队事件的唯一发射出口：三条路径共用同一个事件序号计数器（见 `team::events`）。
        let events = TeamEventSink::new(&context);
        // 2.2 公开投影：传输适配器在场时先登记 5 条团队事件映射，再进入任何可能发事件的路径。
        //     适配器缺席时跳过——协调能力本身不依赖事件，与运行时、会话控制器的口径一致。
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            public_events::register(&context, &registry)?;
        }

        // 准入监听：本层实例（团队成员）的身份由本插件守护，Runtime 只做默认合并。
        //
        // 只注册一次：同一条准入 waterfall 上挂两个监听会让同一次输入被校验两遍。
        crate::admission::register(&context)?;

        // 3. 团队各层 + 协调器。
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
        let history = Arc::new(TaskHistoryLayer::new(
            Arc::clone(&fs),
            paths.clone(),
            signal.clone(),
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
            Arc::new(TaskJobsRuntime::new(task_jobs.registry().clone())),
        )));
        let lifecycle = LifecycleLayer::new(
            agent_runtime.clone(),
            session.clone(),
            archive.clone(),
            mailbox.clone(),
            identity.clone(),
            ledger.clone(),
            Arc::new(TaskJobsRuntime::new(task_jobs.registry().clone())),
            events.clone(),
            Arc::clone(&history),
        );
        lifecycle.set_permission_modes(permission_query, permission_switch);
        let shutdown = Arc::new(ShutdownCoordinator::new(
            agent_runtime.clone(),
            session.clone(),
            archive.clone(),
            mailbox.clone(),
            identity.clone(),
            ledger.clone(),
            Arc::new(TaskJobsRuntime::new(task_jobs.registry().clone())),
            signal.clone(),
            events.clone(),
        ));
        shutdown.set_worktree(worktree);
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
        // 成员进度表：运行时事件监听器写，存活巡检读。
        let progress = Arc::new(TeamProgress::new());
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
                session,
                settings,
                permission_rules,
                progress: Arc::clone(&progress),
                history,
                paths,
            },
            cache.clone(),
        ));
        let team_port: Arc<dyn agent_team_contracts::team::AgentTeam> =
            Arc::<TeamCoordinator>::clone(&team);
        // 进度监听器 + 30 秒存活巡检：监听器登记失败时不启动巡检，避免把"没有观测"误判成失联。
        match crate::team::progress::register(&context, Arc::clone(&progress)) {
            Ok(()) => {
                let watchdog = Arc::clone(&team);
                let timer = context.spawn_task(async move {
                    let mut interval = tokio::time::interval(Duration::from_secs(30));
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        interval.tick().await;
                        if let Err(error) = watchdog.reap_stale_members_as().await {
                            agent_telemetry::event!(Warn, "the team liveness scan failed");
                            tracing::warn!(
                                target: crate::LOG_TARGET,
                                code = error.code(),
                                "the team liveness scan failed"
                            );
                        }
                    }
                });
                if timer.is_err() {
                    agent_telemetry::event!(Warn, "the team liveness timer could not be scheduled");
                    tracing::warn!("the team liveness timer could not be scheduled");
                }
            }
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "the team progress listeners could not be registered",
                );
                tracing::warn!("the team progress listeners could not be registered")
            },
        }
        // 任务历史保留期：启动时清理一次，此后每 24 小时一次。
        let history_team = Arc::clone(&team);
        let history_timer = context.spawn_task(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(24 * 60 * 60));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if let Err(error) = history_team.prune_task_history_as().await {
                    agent_telemetry::event!(Warn, "the task history retention scan failed");
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        code = error.code(),
                        "the task history retention scan failed"
                    );
                }
            }
        });
        if history_timer.is_err() {
            agent_telemetry::event!(
                Warn,
                "the task history retention timer could not be scheduled",
            );
            tracing::warn!("the task history retention timer could not be scheduled");
        }
        // 存活状态 Mapper 要看的是同一份团队端口（同一个协调器实例）。
        let mapper_team: Arc<dyn agent_team_contracts::team::AgentTeam> = Arc::clone(&team_port);
        // 计划退出拦截：团队成员调 ExitPlanMode 时改成 Ask，由权限插件走审批。
        if crate::team::plan::register(&context, Arc::clone(&team_port)).is_err() {
            agent_telemetry::event!(Warn, "the plan exit listener could not be registered");
            tracing::warn!("the plan exit listener could not be registered");
        }
        // HTTP 层还要一份团队端口：工具定义会拿走 `team_port` 的最后一份，路由需要自己的克隆。
        let http_team = Arc::clone(&team_port);

        // 4. 会话销毁清理：本会话登记的团队由这两个事件收尾（三时机里的第一时机）。
        if register_session_cleanup(&context, Arc::clone(&team)).is_err() {
            agent_telemetry::event!(
                Warn,
                "the team session cleanup listeners could not be registered",
            );
            tracing::warn!("the team session cleanup listeners could not be registered");
        }

        // 5. 发布服务槽：此后本代次对外可见。
        context
            .provide(Arc::new(AgentTeamService {
                team: team_port.clone(),
            }))
            .map_err(|_| io::Error::other("the agent team service could not be published"))?;

        // 6. 注册四个工具。团队特性关闭时一个都不注册（拆分后没有恒注册的团队工具）。
        let team_on = team_enabled(feature_flags.as_deref());
        let scope = config.tool_authority.root_scope();
        let source = tool_source_id()
            .map_err(|_| io::Error::other("the agent team tool source is invalid"))?;
        let mut registrations: Vec<ToolRegistration> = Vec::new();
        if team_on {
            let team_tools = [
                team_tools::create_definition(team_port.clone()),
                team_tools::delete_definition(team_port.clone()),
                teammate_tool::teammate_definition(team_port.clone()),
                team_message_tool::team_message_definition(team_port),
            ];
            for definition in team_tools {
                let definition = match definition {
                    Ok(definition) => definition,
                    Err(error) => {
                        retire_tools(&tool_runtime, &registrations).await;
                        return Err(io::Error::other(format!(
                            "a team tool definition is invalid: {error}"
                        )));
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
                        agent_telemetry::event!(
                            Warn,
                            "the team context attachment section could not be registered",
                        );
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
                agent_telemetry::event!(
                    Warn,
                    "the context attachments service is absent; the team attachments are skipped",
                );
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
                agent_telemetry::event!(
                    Warn,
                    "the team attachment mappers could not be registered",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    "the team attachment mappers could not be registered"
                );
            }
        }

        // 9. 五条团队 REST：挂在 HTTP 服务器的本次代次上，代次退役即不可达（不需要注销回执）。
        //    失败时按工具注册的同一方式回滚：外部注册表与静态段都不能留下"半个装配"。
        if let Err(error) = http::register(
            &context,
            &HttpServices {
                team: http_team,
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
        let cleanup_signal = signal;
        let cleanup_cache = cache;
        let deferred = context.defer(DEFER_LABEL, move || async move {
            // (a) 注销四个工具：先撤注册面，新的调用不再被受理。
            for registration in &cleanup_registrations {
                if cleanup_runtime.unregister(registration).is_err() {
                    agent_telemetry::event!(
                        Warn,
                        "a team tool registration could not be withdrawn on dispose",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        "a team tool registration could not be withdrawn on dispose"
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
                    agent_telemetry::event!(
                        Warn,
                        "a team tool registration could not be drained on dispose",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        "a team tool registration could not be drained on dispose"
                    );
                }
            }
            // (c) 代次令牌 → 成员台账 → drain：取消在途成员轮次，并 join 它们。
            //
            // 这里的 `drain_rounds` 是代次退出的唯一调用点（它关闭共享台账）；成员终止走的是
            // `ShutdownCoordinator::terminate → cancel_member`，不经过这里。join **没有超时**：
            // 已经受理的工具调用可能仍在跑，代次退出必须等它们真的结束。
            cleanup_signal.cancel();
            {
                let ledger = crate::team::lock(&cleanup_ledger);
                ledger.cancel_all();
            }
            cleanup_lifecycle.drain_rounds().await;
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
                "the agent team cleanup could not be registered",
            ));
        }

        // 11. 启动期孤儿回收（三时机里的"下次启动"）：本进程还没有会话，因此不排除任何会话。
        //     回收跑在代次拥有的任务里：代次退役会取消它，装配本身不等一次目录扫描。
        let sweep_team = Arc::clone(&team);
        let sweep = context.spawn_task(async move {
            match sweep_team.sweep_orphans_as().await {
                Ok(deleted) if !deleted.is_empty() => {
                    agent_telemetry::event!(Info, "orphan teams were reclaimed at startup");
                    tracing::info!(
                        teams = deleted.len(),
                        "orphan teams were reclaimed at startup"
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    agent_telemetry::event!(Warn, "the startup orphan team sweep failed");
                    tracing::warn!(code = error.code(), "the startup orphan team sweep failed");
                }
            }
        });
        if sweep.is_err() {
            agent_telemetry::event!(Warn, "the startup orphan team sweep could not be scheduled");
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
/// - 开关服务在位、键未配置 → 按打开处理（与缺省值一致，不会悄悄丢掉四个团队工具）；
/// - 开关服务在位、显式 `false` → 关闭；
/// - 开关服务**缺席** → 按打开处理并记一条 WARN（宿主没有接开关基础设施时，团队能力是设计上的
///   默认能力；静默关闭会让"没配开关"变成"功能消失"）。
fn team_enabled(flags: Option<&FeatureFlagSdk>) -> bool {
    match flags {
        Some(flags) => flags.get_feature_value::<bool>(TEAM_FEATURE, true),
        None => {
            agent_telemetry::event!(
                Warn,
                "the feature flag service is absent; the team tools are registered as if the feature were on",
            );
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
    let deleted = Arc::clone(&team);
    context
        .on::<SessionDeletedEvent>(
            Listener::observer(move |_, envelope: EventEnvelope<SessionDeletedPayload>| {
                let team = Arc::clone(&deleted);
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
        Ok(reclaimed) if !reclaimed.is_empty() => {
            agent_telemetry::event!(
                Info,
                "the teams of a closed session were reclaimed",
                session_id = session_id.as_str(),
            );
            tracing::info!(
                session_id = session_id.as_str(),
                teams = reclaimed.len(),
                "the teams of a closed session were reclaimed"
            )
        },
        Ok(_) => {}
        Err(error) => {
            agent_telemetry::event!(
                Warn,
                "the teams of a closed session could not be reclaimed",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                session_id = session_id.as_str(),
                code = error.code(),
                "the teams of a closed session could not be reclaimed"
            )
        },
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
        .map_err(|error| {
            io::Error::other(format!("a team tool could not be registered: {error}"))
        })?;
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
            agent_telemetry::event!(
                Warn,
                "a team tool registration could not be withdrawn after a failed assembly",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                "a team tool registration could not be withdrawn after a failed assembly"
            );
        }
    }
    for registration in registrations {
        if runtime.drain_registration(registration).await.is_err() {
            agent_telemetry::event!(
                Warn,
                "a team tool registration could not be drained after a failed assembly",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                "a team tool registration could not be drained after a failed assembly"
            );
        }
    }
}

mod factory;
mod public_events;
pub use factory::{Activation, Factory};
