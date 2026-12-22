//! 默认装配的声明式计划。
//!
//! 这份计划把默认插件集合与顺序登记为数据。计划目前用于两类消费：校验声明
//! 顺序是合法拓扑序，以及由 `plan_executor` 按声明执行已迁移的连续段落。
//! 其余段落仍走 `runtime_plugins::mount` 与各 serve 入口的命令式挂载；后续段落
//! 按“声明条目 + 按插件 ID 索引的动作表”逐段接入执行器。
//!
//! 范围与口径：
//!
//! - 条目顺序就是当前默认装配的实际挂载顺序：先 open 阶段的默认运行插件、
//!   声明式 Hooks 与设备凭据，再 serve 阶段由 `serve_until` 挂载的对话运行时、
//!   权限、会话控制、HTTP 服务与接入插件。
//! - 计划头部列出默认条目依赖的两个核心服务提供方（HTTP 服务与配置服务）。
//!   它们实际由 `startup.rs` 在默认装配之前挂载；在这里声明只为让依赖闭合
//!   可以被 `validate` 校验，不改变执行顺序。
//! - `serve_until` 不挂载模型目录插件；模型入口会在 `AgentRuntimeService` 之前
//!   追加目录、选模与 LLM 运行时插件，它们不属于本基线。
//! - 桌面通知、凭据任务、WASI 健康、Worker 监管与调度器只在宿主显式开启时
//!   挂载；扩展 sidecar 取决于数据目录内容。它们同样不属于默认基线。
//!
//! 最近修复过启动重启的那组插件及其提供方声明了完整依赖。其余条目只登记
//! 已知的 `provides`，依赖仍待逐个补全，并以“依赖待补全”标注。
//!
//! 可选依赖登记在 `PlanEntry::optional` 中：计划内存在提供方时提供方先于消费方，
//! 没有提供方时不构成错误。已迁出 HTTP 接口的插件对 HTTP 服务是可选依赖，
//! 因为它们在没有 HTTP 服务的嵌入宿主里仍可只发布业务服务。
//! 最近修复过启动重启的那组插件，其可选依赖仍登记在 `requires` 中，以表达
//! “提供方必须先于消费方”的装配约束。
//!
//! 批次按开发视图 §8.1 的逻辑插件分组归类。实际挂载实例（工具、Web、MCP 等）
//! 没有单独的 §8.1 条目时，归入最接近的逻辑插件批次。

use cordis_rs::Service;
use core_assembly::{AssemblyPlan, Batch, PlanEntry};
use session_state_contracts::SessionStateService;

use agent_runtime_contracts::services::{
    AgentRuntimeService, PrimaryWatchService, TurnContextService, TurnLifecycleService,
};
use agent_team_contracts::AgentTeamService;
use authorization_and_approval_contracts::services::RuntimeApprovalService;
use background_jobs_contracts::services::FileMaintenanceService;
use codeagent_plugin_environment_management::EnvironmentProvider;
use codeagent_plugin_execution_plans::goal::service::GoalServiceHandle;
use codeagent_plugin_extension_management::PluginManagerService;
use codeagent_plugin_permission::contracts::services::permission::{
    AdditionalDirectoriesService, SessionPermissionModeService,
};
use codeagent_plugin_permission::contracts::services::permission_rules::EditPermissionRulesService;
use codeagent_plugin_permission_approval::contracts::services::permission_approval::{
    ExplainPermissionService, PermissionApprovalService,
};
use codeagent_plugin_sandbox_isolation::executor::ExecutorService;
use codeagent_plugin_sandbox_isolation::wasm_host::WasiHostService;
use codeagent_plugin_sandbox_isolation::worker_host::WorkerHostService;
use codeagent_plugin_session_management::codeagent::transcript::PendingInits;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionDirectoryLookup;
use codeagent_plugin_session_management::turn_storage::SqliteTurnAdmissionService;
use codeagent_plugin_tool_ask_user::AskUserQuestionService;
use codeagent_plugin_tool_runtime::ToolSessionDiscoveryService;
use codeagent_plugin_tool_task::TaskToolService;
use codeagent_plugin_tool_worktree::WorktreeToolService;
use codeagent_plugin_workspace_management::WorkspaceService;
use configuration_and_feature_flags_contracts::services::feature_flags::{
    AttributeStore, FeatureFlagSdk, FeatureRegistry, OverrideStore,
};
use configuration_and_feature_flags_contracts::services::{
    ConfigSchemaRegistry, ProfileService, SettingsProvider, SettingsWriter,
};
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextBtwService, ContextDtbService, ContextHistoryPruneService,
    ContextLoopdetectService, ContextPersistService, ContextPromptOptimizeService,
    ContextPromptService, ContextPromptSuggestionService, ContextRecapService, ContextService,
    ContextTokenMeterService,
};
use context_management_contracts::memory::{
    MemoryAgentsService, MemoryAutoExperienceService, MemoryAutoWorkspaceService,
    MemoryDreamService, MemoryEliminateService, MemoryExperienceService, MemoryGlobalService,
    MemoryIndexService, MemoryMigrationService, MemoryRulesService, MemoryStatsService,
    MemoryWorkspaceService,
};
use context_management_contracts::services::{EffectLedgerService, SnapshotCaptureService};
use context_management_contracts::session::service::{
    FileBackupService, SessionArchiveService, SessionForkService, SessionHistoryService,
    SessionMediaService, SessionMetaCwdService, SessionMetaService, SessionMetaTagService,
    SessionMetaTitleService, SessionRevertService, SessionService, SessionViewLogService,
    SessionWorktreeService,
};
use context_management_contracts::session_management::service::compact::{
    CompactAutoService, CompactPrepareService, CompactRangeService, CompactReactiveService,
    CompactService,
};
use context_management_contracts::transcript::list_facts::TranscriptListFactsService;
use context_management_contracts::transcript::service::TranscriptService;
use debug_sessions_contracts::DebugSessionsService;
use fs_contracts::services::FileSystemService;
use git_contracts::GitService;
use hook_management_contracts::services::CodeAgentHooksService;
use identity_and_credentials_contracts::services::DeviceCredentials;
use mcp_contracts::McpService;
use permission_contracts::directory_scope::SessionDirectoryScopeService;
use permission_contracts::{
    PendingPermissionAsksService, SessionPermissionModeQueryService,
    SessionPermissionModeSwitchService,
};
use plugin_management_contracts::PluginManagementService;
use sandbox_execution_contracts::SandboxRuntimeService;
use sdk_integration_contracts::services::notification::NotificationService;
use shell_contracts::ShellExecutorService;
use skill_command_contracts::{SkillCatalogService, SlashCommandRegistryService};
use storage_contracts::services::StorageService;
use subagent_contracts::{SubagentMetadataService, SubagentService};
use subagent_management_contracts::SubagentCatalogService;
use subprocess_contracts::SubprocessExecutorService;
use task_jobs_contracts::services::TaskJobsService;
use tool_execution_contracts::ToolRuntimeService;

use core_runtime_services::http_server::HttpServerService;
use core_runtime_services::lifecycle::LaunchContextService;
use core_runtime_services::public_events::PublicEventMappingService;
use core_runtime_services::{
    CliCommandsService, CorePrimitivesService, MaintenanceControl, PluginFrameworkService,
};

/// 构造默认装配计划。条目顺序即当前命令式挂载顺序。
pub fn plan() -> AssemblyPlan {
    let mut plan = AssemblyPlan::default();
    core_service_providers(&mut plan);
    default_open_phase(&mut plan);
    default_serve_phase(&mut plan);
    plan
}

/// 已由计划执行器接管的连续段落：上下文提示与压缩。
///
/// 返回完整计划中从 `ContextPromptService` 到 `ContextDtbService` 的条目。它们与
/// 完整计划共享同一份声明和顺序，调用点只提供按插件 ID 索引的动作表。
#[allow(dead_code)] // default_plan_order 通过 `#[path]` 单独编入本文件，看不到生产调用。
pub fn context_compaction_segment(plan: &AssemblyPlan) -> Option<&[PlanEntry]> {
    segment(plan, ContextPromptService::NAME, ContextDtbService::NAME)
}

#[allow(dead_code)] // Also included directly by default_plan_order.
pub fn session_http_segment(plan: &AssemblyPlan) -> Option<&[PlanEntry]> {
    segment(
        plan,
        ContextPromptOptimizeService::NAME,
        "session-statusline",
    )
}

fn segment<'a>(plan: &'a AssemblyPlan, first: &str, last: &str) -> Option<&'a [PlanEntry]> {
    let entries = plan.entries();
    let start = entries
        .iter()
        .position(|entry| entry.plugin_id.as_str() == first)?;
    let end = entries
        .iter()
        .position(|entry| entry.plugin_id.as_str() == last)?;
    (start <= end).then(|| &entries[start..=end])
}

fn core_service_providers(plan: &mut AssemblyPlan) {
    // 这两项实际由 startup.rs 在默认装配之前挂载。默认条目依赖它们，列在这里
    // 让 requires 的依赖闭包可以在计划内完成校验。
    plan.push(service::<HttpServerService>(Batch::Infrastructure));
    plan.push(
        service::<SettingsProvider>(Batch::Infrastructure)
            .optional(HttpServerService::NAME)
            .provides(ConfigSchemaRegistry::NAME)
            .provides(SettingsWriter::NAME)
            .provides("codeagent.settings.user-global")
            .provides("codeagent.settings.model-providers"),
    );
}

fn default_open_phase(plan: &mut AssemblyPlan) {
    // 依赖待补全：环境服务、配置发布与文件系统是后续插件的提供方，自身依赖
    // 由各自的插件实现声明，这里先只登记发布的服务。
    plan.push(service::<EnvironmentProvider>(Batch::Infrastructure));
    plan.push(service::<ProfileService>(Batch::Infrastructure));
    plan.push(service::<FileSystemService>(Batch::Orchestration));
    plan.push(service::<StorageService>(Batch::Domain));
    plan.push(
        service::<ToolRuntimeService>(Batch::Domain).provides(ToolSessionDiscoveryService::NAME),
    );
    // 特性开关提供方没有服务依赖；它必须早于把它声明为可选依赖的 task-list。
    plan.push(
        service::<FeatureFlagSdk>(Batch::Infrastructure)
            .provides(OverrideStore::NAME)
            .provides(AttributeStore::NAME)
            .provides(FeatureRegistry::NAME),
    );
    // task-jobs 是 background_jobs 的最近分组；它先于工具装配发布注册表。
    plan.push(service::<TaskJobsService>(Batch::Orchestration).optional(HttpServerService::NAME));
    plan.push(
        PlanEntry::new("codeagent.subprocess.executor", Batch::Domain)
            .provides(SubprocessExecutorService::NAME),
    );
    // MCP 客户端依赖工具运行时与会话发现；它先于消费 McpService 的
    // codeagent.tool.mcp.resources 挂载。
    plan.push(
        service::<McpService>(Batch::Domain)
            .optional(HttpServerService::NAME)
            .requires(ToolRuntimeService::NAME)
            .requires(ToolSessionDiscoveryService::NAME)
            .requires(ConfigSchemaRegistry::NAME)
            .requires(SettingsProvider::NAME)
            .requires(SettingsWriter::NAME),
    );
    plan.push(
        service::<ShellExecutorService>(Batch::Domain).requires(SubprocessExecutorService::NAME),
    );
    // 工具套件依赖工具运行时、文件系统与子进程执行器。按当前命令式顺序登记。
    plan.push(
        PlanEntry::new("codeagent.tool.shell", Batch::Domain)
            .requires(ToolRuntimeService::NAME)
            .requires(ShellExecutorService::NAME),
    );
    plan.push(
        PlanEntry::new("codeagent.tool.fs-search", Batch::Domain)
            .requires(ToolRuntimeService::NAME)
            .requires(SubprocessExecutorService::NAME)
            .requires(FileSystemService::NAME),
    );
    plan.push(
        PlanEntry::new("codeagent.tool.fs", Batch::Domain)
            .requires(ToolRuntimeService::NAME)
            .requires(FileSystemService::NAME),
    );
    plan.push(
        PlanEntry::new("codeagent.tool.notebook", Batch::Domain)
            .requires(ToolRuntimeService::NAME)
            .requires(FileSystemService::NAME),
    );
    #[cfg(feature = "default-tool-lsp")]
    plan.push(
        PlanEntry::new("codeagent.tool.lsp", Batch::Domain).requires(ToolRuntimeService::NAME),
    );
    // Web 运行时由第一个 Web 插件发布，后续 fetch/search/tool 都消费它。
    plan.push(PlanEntry::new("codeagent.web.runtime", Batch::Domain).provides("codeagent.web"));
    plan.push(PlanEntry::new("codeagent.web.fetch.http", Batch::Domain).requires("codeagent.web"));
    plan.push(
        PlanEntry::new("codeagent.web.search.tencent-cloud", Batch::Domain)
            .requires("codeagent.web"),
    );
    plan.push(
        PlanEntry::new("codeagent.tool.web", Batch::Domain)
            .requires(ToolRuntimeService::NAME)
            .requires("codeagent.web"),
    );
    plan.push(
        PlanEntry::new("codeagent.tool.deferred-discovery", Batch::Domain)
            .requires(ToolRuntimeService::NAME)
            .requires(ToolSessionDiscoveryService::NAME),
    );
    // MCP 资源工具只通过 McpService 读取连接；MCP 客户端已在前面挂载。
    plan.push(
        PlanEntry::new("codeagent.tool.mcp.resources", Batch::Domain)
            .requires(ToolRuntimeService::NAME)
            .requires(McpService::NAME),
    );
    plan.push(
        PlanEntry::new("codeagent.tool.catalog", Batch::Domain)
            .requires(ToolSessionDiscoveryService::NAME),
    );
    plan.push(service::<GitService>(Batch::Infrastructure));

    // 会话与上下文栈。依赖待补全的条目先只登记发布的服务。
    // 转录服务同时发布延迟初始化登记表：`create_session` 只登记 init，第一次写入才落盘。
    plan.push(service::<TranscriptService>(Batch::Domain).provides(PendingInits::NAME));
    plan.push(
        PlanEntry::new("transcript-jsonl", Batch::Domain)
            .provides(TranscriptListFactsService::NAME),
    );
    plan.push(service::<SessionMetaService>(Batch::Domain).requires(TranscriptService::NAME));
    plan.push(
        service::<SessionService>(Batch::Domain)
            .provides(SessionDirectoryLookup::NAME)
            .provides(SessionViewLogService::NAME)
            .requires(TranscriptService::NAME)
            .requires(PendingInits::NAME)
            .requires(SessionMetaService::NAME)
            .requires(ConfigSchemaRegistry::NAME)
            .requires(SettingsProvider::NAME)
            .requires(HttpServerService::NAME),
    );
    // Workspace 依赖核心配置、HTTP、存储与会话服务；它必须早于两个会话元数据
    // 消费者（session-meta-cwd 与 session-worktree）发布。
    plan.push(
        service::<WorkspaceService>(Batch::Orchestration)
            .requires(StorageService::NAME)
            .requires(HttpServerService::NAME)
            .requires(SettingsProvider::NAME)
            .requires(SettingsWriter::NAME)
            .requires(SessionService::NAME),
    );
    plan.push(service::<SessionMediaService>(Batch::Domain).requires(HttpServerService::NAME));
    // 计量服务没有服务依赖；它必须早于 context-persist 与附件插件发布。
    plan.push(service::<ContextTokenMeterService>(Batch::Domain));
    plan.push(
        service::<ContextPersistService>(Batch::Domain)
            .requires(SessionService::NAME)
            .requires(SessionMediaService::NAME)
            .requires(ContextTokenMeterService::NAME),
    );
    plan.push(
        PlanEntry::new("codeagent.session-fork", Batch::Domain)
            .provides(SessionForkService::NAME)
            .requires(SessionService::NAME)
            .requires(HttpServerService::NAME),
    );
    plan.push(
        service::<SessionMetaCwdService>(Batch::Domain)
            .requires(SessionService::NAME)
            .requires(TranscriptService::NAME)
            .requires(SessionMetaService::NAME)
            .requires(WorkspaceService::NAME),
    );
    plan.push(service::<SessionHistoryService>(Batch::Domain));
    plan.push(
        service::<FileBackupService>(Batch::Domain)
            .requires(SessionHistoryService::NAME)
            .requires(SessionService::NAME),
    );
    plan.push(
        service::<SessionMetaTitleService>(Batch::Domain)
            .requires(SessionMetaService::NAME)
            .requires(SessionService::NAME),
    );
    plan.push(service::<SessionMetaTagService>(Batch::Domain).requires(SessionMetaService::NAME));
    plan.push(
        PlanEntry::new("codeagent.session-meta-gitbranch", Batch::Domain)
            .requires(SessionService::NAME)
            .requires(SessionMetaService::NAME),
    );
    plan.push(
        service::<SessionArchiveService>(Batch::Domain)
            .requires(SessionService::NAME)
            .requires(SessionMetaTagService::NAME),
    );
    plan.push(
        PlanEntry::new("session-export", Batch::Domain)
            .requires(TranscriptService::NAME)
            .requires(SessionService::NAME)
            .requires(SessionMetaService::NAME)
            .requires(HttpServerService::NAME),
    );
    // 工作目录切换依赖 Workspace；Workspace 缺席时插件仍可激活，但信任判定降级。
    plan.push(
        service::<SessionWorktreeService>(Batch::Domain)
            .requires(SessionService::NAME)
            .requires(SessionMetaService::NAME)
            .requires(GitService::NAME)
            .requires(WorkspaceService::NAME)
            .requires(ConfigSchemaRegistry::NAME)
            .requires(SettingsProvider::NAME)
            .requires(HttpServerService::NAME),
    );
    plan.push(service::<ContextPromptService>(Batch::Domain));
    // 历史裁剪把计量服务声明为可选依赖，必须排在计量服务之后。
    plan.push(
        service::<ContextHistoryPruneService>(Batch::Domain)
            .optional(ContextTokenMeterService::NAME),
    );
    plan.push(service::<ContextAttachmentsService>(Batch::Domain).requires(SessionService::NAME));
    plan.push(service::<ContextLoopdetectService>(Batch::Domain));
    plan.push(
        service::<ContextService>(Batch::Domain)
            .requires(SessionService::NAME)
            .requires(ContextPromptService::NAME),
    );
    plan.push(service::<SessionStateService>(Batch::Domain));
    plan.push(service::<CompactService>(Batch::Domain).requires(SessionStateService::NAME));
    // 区间压缩依赖上下文（登记消息 id 适配器）与会话（写入替换消息）。
    plan.push(
        service::<CompactRangeService>(Batch::Domain)
            .requires(ContextService::NAME)
            .requires(SessionService::NAME),
    );
    plan.push(
        service::<CompactAutoService>(Batch::Domain)
            .requires(ContextTokenMeterService::NAME)
            .requires(CompactService::NAME),
    );
    plan.push(service::<CompactReactiveService>(Batch::Domain).requires(CompactService::NAME));
    plan.push(service::<CompactPrepareService>(Batch::Domain).requires(CompactService::NAME));
    plan.push(service::<ContextDtbService>(Batch::Domain).requires(SessionService::NAME));
    // 记忆管理第一阶段：契约 → FTS5 → 统计 → 工作目录记忆。旧 SQLite 记忆链路已移除。
    plan.push(service::<MemoryIndexService>(Batch::Domain));
    plan.push(
        PlanEntry::new("memory-index-fts5", Batch::Domain)
            .requires(MemoryIndexService::NAME)
            .requires(FileSystemService::NAME),
    );
    plan.push(service::<MemoryStatsService>(Batch::Domain).requires(FileSystemService::NAME));
    // 记忆管理第二阶段：全局/规则先于工作目录（工作目录可选协同条件规则），
    // 随后 agent/经验/迁移；相对顺序保持 global → rules → agents → experience → migration。
    plan.push(
        service::<MemoryGlobalService>(Batch::Domain)
            .requires(FileSystemService::NAME)
            .requires(SettingsProvider::NAME)
            .requires(ContextPromptService::NAME),
    );
    plan.push(
        service::<MemoryRulesService>(Batch::Domain)
            .requires(FileSystemService::NAME)
            .requires(SettingsProvider::NAME),
    );
    plan.push(
        service::<MemoryWorkspaceService>(Batch::Domain)
            .requires(FileSystemService::NAME)
            .requires(MemoryIndexService::NAME)
            .requires(MemoryStatsService::NAME),
    );
    plan.push(
        service::<MemoryAgentsService>(Batch::Domain)
            .requires(FileSystemService::NAME)
            .requires(ContextPromptService::NAME),
    );
    plan.push(
        service::<MemoryExperienceService>(Batch::Domain)
            .requires(FileSystemService::NAME)
            .requires(MemoryStatsService::NAME)
            .optional(ContextAttachmentsService::NAME)
            .optional(MemoryWorkspaceService::NAME),
    );
    plan.push(service::<MemoryMigrationService>(Batch::Domain).requires(FileSystemService::NAME));
    // 记忆管理第三阶段：淘汰先于自动提取（提取前同步 enforce_memory_limit），
    // agentloop 事件插件互相独立订阅但装配顺序固定为 workspace → experience → dream。
    plan.push(
        service::<MemoryEliminateService>(Batch::Domain)
            .requires(FileSystemService::NAME)
            .requires(MemoryStatsService::NAME),
    );
    plan.push(
        service::<MemoryAutoWorkspaceService>(Batch::Domain)
            .requires(FileSystemService::NAME)
            .requires(MemoryEliminateService::NAME)
            .requires(MemoryStatsService::NAME)
            .optional(ContextPromptService::NAME)
            .optional(MemoryWorkspaceService::NAME),
    );
    plan.push(
        service::<MemoryAutoExperienceService>(Batch::Domain)
            .requires(FileSystemService::NAME)
            .requires(MemoryExperienceService::NAME),
    );
    plan.push(
        service::<MemoryDreamService>(Batch::Domain)
            .requires(FileSystemService::NAME)
            .requires(MemoryStatsService::NAME),
    );

    // 扩展资产目录：斜杠注册表、技能、命令与子代理目录。
    plan.push(
        service::<SlashCommandRegistryService>(Batch::Domain).optional(HttpServerService::NAME),
    );
    // 技能目录同时把模型所用的 `Skill` 和 `skill_search` 工具登记到工具运行时；
    // 工具运行时是可选依赖，挂载了它就必须先于技能目录。命令目录
    // （`CommandCatalogService`）也由技能插件在同一个插件里发布，所以这里没有
    // 单独的条目；依赖它的插件把它声明为可选依赖即可。
    plan.push(
        service::<SkillCatalogService>(Batch::Domain)
            .optional(HttpServerService::NAME)
            .optional(ToolRuntimeService::NAME),
    );
    plan.push(service::<SubagentCatalogService>(Batch::Domain).optional(HttpServerService::NAME));
    plan.push(service::<PluginManagementService>(Batch::Domain).optional(HttpServerService::NAME));
    plan.push(PlanEntry::new(
        codeagent_plugin_extension_context::PLUGIN_ID,
        Batch::Domain,
    ));

    // 会话生命周期、审批、工具与执行支撑。依赖待补全。
    plan.push(service::<NotificationService>(Batch::Domain));
    plan.push(service::<TurnLifecycleService>(Batch::Domain));
    plan.push(service::<RuntimeApprovalService>(Batch::Domain));
    plan.push(service::<AskUserQuestionService>(Batch::Domain).optional(HttpServerService::NAME));
    plan.push(service::<TaskToolService>(Batch::Domain));
    plan.push(service::<WorktreeToolService>(Batch::Domain));
    plan.push(service::<EffectLedgerService>(Batch::Domain));
    plan.push(service::<SqliteTurnAdmissionService>(Batch::Domain));
    plan.push(service::<TurnContextService>(Batch::Domain));
    plan.push(service::<SnapshotCaptureService>(Batch::Domain));
    plan.push(service::<PluginManagerService>(Batch::Domain));
    plan.push(service::<WorkerHostService>(Batch::Domain));
    plan.push(service::<ExecutorService>(Batch::Domain));
    plan.push(service::<WasiHostService>(Batch::Domain));

    // 默认装配锚点的最后两项：声明式 Hooks 与设备凭据。
    plan.push(service::<CodeAgentHooksService>(Batch::Domain));
    plan.push(service::<DeviceCredentials>(Batch::Infrastructure));
    // 浏览器认证与连接路由在默认装配之后、serve 阶段之前挂载，激活时不等待其他服务。
    plan.push(
        PlanEntry::new("codeagent.browser-routes", Batch::Orchestration)
            .requires(HttpServerService::NAME),
    );
}

fn default_serve_phase(plan: &mut AssemblyPlan) {
    // serve_until 先挂对话运行时与权限栈，再进入 serve_inner 的 HTTP 与接入装配。
    plan.push(
        service::<AgentRuntimeService>(Batch::Orchestration)
            .requires(SessionStateService::NAME)
            .requires(ContextService::NAME)
            .requires(SessionService::NAME)
            .requires(ContextAttachmentsService::NAME)
            .requires(ToolRuntimeService::NAME),
    );
    // 权限插件发布 session-controller 与 agent-coordination 的可选依赖，必须先于
    // 二者挂载。权限评估自身只依赖核心配置（可选），这里不重复声明模型路径依赖。
    plan.push(
        service::<SessionPermissionModeService>(Batch::Domain)
            .provides(SessionPermissionModeSwitchService::NAME)
            .provides(SessionPermissionModeQueryService::NAME)
            .provides(EditPermissionRulesService::NAME)
            .provides(AdditionalDirectoriesService::NAME)
            .provides(SessionDirectoryScopeService::NAME)
            .requires(ConfigSchemaRegistry::NAME)
            .requires(SettingsProvider::NAME)
            .requires(SettingsWriter::NAME)
            .requires(SessionService::NAME)
            .requires(SessionMetaService::NAME)
            .requires(ToolRuntimeService::NAME),
    );
    plan.push(service::<SandboxRuntimeService>(Batch::Domain));
    plan.push(
        PlanEntry::new("codeagent.sandbox.orchestration", Batch::Domain)
            .requires(SettingsProvider::NAME)
            .requires(SessionDirectoryScopeService::NAME)
            .requires(SandboxRuntimeService::NAME),
    );
    plan.push(
        service::<PermissionApprovalService>(Batch::Domain)
            .provides(PendingPermissionAsksService::NAME)
            .requires(ConfigSchemaRegistry::NAME)
            .requires(SettingsProvider::NAME)
            .requires(SettingsWriter::NAME)
            .requires(SessionPermissionModeService::NAME)
            .requires(EditPermissionRulesService::NAME),
    );
    plan.push(
        service::<ExplainPermissionService>(Batch::Domain)
            .requires(PermissionApprovalService::NAME)
            .requires(SettingsProvider::NAME),
    );
    // session-revert 把 AgentRuntimeService 声明为可选依赖，必须在对话运行时之后。
    plan.push(
        service::<SessionRevertService>(Batch::Domain)
            .requires(SessionService::NAME)
            .requires(SessionHistoryService::NAME)
            .requires(TranscriptService::NAME)
            .requires(AgentRuntimeService::NAME)
            .requires(CompactService::NAME)
            .requires(HttpServerService::NAME),
    );
    // task-list 的可选依赖（Hooks 与 FeatureFlagSdk）在 open 阶段发布，因此它被
    // 推迟到 serve 阶段挂载。
    plan.push(
        PlanEntry::new("codeagent.tools.task-list", Batch::Domain)
            .provides("codeagent.tasks.list")
            .requires(ToolRuntimeService::NAME)
            .requires(CodeAgentHooksService::NAME)
            .requires(FeatureFlagSdk::NAME),
    );
    // subagent 发布 SubagentMetadataService；session-controller 把它声明为可选依赖，
    // 所以派发插件先于会话控制器挂载。两个协同插件之间没有相互依赖。可选服务
    // （选模、会话 worktree）不写进 requires：计划只收敛必需依赖。
    plan.push(
        service::<SubagentService>(Batch::Orchestration)
            .provides(SubagentMetadataService::NAME)
            .requires(ToolRuntimeService::NAME)
            .requires(AgentRuntimeService::NAME)
            .requires(SessionService::NAME)
            .requires(SubagentCatalogService::NAME)
            .requires(FileSystemService::NAME)
            .requires(HttpServerService::NAME)
            .requires(TaskJobsService::NAME),
    );
    plan.push(
        service::<AgentTeamService>(Batch::Orchestration)
            .requires(ToolRuntimeService::NAME)
            .requires(AgentRuntimeService::NAME)
            .requires(SessionService::NAME)
            .requires(SessionMetaService::NAME)
            .requires(FileSystemService::NAME)
            .requires(StorageService::NAME)
            .requires(HttpServerService::NAME)
            .requires(TaskJobsService::NAME)
            .requires(ContextAttachmentsService::NAME)
            .requires(SessionPermissionModeSwitchService::NAME)
            .requires(SessionPermissionModeQueryService::NAME)
            .requires(PendingPermissionAsksService::NAME)
            .requires(FeatureFlagSdk::NAME),
    );
    plan.push(
        PlanEntry::new(
            codeagent_plugin_session_controller::PLUGIN_ID,
            Batch::Orchestration,
        )
        .requires(HttpServerService::NAME)
        .requires(AgentRuntimeService::NAME)
        .requires(SessionService::NAME)
        .requires(SessionStateService::NAME)
        .requires(SessionMetaCwdService::NAME)
        .requires(SubagentCatalogService::NAME)
        .requires(SessionPermissionModeSwitchService::NAME)
        .requires(SessionPermissionModeQueryService::NAME)
        .requires(SessionMetaTitleService::NAME)
        .requires(SessionMetaTagService::NAME)
        .requires(SessionArchiveService::NAME)
        .requires(SessionMetaService::NAME)
        .requires(SubagentMetadataService::NAME)
        .requires(ContextService::NAME),
    );
    plan.push(
        PlanEntry::new("session-prompt-history", Batch::Orchestration)
            .requires(HttpServerService::NAME),
    );

    // serve_inner 的服务与接入装配。依赖待补全。
    plan.push(service::<FileMaintenanceService>(Batch::Orchestration));
    plan.push(service::<PrimaryWatchService>(Batch::Infrastructure));
    plan.push(service::<MaintenanceControl>(Batch::Orchestration));
    plan.push(service::<CorePrimitivesService>(Batch::Infrastructure));
    plan.push(service::<PluginFrameworkService>(Batch::Infrastructure));
    plan.push(service::<DebugSessionsService>(Batch::Orchestration));
    plan.push(service::<CliCommandsService>(Batch::Orchestration));
    plan.push(service::<ContextPromptOptimizeService>(Batch::Domain));
    plan.push(service::<ContextPromptSuggestionService>(Batch::Domain));
    plan.push(service::<ContextRecapService>(Batch::Domain));
    plan.push(service::<ContextBtwService>(Batch::Domain));
    plan.push(PlanEntry::new("session-statusline", Batch::Domain));
    plan.push(service::<GoalServiceHandle>(Batch::Orchestration));
    plan.push(
        PlanEntry::new("codeagent.event-http", Batch::Orchestration)
            .requires(HttpServerService::NAME),
    );
}

fn service<S: Service>(batch: Batch) -> PlanEntry {
    PlanEntry::new(S::NAME, batch).provides(S::NAME)
}
