//! 装配可写服务的运行插件，并复用已恢复的应用状态和配置发布源。
use super::builtin_runtime::{BuiltinRuntime, PlanRuntime, execute_segment};
use super::snapshot_worker::{SnapshotCapturePlugin, SnapshotCaptureService};
use crate::approval::store::{RuntimeApprovalPlugin, RuntimeApprovalService};
use crate::mock_runtime::application::{AppPlugin, AppService};
use crate::mock_runtime::recovery::{RecoveryPlugin, RecoveryService};
use crate::observability::storage_metrics::StorageTelemetryService;
use crate::observability::tool_metrics::ToolTelemetryService;
use crate::persistence::{TurnLifecyclePlugin, TurnLifecycleService};
use crate::{
    ServerState,
    notifications::{NotificationPlugin, NotificationService},
    side_effects::EffectLedgerService,
    turn_runner::{TurnContextPlugin, TurnContextService},
    turns::{TurnAdmissionPlugin, TurnAdmissionService},
};
use agent_runtime_contracts::services::AgentRuntimeService;
use agent_team_contracts::AgentTeamService;
use codeagent_plugin_configuration_and_feature_flags::{
    FeatureFlagsPlugin, ProfilePlugin, ProfileService, PublishedProfile,
    feature_flags::config_from_process,
};
use codeagent_plugin_environment_management::EnvironmentProvider;
use codeagent_plugin_extension_context::ExtensionContextPlugin;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginInventoryPlugin, PluginInventoryService, PluginInventorySource,
    PluginManagerPlugin, PluginManagerService, TrustedKeyRing,
};
use codeagent_plugin_git::{GitPlugin, GitPluginConfig};
use codeagent_plugin_lightweight_memory_monitor::{
    LightweightMemoryMonitorPlugin, MemoryMonitorConfig,
};
use codeagent_plugin_memory_management::memory_agents::{MemoryAgentsConfig, MemoryAgentsPlugin};
use codeagent_plugin_memory_management::memory_auto_experience::{
    AutoExperienceConfig, MemoryAutoExperiencePlugin,
};
use codeagent_plugin_memory_management::memory_auto_workspace::{
    AutoWorkspaceConfig, MemoryAutoWorkspacePlugin,
};
use codeagent_plugin_memory_management::memory_dream::{DreamConfig, MemoryDreamPlugin};
use codeagent_plugin_memory_management::memory_eliminate::MemoryEliminatePlugin;
use codeagent_plugin_memory_management::memory_experience::{
    MemoryExperienceConfig, MemoryExperiencePlugin,
};
use codeagent_plugin_memory_management::memory_global::{MemoryGlobalConfig, MemoryGlobalPlugin};
use codeagent_plugin_memory_management::memory_index::MemoryIndexPlugin;
use codeagent_plugin_memory_management::memory_index_fts5::MemoryIndexFts5Plugin;
use codeagent_plugin_memory_management::memory_migration::{
    MemoryMigrationConfig, MemoryMigrationPlugin,
};
use codeagent_plugin_memory_management::memory_rules::{MemoryRulesConfig, MemoryRulesPlugin};
use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsPlugin};
use codeagent_plugin_memory_management::memory_workspace::MemoryWorkspacePlugin;
use codeagent_plugin_plugin_management::{PluginConfig, PluginManagementPlugin};
use codeagent_plugin_sandbox_isolation::executor::{ExecutorPlugin, ExecutorService};
use codeagent_plugin_sandbox_isolation::wasm_host::{WasiHostPlugin, WasiHostService, WasmLimits};
use codeagent_plugin_sandbox_isolation::worker_host::{WorkerHostPlugin, WorkerHostService};
use codeagent_plugin_session_management::codeagent::context_history_prune::PressureThresholds;
use codeagent_plugin_session_management::codeagent::context_token_meter::ContextTokenMeter;
use codeagent_plugin_session_management::codeagent::file_backup::FileBackupConfig;
use codeagent_plugin_session_management::codeagent::session::config::SessionConfig;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::session_worktree::SessionWorktree;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::JsonlStoreConfig;
use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_auto::CompactAutoPlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_llm::CompactLlmPlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_prepare::CompactPreparePlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_range::{
    CompactRangeConfig, CompactRangePlugin,
};
use codeagent_plugin_session_management::plugin::codeagent::compact_reactive::CompactReactivePlugin;
use codeagent_plugin_session_management::plugin::codeagent::context::{
    ContextPlugin, ContextPluginConfig,
};
use codeagent_plugin_session_management::plugin::codeagent::context_attachments::ContextAttachmentsPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_btw::ContextBtwPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_dtb::ContextDtbPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_history_prune::ContextHistoryPrunePlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_loopdetect::ContextLoopdetectPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_persist::ContextPersistPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt::ContextPromptPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt_optimize::ContextPromptOptimizePlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt_suggestion::ContextPromptSuggestionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_recap::ContextRecapPlugin;
use codeagent_plugin_session_management::plugin::codeagent::file_backup::FileBackupPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session::{
    SessionDirectoryLookup, SessionPlugin,
};
use codeagent_plugin_session_management::plugin::codeagent::session_archive::{
    SessionArchiveConfig, SessionArchivePlugin,
};
use codeagent_plugin_session_management::plugin::codeagent::session_export::SessionExportPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_fork::SessionForkPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_history::SessionHistoryPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_media::{
    SessionMediaConfig, SessionMediaPlugin,
};
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_cwd::SessionMetaCwdPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_gitbranch::SessionMetaGitBranchPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_tag::SessionMetaTagPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_title::SessionMetaTitlePlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_usage::SessionMetaUsagePlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_revert::SessionRevertPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_statusline::SessionStatuslinePlugin;
use codeagent_plugin_session_management::plugin::codeagent::transcript_jsonl::TranscriptJsonl;
use codeagent_plugin_session_management::storage::SessionDeletionFence;
use codeagent_plugin_session_management::turn_storage::EffectLedgerPlugin;
use codeagent_plugin_session_management::turn_storage::SqliteTurnAdmissionService;
use codeagent_plugin_session_state::SessionStatePlugin;
use codeagent_plugin_skill_management::{CommandConfig, SkillConfig, SkillPlugin, SkillToolConfig};
use codeagent_plugin_slash_command::SlashCommandPlugin;
use codeagent_plugin_subagent_management::{SubagentConfig, SubagentManagementPlugin};
use codeagent_plugin_task_jobs::plugin::jobs::{
    TaskJobsPlugin, TaskJobsPluginConfig, TaskJobsService, TaskNotification,
    TaskNotificationProperties, TaskProgress, TaskProgressProperties, TaskStarted,
    TaskStartedProperties,
};
use codeagent_plugin_tool_ask_user::{
    AskUserQuestionConfig, AskUserQuestionService, AskUserQuestionToolPlugin, PendingQuestionStore,
};
use codeagent_plugin_tool_task::{TaskToolConfig, TaskToolPlugin, TaskToolService};
use codeagent_plugin_tool_worktree::{WorktreeToolConfig, WorktreeToolPlugin, WorktreeToolService};
use codeagent_plugin_workspace_management::{WorkspaceConfig, WorkspacePlugin, WorkspaceService};
use configuration_and_feature_flags_contracts::services::feature_flags::FeatureFlagSdk;
use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::context_dtb::DynamicTurnConfig;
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
use context_management_contracts::session::service::{
    FileBackupService, SessionArchiveService, SessionHistoryService, SessionMediaService,
    SessionMetaCwdService, SessionMetaService, SessionMetaTagService, SessionMetaTitleService,
    SessionRevertService, SessionService, SessionWorktreeService,
};
use context_management_contracts::session_management::service::compact::{
    CompactAutoService, CompactLlmService, CompactPrepareService, CompactRangeService,
    CompactReactiveService, CompactService,
};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_rs::{DispatchError, FiberState, Service};
use core_contracts::PluginId;
use fs_contracts::services::FileSystemService;
use git_contracts::GitService;
use lightweight_memory_monitor_contracts::services::MemorySamplingService;
use mcp_contracts::McpService;
use plugin_management_contracts::PluginManagementService;
use session_state_contracts::SessionStateService;
use skill_command_contracts::{SkillCatalogService, SlashCommandRegistryService};
use std::{collections::HashMap, io, path::Path, sync::Arc, time::Duration};
use subagent_contracts::SubagentService;
use subagent_management_contracts::SubagentCatalogService;
use task_jobs_contracts::{JobEvent, JobEventType};

mod extension_sidecar;
mod extension_sidecar_sdk;
mod file_system;
mod storage;
mod task_event_envelope;
mod tool_runtime;
mod tools;
pub(crate) use tool_runtime::ToolRuntimeHandle;
pub(crate) use tools::ToolAssembly;

/// 挂载技能与命令对外入口的插件，按挂载顺序记录，退役时倒序卸载。
///
/// 这里是上下文注入（把可用资产清单放进每次请求）的接线点。它依赖斜杠
/// 注册表、技能目录和命令目录，所以必须在它们之后挂载。模型所用的 `Skill`
/// 工具和 `skill_search` 工具由技能插件自己登记，见挂载技能目录的地方。
#[derive(Clone, Debug, Default)]
pub(crate) struct SkillCommandAssembly {
    mounted: Vec<PluginId>,
}

/// 挂载上下文注入。调用方保证斜杠注册表和两个目录都已发布。
async fn mount_skill_command(runtime: &mut BuiltinRuntime) -> io::Result<SkillCommandAssembly> {
    let mut assembly = SkillCommandAssembly::default();
    runtime
        .mount(
            PluginId::from(codeagent_plugin_extension_context::PLUGIN_ID),
            ExtensionContextPlugin,
            (),
        )
        .await?;
    assembly.mounted.push(PluginId::from(
        codeagent_plugin_extension_context::PLUGIN_ID,
    ));
    Ok(assembly)
}

async fn retire_skill_command(
    runtime: &mut BuiltinRuntime,
    assembly: SkillCommandAssembly,
) -> io::Result<()> {
    for id in assembly.mounted.into_iter().rev() {
        runtime
            .unmount(&id)
            .await
            .map_err(|error| io::Error::other(format!("unmount {}: {error}", id.as_str())))?;
    }
    Ok(())
}

fn nonzero(value: usize) -> std::num::NonZeroUsize {
    std::num::NonZeroUsize::new(value).expect("nonzero limit")
}

#[derive(Default)]
pub(super) struct RuntimeMounts {
    tools: Option<ToolAssembly>,
    // Executor views hold weak references. Keep the pool alive through retirement.
    subprocess_host: Option<Arc<codeagent_plugin_local_subprocess_executor::LocalSubprocessHost>>,
    skill_commands: Option<SkillCommandAssembly>,
}

pub(super) async fn mount(
    runtime: &mut BuiltinRuntime,
    state: &mut ServerState,
    mounts: &mut RuntimeMounts,
    profile: Option<PublishedProfile>,
    data_dir: &Path,
    _deletion_fence: SessionDeletionFence,
    acp_session_root: Option<&Path>,
    flag_settings_path: Option<&Path>,
    mcp_startup: codeagent_plugin_mcp::McpStartup,
    feature_flags: Option<super::startup::FeatureFlagStartupFactory>,
    flag_replacement: Option<Box<dyn core_bootstrap_plan::HostMount>>,
    skill_replacement: Option<Box<dyn core_bootstrap_plan::HostMount>>,
    package_trust: Option<TrustedKeyRing>,
) -> io::Result<()> {
    super::builtin_runtime::mount_environment_and_observers(runtime).await?;
    // perf 监控先于工具装配：PerfRecorderService 供工具/模型/存储桥接解析；
    // HTTP 路由在插件 apply 里登记（HttpServerService 已先行挂载）。
    // perf 是可选诊断能力：配置读取失败回退默认值，挂载失败不阻断宿主。
    let perf_config = codeagent_plugin_perf_monitor::PerfConfig::from_environment(data_dir)
        .unwrap_or_else(|error| {
            tracing::warn!(
                target: crate::observability::LOCAL_PLUGIN_TARGET,
                "perf monitor falls back to the default configuration: {error}"
            );
            codeagent_plugin_perf_monitor::PerfConfig::default()
        });
    let perf_id = core_contracts::PluginId::from("perf_monitor");
    match runtime
        .mount(
            perf_id.clone(),
            codeagent_plugin_perf_monitor::PerfMonitorPlugin,
            perf_config,
        )
        .await
    {
        Ok(cordis_rs::FiberState::Active) => {}
        outcome => {
            // perf 是可选诊断：挂载失败或未激活只降级（无五条 perf 路由），不阻断宿主。
            let _ = runtime.unmount(&perf_id).await;
            tracing::warn!(
                target: crate::observability::LOCAL_PLUGIN_TARGET,
                "perf monitor plugin is unavailable; perf endpoints are not registered"
            );
            let _ = outcome;
        }
    }
    let tool_cwd = profile
        .as_ref()
        .and_then(|p| p.current().profile.fs.cwd.clone())
        .unwrap_or(std::env::current_dir()?);
    if let Some(profile) = profile {
        let snapshot = profile.current();
        runtime
            .mount_service::<_, ProfileService>(ProfilePlugin::new(), profile)
            .await?;
        file_system::mount(runtime, &snapshot.profile).await?;
    }
    let storage_service = storage::mount(runtime).await?;
    state.tool_runtime = Some(Arc::new(
        tool_runtime::mount_with_recovery(runtime, state.host.execution_recovery.clone()).await?,
    ));
    // 特性开关先于工具装配发布：task-list 工具把它声明为可选依赖，提供方晚于
    // 消费方挂载会让运行内核重启已经 Active 的工具插件。
    if let Some(replacement) = flag_replacement {
        super::host_assembly::run_host_mount(replacement, runtime, data_dir).await?;
        runtime
            .context()
            .get::<FeatureFlagSdk>()
            .map_err(io::Error::other)?;
    } else {
        let feature_flags =
            feature_flags.map_or_else(super::FeatureFlagStartup::default, |factory| factory());
        let mut config = config_from_process(crate::build_info::PRODUCT_VERSION);
        config.provider = feature_flags.provider;
        config.refresh_interval = feature_flags.refresh_interval.or(config.refresh_interval);
        runtime
            .mount_service::<_, FeatureFlagSdk>(FeatureFlagsPlugin, config)
            .await?;
    }
    // 注册表先于工具装配：Bash 的后台入口要拿到端口，工具才对外承诺该参数。
    let jobs_context = runtime.context();
    let task_jobs = runtime
        .mount_service::<_, TaskJobsService>(
            TaskJobsPlugin,
            TaskJobsPluginConfig {
                activity: state.host.job_activity.clone(),
                enabled: true,
                max_running_per_session: 10,
                output_limit: 5 * 1024 * 1024 * 1024,
                termination_grace: Duration::from_secs(5),
                output_root: data_dir.join("task-outputs"),
                events: Arc::new(move |event: JobEvent| {
                    emit_task_event(&jobs_context, &event);
                }),
            },
        )
        .await?;
    let jobs_registry = state
        .task_jobs()
        .unwrap_or_else(|| task_jobs.clone())
        .registry()
        .clone();
    let asset_data_dir = acp_session_root.unwrap_or(data_dir);
    let (assembly, subprocess_host) = tools::mount(
        runtime,
        state.tool_runtime.as_ref().expect("tool runtime"),
        &tool_cwd,
        Some(jobs_registry),
        data_dir,
        asset_data_dir,
        Some(storage_service),
        flag_settings_path,
        mcp_startup,
        state.host.execution_recovery.as_ref(),
    )
    .await?;
    mounts.tools = Some(assembly);
    mounts.subprocess_host = Some(subprocess_host);
    // MCP 客户端在 tools::mount 内紧随子进程执行器挂载：它把服务器的工具登记到
    // 工具运行时，且必须先于消费它的 codeagent.tool.mcp.resources 上线。管理接口
    // 由 MCP 插件自己登记，宿主不再保存服务句柄。
    runtime
        .mount_service::<_, GitService>(GitPlugin, GitPluginConfig::default())
        .await?;
    mount_context(runtime, state, data_dir, asset_data_dir).await?;
    if runtime
        .mount_service::<_, cac_llm_contracts::services::RequestLog>(
            codeagent_plugin_cac_llm::LlmRequestPlugin,
            codeagent_plugin_cac_llm::LlmRequestPlugin::enabled_from_env(),
        )
        .await
        .is_err()
    {
        tracing::warn!("model request recorder is unavailable");
    }
    let storage = runtime
        .service::<codeagent_plugin_session_management::storage::SqliteStore>()
        .map_err(io::Error::other)?;
    // Slash-command registry first: skill/command plugins register `/<name>`
    // into it while applying.
    runtime
        .mount_service::<_, SlashCommandRegistryService>(SlashCommandPlugin, ())
        .await?;
    // 工具运行时在上方已经挂载：把宿主签发的根 scope 交给技能插件，它在发布
    // 目录时登记 `Skill` 工具，以及开启技能搜索时的 `skill_search` 工具。
    // 技能插件可以被产品宿主整体替换，替代实现须发布技能目录。命令目录也由
    // 技能插件提供（配置带有命令目录时它再发布 `CommandCatalogService`），所以
    // 替换之后命令目录一并由替代实现提供，宿主不再单独挂载命令目录。
    if let Some(replacement) = skill_replacement {
        super::host_assembly::mount_selected_replacement(
            SkillCatalogService::NAME,
            replacement,
            runtime,
            data_dir,
        )
        .await?;
    } else {
        let tool_authority = &state.tool_runtime.as_ref().expect("tool runtime").authority;
        // 工作目录只用来定位项目级命令。解析不出它时只停用项目级来源，
        // 不能让整段装配失败：后面还有会话、Turn 等服务要在这里挂载。
        let command_config = match std::env::current_dir() {
            Ok(cwd) => CommandConfig::for_data_dir(asset_data_dir, &cwd),
            Err(error) => {
                tracing::warn!(
                    { "error.type" = crate::service::io_error_type(&error) },
                    "current directory unavailable; project-level commands are disabled"
                );
                CommandConfig::without_project_root_for_data_dir(asset_data_dir)
            }
        };
        let skill_config = SkillConfig::for_data_dir(asset_data_dir)
            .with_tool(SkillToolConfig::from_authority(tool_authority))
            .with_commands(command_config);
        runtime
            .mount_service::<_, SkillCatalogService>(SkillPlugin, skill_config)
            .await?;
    }
    // 子代理定义目录只读取定义文件，不依赖其他插件。项目级目录同样来自
    // 当前工作目录；解析不出时只停用项目级来源。
    let subagent_config = match std::env::current_dir() {
        Ok(cwd) => SubagentConfig::for_data_dir(asset_data_dir, &cwd),
        Err(error) => {
            tracing::warn!(
                { "error.type" = crate::service::io_error_type(&error) },
                "current directory unavailable; project-level subagent definitions are disabled"
            );
            SubagentConfig::without_project_root_for_data_dir(asset_data_dir)
        }
    };
    runtime
        .mount_service::<_, SubagentCatalogService>(SubagentManagementPlugin, subagent_config)
        .await?;
    // 目录型 Agent 插件的管理放在三个扩展目录之后挂载：它向这三个目录登记
    // 已启用的插件携带的技能、命令和子代理。安装记录、市场和缓存的根目录取自
    // 环境变量或者用户主目录。解析不出当前目录时本进程不提供插件管理。
    match PluginConfig::from_env() {
        Ok(plugin_config) => {
            runtime
                .mount_service::<_, PluginManagementService>(PluginManagementPlugin, plugin_config)
                .await?;
        }
        Err(_) => {
            tracing::warn!(
                { "error.type" = "plugin_config_unavailable" },
                "plugin management is not mounted"
            );
        }
    }
    // 斜杠注册表和两个目录此时都已发布，可以挂载依赖它们的上下文注入。
    let assembly = mount_skill_command(runtime).await?;
    mounts.skill_commands = Some(assembly);
    runtime
        .mount_service::<_, NotificationService>(NotificationPlugin, storage.clone())
        .await?;
    runtime
        .mount_service::<_, TurnLifecycleService>(TurnLifecyclePlugin, storage.clone())
        .await?;
    let approval = runtime
        .mount_service::<_, RuntimeApprovalService>(RuntimeApprovalPlugin, storage.clone())
        .await?;
    state.bind_runtime_approval(approval);
    // 问答与审批一样只在进程内保存待答复状态：等待方随进程消失，重启后不存在
    // 仍然可答复的卡片。提问、答复与拒绝经宿主事件总线通知客户端。
    runtime
        .mount_service::<_, AskUserQuestionService>(
            AskUserQuestionToolPlugin,
            AskUserQuestionConfig {
                store: PendingQuestionStore::new(),
                // 提问的归属由装配方给出，与文件、Shell 工具的工作目录一样不取自
                // 调用上下文：客户端按目录收敛待答复卡片，按所有者校验归属。
                // 所有者与本机启动者在 HTTP 侧的身份一致。
                origin: codeagent_plugin_tool_ask_user::QuestionOrigin {
                    directory: tool_cwd.to_string_lossy().into_owned(),
                    owner_id: "local-user".to_owned(),
                },
                // 工具运行时在上方已经挂载：按设计把工具静态登记到同一个根作用域，
                // 模型侧才能发现并调用它；插件退役时由 effect 代次一并注销。
                tool_scope: state
                    .tool_runtime
                    .as_ref()
                    .map(|tools| tools.authority.root_scope()),
                // 启用门控的结论由接入层给出：ACP 客户端未声明表单交互能力时关闭。
                // 非 ACP 接入没有这个约束，默认启用。
                ..AskUserQuestionConfig::default()
            },
        )
        .await?;
    // 任务工具是独立的 L2：只依赖注册表端口，由它自己向工具运行时登记。
    runtime
        .mount_service::<_, TaskToolService>(
            TaskToolPlugin,
            TaskToolConfig {
                jobs: state
                    .task_jobs()
                    .unwrap_or_else(|| task_jobs.clone())
                    .registry()
                    .clone(),
                tool_scope: state
                    .tool_runtime
                    .as_ref()
                    .map(|tools| tools.authority.root_scope()),
            },
        )
        .await?;
    // `tool_worktree` registers EnterWorktree/ExitWorktree on ToolRuntimeService,
    // delegating to SessionWorktreeService (mounted inside mount_context).
    runtime
        .mount_service::<_, WorktreeToolService>(
            WorktreeToolPlugin,
            WorktreeToolConfig {
                tool_scope: state
                    .tool_runtime
                    .as_ref()
                    .map(|tools| tools.authority.root_scope()),
            },
        )
        .await?;
    runtime
        .mount_service::<_, EffectLedgerService>(EffectLedgerPlugin, storage.clone())
        .await?;
    runtime
        .mount_service::<_, SqliteTurnAdmissionService>(TurnAdmissionPlugin, storage.clone())
        .await?;
    runtime
        .mount_service::<_, TurnContextService>(TurnContextPlugin, storage.clone())
        .await?;
    runtime
        .mount_service::<_, SnapshotCaptureService>(SnapshotCapturePlugin, storage)
        .await?;
    runtime
        .mount_service::<_, PluginManagerService>(PluginManagerPlugin, HostCompatibility::default())
        .await?;
    // 清单路由由扩展管理插件自己登记；信任根缺席时仍挂载插件并报告未配置。
    let inventory = package_trust
        .map(|trust| PluginInventorySource::open(data_dir, trust))
        .transpose()
        .map_err(|error| {
            io::Error::new(error.kind(), "could not open installed plugin inventory")
        })?;
    runtime
        .mount_service::<_, PluginInventoryService>(PluginInventoryPlugin, inventory)
        .await?;
    runtime
        .mount_service::<_, WorkerHostService>(WorkerHostPlugin, ())
        .await?;
    runtime
        .mount_service::<_, ExecutorService>(ExecutorPlugin, ())
        .await?;
    runtime
        .mount_service::<_, WasiHostService>(WasiHostPlugin, WasmLimits::default())
        .await?;
    // 旧 SQLite 记忆链路已移除；默认装配只挂载新 memory-workspace 召回链路。
    Ok(())
}

/// 加载权限插件和审批插件：SDK 的权限接口、工具执行前的权限判断和"始终允许"都由它们提供。
/// 权限插件先加载，审批插件启动时会使用它发布的服务。
///
/// 两个插件都把模型服务声明为可选依赖，因此模型路径下必须在模型服务发布之后调用。本函数
/// 由 `mount_agent_runtime` 在 session-controller 与 agent-coordination 之前调用，让这两个
/// 消费方在首次激活时就能解析到权限服务；`serve_inner` 还会再调用一次，函数按权限服务
/// 是否在册做幂等保护。挂载时取得的服务实例也就是之后一直有效的实例。
pub(super) async fn mount_permissions(
    runtime: &mut BuiltinRuntime,
    state: &mut ServerState,
    data_dir: &Path,
) -> io::Result<()> {
    use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
    use codeagent_plugin_permission_approval::PermissionExplanationPlugin;
    use codeagent_plugin_permission_approval::contracts::services::permission_approval::{
        ExplainPermissionService, PermissionApprovalService,
    };

    // 本函数现在由 mount_agent_runtime 在 session-controller 之前调用；serve_inner 还会
    // 再调用一次。以权限栈最后发布的解释服务为标记，整套权限插件已经在册时直接返回，
    // 避免重复挂载同一个插件 ID。
    if runtime.context().get::<ExplainPermissionService>().is_ok() {
        return Ok(());
    }

    // 工具运行时已挂载时，把它的授权范围交给权限插件，权限插件据此登记 plan 模式的两个工具。
    let permission_config = codeagent_plugin_permission::PermissionConfig {
        tool_scope: state
            .tool_runtime
            .as_ref()
            .map(|handle| handle.authority.root_scope()),
        ..Default::default()
    };
    super::host_assembly::mount_serving_service::<_, SessionPermissionModeService>(
        runtime,
        data_dir,
        || {
            (
                codeagent_plugin_permission::PermissionEvaluatePlugin,
                permission_config,
            )
        },
    )
    .await?;
    // 沙箱执行插件始终挂载：进不进沙箱由业务插件按沙箱配置在每条命令创建进程时决定。业务插件依赖权限插件和执行插件发布的服务，所以放在它们之后。
    super::host_assembly::mount_serving_service::<
        _,
        sandbox_execution_contracts::SandboxRuntimeService,
    >(runtime, data_dir, || {
        (
            codeagent_plugin_hypershell::SandboxRuntimePlugin,
            codeagent_plugin_hypershell::SandboxRuntimeConfig {
                programs_directory: None,
                state_directory: None,
                poll_timeout_ms: 200,
                max_in_flight: nonzero(64),
                shutdown_grace: Duration::from_secs(10),
            },
        )
    })
    .await?;
    let slot = "codeagent.sandbox.orchestration";
    if let Some(mount) = super::host_assembly::take_serving_replacement(&runtime.context(), slot)? {
        super::host_assembly::mount_selected_replacement(slot, mount, runtime, data_dir).await?;
    } else {
        runtime
            .mount(
                PluginId::from(slot),
                codeagent_plugin_sandbox_orchestration::SandboxOrchestrationPlugin,
                codeagent_plugin_sandbox_orchestration::SandboxOrchestrationConfig {
                    // 后台命令的输出上限，与传给命令工具的值相同。
                    output_limit_bytes: nonzero(65_536),
                    max_in_flight: nonzero(64),
                },
            )
            .await?;
    }
    let interactive = runtime
        .service::<core_runtime_services::LaunchContextService>()
        .map_err(io::Error::other)?
        .is_interactive();
    // 内核 facade 开启时接入内核审批桥：审批请求仍由宿主审批服务登记和答复。
    let kernel_bridge = state.execution_host.agent_kernel_startup
        .facade_requested()
        .then(|| {
            Arc::new(core_bootstrap_agent_kernel::approval_bridge::ApprovalBridge {
                data_dir: data_dir.to_path_buf(),
                context: runtime.context().clone(),
                gateway: state.capability_gateway.clone(),
            }) as Arc<dyn codeagent_plugin_permission_approval::permission_approval::config::KernelApprovalBridge>
        });
    super::host_assembly::mount_serving_service::<_, PermissionApprovalService>(
        runtime,
        data_dir,
        || {
            (
                codeagent_plugin_permission_approval::PermissionApprovalPlugin,
                codeagent_plugin_permission_approval::ApprovalConfig {
                    interactive,
                    kernel_bridge,
                    ..Default::default()
                },
            )
        },
    )
    .await?;
    // 解释组件自己声明审批、配置和模型依赖；它的重建不影响审批请求。
    super::host_assembly::mount_serving_service::<_, ExplainPermissionService>(
        runtime,
        data_dir,
        || (PermissionExplanationPlugin, ()),
    )
    .await?;
    Ok(())
}

/// 挂载 context/session 组件栈：transcript -> meta -> session -> workspace -> media ->
/// token-meter -> context-persist -> ... -> prompt -> attachments -> context -> compact。
pub(super) async fn mount_context(
    runtime: &mut BuiltinRuntime,
    state: &mut ServerState,
    data_dir: &Path,
    session_root: &Path,
) -> io::Result<()> {
    // 会话转录落在数据根目录下的 `projects/`，session-meta 与 file-backup 也存放在这里。
    // ACP 宿主可以单独指定会话根目录；未指定时沿用服务数据根目录。
    let config_home = session_root.to_path_buf();
    runtime
        .mount_service::<_, TranscriptService>(Transcript::new(), ())
        .await?;
    let transcript_store = runtime
        .mount(
            PluginId::from("transcript-jsonl"),
            TranscriptJsonl,
            JsonlStoreConfig::new(config_home.clone()),
        )
        .await?;
    if transcript_store != FiberState::Active {
        return Err(io::Error::other(format!(
            "built-in plugin transcript-jsonl did not become active: {transcript_store:?}"
        )));
    }
    runtime
        .mount_service::<_, SessionMetaService>(
            SessionMetaPlugin,
            SessionMetaConfig {
                config_home: Some(config_home.clone()),
                db_path: None,
            },
        )
        .await?;
    runtime
        .mount_service::<_, SessionService>(
            SessionPlugin,
            SessionConfig {
                config_home: config_home.clone(),
                ..SessionConfig::from_env()
            },
        )
        .await?;
    // Workspace 登记是可有可无的能力：挂载失败只记录，不阻断其余服务启动。
    // 它必须先于 session-meta-cwd 与 session-worktree 发布：两者把 WorkspaceService
    // 声明为可选依赖，晚发布会触发重启。Workspace 自身要求 SessionService 已就绪。
    match runtime
        .mount_service::<_, WorkspaceService>(
            WorkspacePlugin,
            WorkspaceConfig {
                database_path: data_dir.join("workspace_management.db"),
                session_directory_source: None,
            },
        )
        .await
        .and_then(|_| {
            runtime
                .context()
                .get::<WorkspaceService>()
                .map_err(io::Error::other)
        }) {
        Ok(_) => {}
        Err(error) => {
            // 存储层的错误文本可能带出本机路径，这里只记录错误类别。
            tracing::warn!(
                target: "codeagent_workspace_management",
                error_kind = ?error.kind(),
                "workspace_management_unavailable"
            );
            runtime
                .unmount(&PluginId::from(WorkspaceService::NAME))
                .await?;
        }
    }
    // 会话媒体组件只依赖配置根目录：媒体落在 `{config_home}/projects/*/<sid>/media/`，与会话
    // 数据目录一致。它不消费会话服务，放在会话服务之后只为逻辑顺序。
    use codeagent_plugin_session_management::codeagent::session_media::SessionMediaWriter;
    let event_writer = SessionMediaWriter::default();
    runtime
        .mount_service::<_, SessionMediaService>(
            SessionMediaPlugin,
            SessionMediaConfig {
                event_writer: event_writer.clone(),
                config_home: config_home.clone(),
                enforce_interval: None,
            },
        )
        .await?;
    if let Some(bus) = state.sse_event_bus()
        && !bus.bind_artifacts(move |session, event, payload, limits| {
            super::media_content::project(&event_writer, session, event, payload, limits);
        })
    {
        return Err(std::io::Error::other("duplicate session media binding"));
    }
    // 计量服务先于 context-persist、附件插件与 context 插件发布：三者都把它声明为
    // 可选依赖，晚发布会触发重启。计量服务自身没有服务依赖，可以在这里安全发布。
    runtime
        .mount_service::<_, ContextTokenMeterService>(ContextTokenMeter::new(), ())
        .await?;
    // 工具结果落盘依赖会话媒体服务与计量服务：两者都是可选依赖，必须在
    // context-persist 之前发布，避免晚发布触发重启。它订阅 `PostToolUse`，并向
    // 媒体服务注册工具结果目录的 1 GiB 空间策略。
    runtime
        .mount_service::<_, ContextPersistService>(ContextPersistPlugin, ())
        .await?;
    // 分叉端点在自己的运行代次里注册 HTTP 路由，并把历史端口 `SessionForkService` 转发到
    // 会话插件；放在会话服务之后挂载，它解析 `SessionService` 才有值。
    runtime
        .mount(
            core_contracts::PluginId::from("codeagent.session-fork"),
            SessionForkPlugin,
            (),
        )
        .await?;
    let directories = runtime
        .context()
        .get::<SessionDirectoryLookup>()
        .map_err(io::Error::other)?;
    state.host.job_activity.protect_sessions(move |session| {
        directories
            .call(|owner, _| owner.protect_from_cleanup(session))
            .ok()
            .flatten()
    });
    // 工作目录切换由 session-meta-cwd 插件提供：它依赖会话与转录服务，
    // 而会话路由把它声明为必选依赖，所以必须在路由挂载之前发布。
    runtime
        .mount_service::<_, SessionMetaCwdService>(SessionMetaCwdPlugin, ())
        .await?;
    // 可逆行为历史 → 文件备份：两者按依赖顺序挂载。session-history 只在内存登记 effects、
    // 回退时合并各服务的 SQLite 查询；file-backup 注册 file 变更服务并订阅 `PostToolUse` /
    // `tool.execute.result`。session-revert 另由 `mount_agent_runtime` 在对话运行时发布后挂载。
    runtime
        .mount_service::<_, SessionHistoryService>(SessionHistoryPlugin, ())
        .await?;
    runtime
        .mount_service::<_, FileBackupService>(
            FileBackupPlugin,
            FileBackupConfig {
                db_path: Some(config_home.join("file_history.db")),
                // 备份根目录留空：插件按「显式配置 > 环境变量 > <数据库所在目录>/file-history」
                // 解析，最终落在 `<data-dir>/file-history`，与数据库同目录。
                backup_root: None,
            },
        )
        .await?;
    // 标题插件按创建请求里的 `title` 写入会话标题，并负责 AI 标题的门控；它依赖会话服务。
    runtime
        .mount_service::<_, SessionMetaTitleService>(SessionMetaTitlePlugin, ())
        .await?;
    // 标签插件是会话标签的唯一归属，并在 `pre/session-meta-change` 上拦截非法标签；它只依赖
    // session-meta。
    runtime
        .mount_service::<_, SessionMetaTagService>(SessionMetaTagPlugin, ())
        .await?;
    // 分支插件把会话工作目录的当前 git 分支写成会话元数据，供会话对象的 `gitBranch` 投影；
    // 它依赖会话与 session-meta，git 服务缺席时不探测、不写值，插件照常激活。
    runtime
        .mount(
            core_contracts::PluginId::from("codeagent.session-meta-gitbranch"),
            SessionMetaGitBranchPlugin,
            (),
        )
        .await?;
    // 用量元数据插件订阅会话用量更新，首轮记录静态上下文开销，供压缩后 token 推导复用。
    runtime
        .mount(
            core_contracts::PluginId::from("codeagent.session-meta-usage"),
            SessionMetaUsagePlugin,
            (),
        )
        .await?;
    // 归档插件提供归档、删除编排与过期清理，并注册删除会话的端点；它依赖会话服务与标签
    // 服务，把标题服务（删除前等待标题生成）与 HTTP 服务声明为可选依赖。
    runtime
        .mount_service::<_, SessionArchiveService>(
            SessionArchivePlugin,
            SessionArchiveConfig::default(),
        )
        .await?;
    // 导出插件把 v2 导出端点注册到当前运行代次：只经 transcript 读取，经会话与元数据服务解析
    // 输出目录与标题；它不发布服务，随插件代次注册和撤销。
    let session_export = runtime
        .mount(PluginId::from("session-export"), SessionExportPlugin, ())
        .await?;
    if session_export != FiberState::Active {
        return Err(io::Error::other(format!(
            "built-in plugin session-export did not become active: {session_export:?}"
        )));
    }
    runtime
        .mount_service::<_, SessionWorktreeService>(SessionWorktree, ())
        .await?;
    // 上下文提示与压缩段由默认装配声明驱动：顺序只来自 `default_plan.rs` 中的条目，
    // 动作表按插件 ID 索引，不写顺序。
    let plan = core_bootstrap_plan::default_plan::plan();
    let segment =
        core_bootstrap_plan::default_plan::context_compaction_segment(&plan).ok_or_else(|| {
            io::Error::other("the default plan does not declare the context and compaction segment")
        })?;
    let compact_range_tool_scope = state
        .tool_runtime
        .as_ref()
        .map(|tools| tools.authority.root_scope());
    let context_config = ContextPluginConfig::new(config_home.clone());
    let mut actions: core_bootstrap_plan::MountActions<PlanRuntime> = HashMap::new();
    actions.insert(
        PluginId::from(ContextPromptService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextPromptService>(ContextPromptPlugin, ())
                    .await?;
                Ok(())
            })
        }),
    );
    // 发送前历史裁剪：订阅 `pre/context` 旁路评估压力并投影旧工具结果（投影不落盘），
    // 并订阅 `compact/completed` 重置裁剪周期。它把计量服务声明为可选依赖，所以必须排在
    // 计量服务之后。TODO(context-history-prune): `pre/context` 的决策没有消息覆盖字段，
    // 投影结果暂时无法回写给发送链，只经服务 API 与遥测可见。
    actions.insert(
        PluginId::from(ContextHistoryPruneService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextHistoryPruneService>(
                        ContextHistoryPrunePlugin,
                        PressureThresholds::from_environment(),
                    )
                    .await?;
                Ok(())
            })
        }),
    );
    actions.insert(
        PluginId::from(ContextAttachmentsService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextAttachmentsService>(ContextAttachmentsPlugin, ())
                    .await?;
                Ok(())
            })
        }),
    );
    actions.insert(
        PluginId::from(ContextLoopdetectService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextLoopdetectService>(ContextLoopdetectPlugin, ())
                    .await?;
                Ok(())
            })
        }),
    );
    actions.insert(
        PluginId::from(ContextService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(move |runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextService>(ContextPlugin, context_config)
                    .await?;
                Ok(())
            })
        }),
    );
    actions.insert(
        PluginId::from(SessionStateService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, SessionStateService>(SessionStatePlugin, ())
                    .await?;
                Ok(())
            })
        }),
    );
    actions.insert(
        PluginId::from(CompactService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, CompactService>(CompactPlugin, ())
                    .await?;
                Ok(())
            })
        }),
    );
    // 区间压缩依赖会话（写入替换消息）与上下文（登记消息 id 适配器），并可选地把
    // `range-compress` 工具登记到工具运行时；小模型看不到 id 标签也无从调用工具，
    // 所以挂载点紧随上下文与 compact。
    actions.insert(
        PluginId::from(CompactRangeService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(move |runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, CompactRangeService>(
                        CompactRangePlugin,
                        CompactRangeConfig::from_env().with_tool_scope(compact_range_tool_scope),
                    )
                    .await?;
                Ok(())
            })
        }),
    );
    actions.insert(
        PluginId::from(CompactAutoService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, CompactAutoService>(
                        CompactAutoPlugin,
                        codeagent_plugin_session_management::codeagent::compact_auto::AutoCompactConfig::default(),
                    )
                    .await?;
                Ok(())
            })
        }),
    );
    // 响应式压缩与预备摘要只以 compact 服务为必需依赖；会话、计量与模型运行时是可选依赖，
    // 在各自晚于这里发布后由框架重启这两个插件。
    actions.insert(
        PluginId::from(CompactReactiveService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, CompactReactiveService>(CompactReactivePlugin, ())
                    .await?;
                Ok(())
            })
        }),
    );
    actions.insert(
        PluginId::from(CompactPrepareService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, CompactPrepareService>(CompactPreparePlugin, ())
                    .await?;
                Ok(())
            })
        }),
    );
    // 动态工具预算（context-dtb）只订阅四个 hook 事件、不依赖其他服务，配置默认关闭
    // （`DynamicTurnConfig::default().enabled == false`），因此挂载本身不改变既有行为。
    actions.insert(
        PluginId::from(ContextDtbService::NAME),
        core_bootstrap_plan::plan_executor::action::<PlanRuntime, _>(|runtime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextDtbService>(
                        ContextDtbPlugin,
                        DynamicTurnConfig::default(),
                    )
                    .await?;
                Ok(())
            })
        }),
    );
    execute_segment(runtime, segment, &mut actions).await?;
    // 记忆管理第一阶段插件：检索契约 → FTS5 → 公共统计 → 工作目录记忆。
    // 独立上下文栈测试可能未挂载 fs 插件；生产装配会先挂载 fs。
    if runtime.service::<FileSystemService>().is_ok() {
        runtime
            .mount_service::<_, MemoryIndexService>(MemoryIndexPlugin, ())
            .await?;
        let fts5_state = runtime
            .mount(
                PluginId::from("memory-index-fts5"),
                MemoryIndexFts5Plugin,
                (),
            )
            .await?;
        if fts5_state != FiberState::Active {
            return Err(io::Error::other(format!(
                "built-in plugin memory-index-fts5 did not become active: {fts5_state:?}"
            )));
        }
        runtime
            .mount_service::<_, MemoryStatsService>(MemoryStatsPlugin, MemoryStatsConfig::default())
            .await?;
        runtime
            .mount_service::<_, MemoryGlobalService>(
                MemoryGlobalPlugin,
                MemoryGlobalConfig::default(),
            )
            .await?;
        runtime
            .mount_service::<_, MemoryRulesService>(MemoryRulesPlugin, MemoryRulesConfig::default())
            .await?;
        runtime
            .mount_service::<_, MemoryWorkspaceService>(MemoryWorkspacePlugin, ())
            .await?;
        runtime
            .mount_service::<_, MemoryAgentsService>(
                MemoryAgentsPlugin,
                MemoryAgentsConfig::default(),
            )
            .await?;
        runtime
            .mount_service::<_, MemoryExperienceService>(
                MemoryExperiencePlugin,
                MemoryExperienceConfig::default(),
            )
            .await?;
        runtime
            .mount_service::<_, MemoryMigrationService>(
                MemoryMigrationPlugin,
                MemoryMigrationConfig,
            )
            .await?;
        // 记忆管理第三阶段：淘汰 → 自动工作目录提取 → 自动经验提取 → 定时整理。
        runtime
            .mount_service::<_, MemoryEliminateService>(MemoryEliminatePlugin, ())
            .await?;
        runtime
            .mount_service::<_, MemoryAutoWorkspaceService>(
                MemoryAutoWorkspacePlugin,
                AutoWorkspaceConfig::default(),
            )
            .await?;
        runtime
            .mount_service::<_, MemoryAutoExperienceService>(
                MemoryAutoExperiencePlugin,
                AutoExperienceConfig::default(),
            )
            .await?;
        runtime
            .mount_service::<_, MemoryDreamService>(MemoryDreamPlugin, DreamConfig::default())
            .await?;
    }
    Ok(())
}

/// 摘要引擎依赖模型运行时，必须在 `LlmRuntimeService` 发布之后再挂载。
pub(super) async fn mount_compact_llm(
    runtime: &mut BuiltinRuntime,
    acp_host: bool,
) -> io::Result<()> {
    if acp_host {
        // Publishing the model runtime can reactivate compact through its context dependency.
        let handle = runtime
            .mount_handle(
                PluginId::from(CompactLlmService::NAME),
                CompactLlmPlugin,
                (),
            )
            .await?;
        return tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut state = handle.ready().await.map_err(io::Error::other)?;
            while matches!(state.state, FiberState::Loading | FiberState::Pending) {
                state = handle
                    .wait_state(state.revision)
                    .await
                    .map_err(io::Error::other)?;
            }
            if state.state != FiberState::Active {
                return Err(io::Error::other(format!(
                    "ACP compact LLM startup ended in {:?}",
                    state.state
                )));
            }
            Ok(())
        })
        .await?;
    }
    mount_after_model::<_, CompactLlmService>(runtime, CompactLlmPlugin, ()).await
}

// 发布模型服务时，摘要与上下文服务可能正在重挂载。等待同一实例的状态变化，
// 避免把依赖短暂撤下当作启动失败，也不重复安装插件或提交用户输入。
async fn mount_after_model<P: cordis_rs::Plugin, S: Service>(
    runtime: &mut BuiltinRuntime,
    plugin: P,
    config: P::Config,
) -> io::Result<()> {
    let handle = runtime
        .mount_handle(PluginId::from(S::NAME), plugin, config)
        .await?;
    let mut snapshot = handle.state();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while matches!(snapshot.state, FiberState::Pending | FiberState::Loading) {
        snapshot = tokio::time::timeout_at(deadline, handle.wait_state(snapshot.revision))
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "timed out waiting for {} (missing dependencies: {:?})",
                        S::NAME,
                        snapshot.missing_dependencies
                    ),
                )
            })?
            .map_err(io::Error::other)?;
    }
    if snapshot.state != FiberState::Active {
        return Err(io::Error::other(format!(
            "built-in service {} did not become active (state: {:?}, missing dependencies: {:?})",
            S::NAME,
            snapshot.state,
            snapshot.missing_dependencies
        )));
    }
    runtime.context().get::<S>().map_err(io::Error::other)?;
    Ok(())
}

/// 在模型、权限与 HTTP 服务就绪后，按默认计划执行会话 HTTP 装配段。
pub(super) async fn mount_session_http(
    runtime: &mut BuiltinRuntime,
    data_dir: &Path,
) -> io::Result<()> {
    use core_bootstrap_plan::plan_executor::{MountActions, action};

    let plan = core_bootstrap_plan::default_plan::plan();
    let segment =
        core_bootstrap_plan::default_plan::session_http_segment(&plan).ok_or_else(|| {
            io::Error::other("the default plan does not declare the session HTTP segment")
        })?;
    let mut actions = MountActions::<PlanRuntime>::new();
    actions.insert(
        PluginId::from(ContextPromptOptimizeService::NAME),
        action(|runtime: &mut PlanRuntime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextPromptOptimizeService>(
                        ContextPromptOptimizePlugin,
                        (),
                    )
                    .await
                    .map(|_| ())
            })
        }),
    );
    actions.insert(
        PluginId::from(ContextPromptSuggestionService::NAME),
        action(|runtime: &mut PlanRuntime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextPromptSuggestionService>(
                        ContextPromptSuggestionPlugin,
                        (),
                    )
                    .await
                    .map(|_| ())
            })
        }),
    );
    actions.insert(
        PluginId::from(ContextRecapService::NAME),
        action(|runtime: &mut PlanRuntime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextRecapService>(ContextRecapPlugin, ())
                    .await
                    .map(|_| ())
            })
        }),
    );
    actions.insert(
        PluginId::from(ContextBtwService::NAME),
        action(|runtime: &mut PlanRuntime| {
            Box::pin(async move {
                runtime
                    .mount_service::<_, ContextBtwService>(ContextBtwPlugin, ())
                    .await
                    .map(|_| ())
            })
        }),
    );
    actions.insert(
        PluginId::from("session-statusline"),
        action(|runtime: &mut PlanRuntime| {
            Box::pin(async move {
                runtime
                    .mount(
                        PluginId::from("session-statusline"),
                        SessionStatuslinePlugin,
                        (),
                    )
                    .await
                    .map(|_| ())
            })
        }),
    );
    core_bootstrap_plan::plan_executor::select_actions(segment, &mut actions, |slot| {
        let replacement =
            super::host_assembly::take_serving_replacement(&runtime.context(), slot.as_str())?;
        Ok(replacement.map(|mount| {
            let slot = slot.to_string();
            let data_dir = data_dir.to_path_buf();
            action(move |runtime: &mut PlanRuntime| {
                Box::pin(async move {
                    super::host_assembly::mount_selected_replacement(
                        &slot,
                        mount,
                        &mut **runtime,
                        &data_dir,
                    )
                    .await
                })
            })
        }))
    })?;
    execute_segment(runtime, segment, &mut actions).await
}

/// 挂载可写服务使用的对话运行时：先发布宿主模型服务，再发布 Runtime 服务。
/// 未配置模型时 Loop 跳过模型请求；退役时由 Cordis 按代次撤销。
pub(super) async fn mount_v2(
    runtime: &mut BuiltinRuntime,
    data_dir: &Path,
    tool_runtime: Option<&ToolRuntimeHandle>,
) -> io::Result<Arc<AgentRuntimeService>> {
    let slot = AgentRuntimeService::NAME;
    if let Some(mount) = super::host_assembly::take_serving_replacement(&runtime.context(), slot)? {
        super::host_assembly::mount_selected_replacement(slot, mount, runtime, data_dir).await?;
    } else {
        mount_after_model::<_, AgentRuntimeService>(
            runtime,
            codeagent_plugin_agent_runtime::AgentRuntimePlugin,
            tool_runtime.map(|handle| handle.authority.clone()),
        )
        .await?;
    }
    runtime
        .service::<AgentRuntimeService>()
        .map_err(io::Error::other)
}

/// 挂载对话运行时和会话路由。必须在运行时依赖的模型服务发布之后调用：
/// 运行时把模型服务声明为代次依赖，后发布的模型服务会把它连带回收。
/// 会话路由在运行时之后挂载，自身不发布服务，随插件代次注册和撤销。
///
/// 运行时可能在模型服务上线后重新挂载；斜杠命令的会话命令入口在请求时
/// 经运行上下文解析当前代次，不缓存句柄。
pub(super) async fn mount_agent_runtime(
    runtime: &mut BuiltinRuntime,
    tool_runtime: Option<&ToolRuntimeHandle>,
    state: &mut ServerState,
    data_dir: &Path,
) -> io::Result<()> {
    let startup_runtime = if state.execution_host.agent_kernel_startup.facade_requested() {
        // PR-9 opt-in：facade 替代 v2 提供同一 AgentRuntimeService 槽（默认路径
        // 不变，v2 不退役）。本代次不挂载 v2 Runtime 插件，避免同槽双提供方；
        // 消费方（session-controller/agent-coordination）经同槽无改码消费 kernel。
        if state.execution_host.agent_kernel.is_none() {
            // 仅首次装配时创建，重绑模型时继续使用与 ToolPort 相同的登记簿。
            let call_contexts =
                Arc::new(core_bootstrap_agent_kernel::host_adapter::RunCallContexts::new());
            state.execution_host.agent_kernel_call_contexts = Some(Arc::clone(&call_contexts));
            let assembly = {
                // 生产装配：以 Tool Runtime 当前注册的全部工具作为内核固定清单，
                // 权限裁决仍由工具运行时原有流程负责（与 v2 一致）。
                let handle = tool_runtime.ok_or_else(|| {
                    io::Error::other("kernel facade requires the tool runtime to be mounted")
                })?;
                let catalog = runtime.service::<ToolCatalogService>().map_err(|error| {
                    io::Error::other(format!("kernel facade requires the tool catalog: {error}"))
                })?;
                core_bootstrap_agent_kernel::real_assembly(
                    data_dir,
                    &catalog,
                    Arc::clone(&handle.authority),
                    Arc::clone(&call_contexts),
                )?
            };
            let facts = assembly.facade_binding_facts()?;
            let activation = core_bootstrap_agent_kernel::mount(
                &mut super::KernelRuntimeHost(&mut *runtime),
                state.capability_gateway.clone(),
                data_dir,
                assembly,
            )
            .await?;
            state.execution_host.agent_kernel = Some(activation);
            // 主干不再把对话运行时服务存入状态：消费方按代次向运行时查询，无需在此保存。
            core_bootstrap_agent_kernel::mount_runtime_facade(
                &mut super::KernelRuntimeHost(&mut *runtime),
                facts,
                Arc::clone(&call_contexts),
            )
            .await?;
        } else {
            // 已在册：模型服务重新发布只会按代次重启 facade，不重复挂载。
            // 已在册：只确认服务仍在，不重复保存。
            runtime.service::<AgentRuntimeService>().map_err(|error| {
                io::Error::other(format!(
                    "kernel facade runtime service is unavailable: {error}"
                ))
            })?;
        }
        // facade 由内核自己的运行记录恢复，不能把 v2 认领当成新输入。
        None
    } else {
        let service = mount_v2(runtime, data_dir, tool_runtime).await?;
        // PR-6：开关开启时并行装配 AgentKernel 代次（不切流，v2 仍是唯一权威）。
        // 已在册时跳过：模型服务重新发布只会按代次重启内核，不重复挂载。
        if state.execution_host.agent_kernel_startup.enabled
            && state.execution_host.agent_kernel.is_none()
        {
            let assembly = core_bootstrap_agent_kernel::minimal_assembly(data_dir)?;
            let activation = core_bootstrap_agent_kernel::mount(
                &mut super::KernelRuntimeHost(&mut *runtime),
                state.capability_gateway.clone(),
                data_dir,
                assembly,
            )
            .await?;
            state.execution_host.agent_kernel = Some(activation);
        }
        Some(service)
    };
    // 权限插件发布 session-controller 与 agent-coordination 的可选依赖，必须先于二者挂载。
    mount_permissions(runtime, state, data_dir).await?;
    // session-revert 把 AgentRuntimeService 与 ModelSelector 声明为可选依赖，必须在
    // 对话运行时（或内核 facade）发布之后挂载。
    mount_session_revert(runtime, data_dir).await?;
    // task-list 的可选依赖在 open 阶段晚于工具装配发布，故推迟到 serve 阶段。
    if let Some(tools) = tool_runtime {
        tools::mount_task_list(runtime, tools, data_dir).await?;
    }
    // subagent 发布 SubagentMetadataService，agent_team 发布 AgentTeamService；session-controller
    // 把前者声明为可选依赖：先挂两个协同插件，再挂会话控制器。
    mount_subagent(runtime, tool_runtime, data_dir).await?;
    mount_agent_team(
        runtime,
        tool_runtime,
        data_dir,
        startup_runtime
            .as_deref()
            .filter(|_| state.host.execution_recovery.is_some()),
    )
    .await?;
    mount_session_controller(runtime, data_dir).await?;

    // 缺口②：协同工具（Agent/TeamCreate/TeamDelete/SendMessage）在 mount_agent_coordination
    // 注册，晚于 real_assembly 冻结内核固定目录。facade 模式下注册完成后以新代次重冻
    // 目录与绑定事实，把协同工具纳入内核固定 Run 目录（prepare_and_gate 不再拒绝）。
    if state.execution_host.agent_kernel_startup.facade_requested()
        && state.execution_host.agent_kernel.is_some()
        && let Some(tools) = tool_runtime
    {
        refreeze_kernel_catalog(runtime, state, tools, data_dir).await?;
    }

    // 采样默认关闭：不设置环境变量时只发布返回空的样本查询服务。
    runtime
        .mount_service::<_, MemorySamplingService>(
            LightweightMemoryMonitorPlugin::default(),
            MemoryMonitorConfig::default(),
        )
        .await?;

    extension_sidecar::mount_extension_sidecar(runtime, state, data_dir).await
}

pub(super) type PendingAgentRecovery = futures_util::future::BoxFuture<'static, io::Result<()>>;

/// Capture the final runtime once per serving boot. Rebinding a model must
/// never claim another attempt, nor should a failed listener start a turn.
pub(super) fn pending_agent_recovery(
    state: &ServerState,
) -> io::Result<Option<PendingAgentRecovery>> {
    let Some(journal) = state.host.execution_recovery.clone() else {
        return Ok(None);
    };
    let facade = state.execution_host.agent_kernel_startup.facade_requested();
    let Some(service) = state.agent_runtime() else {
        return Ok(None);
    };
    let sessions = state
        .session_service()
        .ok_or_else(|| io::Error::other("agent recovery requires a session service"))?;
    Ok(Some(Box::pin(async move {
        journal.reconcile_attachments(&sessions).await?;
        if facade {
            // 不能跨执行器重放旧任务，保留 v2 的恢复记录供原执行器认领。
            return Ok(());
        }
        journal.resume(&service).await
    })))
}

/// 协同工具注册后重冻内核固定目录：以含协同工具的新目录重建 ToolPort 与 facade 代次。
///
/// 协同插件必需 AgentRuntimeService（facade），而 facade 必需内核 active、内核必需
/// ToolPort，故首轮装配只能以不含协同工具的目录发布运行时槽；协同工具注册后再以新代次
/// 重冻目录（contract_freeze「变化时以新代次重建」）。ToolPort 与 facade 共享同一调用
/// 背景登记簿；内核因 ToolPort 重新发布按代次再激活，复用同一宿主上下文登记簿。
async fn refreeze_kernel_catalog(
    runtime: &mut BuiltinRuntime,
    state: &mut ServerState,
    tools: &ToolRuntimeHandle,
    data_dir: &Path,
) -> io::Result<()> {
    let Some(call_contexts) = state.execution_host.agent_kernel_call_contexts.clone() else {
        return Ok(());
    };
    let catalog = runtime.service::<ToolCatalogService>().map_err(|error| {
        io::Error::other(format!(
            "kernel catalog refreeze requires the tool catalog: {error}"
        ))
    })?;
    // 协同工具此刻已注册，新目录快照包含它们；据此重建固定目录与策略边界。
    let assembly = core_bootstrap_agent_kernel::real_assembly(
        data_dir,
        &catalog,
        Arc::clone(&tools.authority),
        Arc::clone(&call_contexts),
    )?;
    let facts = assembly.facade_binding_facts()?;
    // 撤销旧 facade 与内核代次（ToolPort/Policy/RunStore/Sink/Kernel），以新代次重建，
    // 使固定目录、策略 legacy 边界与绑定事实同步包含协同工具。
    runtime
        .unmount(&PluginId::from(AgentRuntimeService::NAME))
        .await?;
    if let Some(activation) = state.execution_host.agent_kernel.take() {
        core_bootstrap_agent_kernel::retire(
            &mut super::KernelRuntimeHost(&mut *runtime),
            activation,
        )
        .await?;
    }
    let activation = core_bootstrap_agent_kernel::mount(
        &mut super::KernelRuntimeHost(&mut *runtime),
        state.capability_gateway.clone(),
        data_dir,
        assembly,
    )
    .await?;
    state.execution_host.agent_kernel = Some(activation);
    // 与主干一致：对话运行时服务不存入状态，消费方按代次向运行时查询。
    core_bootstrap_agent_kernel::mount_runtime_facade(
        &mut super::KernelRuntimeHost(&mut *runtime),
        facts,
        call_contexts,
    )
    .await?;
    Ok(())
}

/// 挂载 session-revert。它的可选依赖包括 AgentRuntimeService 与 ModelSelector，
/// 必须在对话运行时（或内核 facade）以及模型路径下的选模服务发布之后调用。
async fn mount_session_revert(runtime: &mut BuiltinRuntime, data_dir: &Path) -> io::Result<()> {
    let slot = SessionRevertService::NAME;
    if let Some(replacement) =
        super::host_assembly::take_serving_replacement(&runtime.context(), slot)?
    {
        return super::host_assembly::mount_selected_replacement(
            slot,
            replacement,
            runtime,
            data_dir,
        )
        .await;
    }
    runtime
        .mount_service::<_, SessionRevertService>(SessionRevertPlugin, ())
        .await?;
    Ok(())
}

/// 挂载子代理派发插件：注册 `Agent` 与 `SendMessage` 两个工具，真实会话里的工具阶段才能
/// 派发子代理。
///
/// 依赖工具运行时、对话运行时、会话、定义目录、文件、HTTP 与任务注册表：这些都是
/// `mount`/`mount_context`/`mount_v2` 已发布的服务槽。工具运行时缺席时只记一条 WARN 并跳过
/// ——没有注册面的派发插件没有意义。已在册时直接返回：对话运行时因模型服务重新发布而再次挂载
/// 时，依赖它的本插件已按代次重启。
async fn mount_subagent(
    runtime: &mut BuiltinRuntime,
    tool_runtime: Option<&ToolRuntimeHandle>,
    data_dir: &Path,
) -> io::Result<()> {
    let Some(tools) = tool_runtime else {
        tracing::warn!("tool runtime is absent; the subagent dispatch plugin is not mounted");
        return Ok(());
    };
    if runtime.context().get::<SubagentService>().is_ok() {
        return Ok(());
    }
    super::host_assembly::mount_serving_service::<_, SubagentService>(runtime, data_dir, || {
        (
            codeagent_plugin_subagent::SubagentPlugin,
            codeagent_plugin_subagent::SubagentConfig {
                tool_authority: tools.authority.clone(),
                // 子代理元数据与派发台账都由会话服务回答父会话数据目录
                // （`SessionApi::get_session_data_dir`），配置里没有它们的路径。
                gates: codeagent_plugin_subagent::GateSettings::from_env(),
            },
        )
    })
    .await?;
    Ok(())
}

/// 挂载团队插件：注册 `TeamCreate`/`Teammate`/`TeamMessage`/`TeamDelete` 四个工具并发布
/// `AgentTeamService`，真实会话里的工具阶段才能派生团队成员。
///
/// 依赖工具运行时、对话运行时、会话与元数据、文件与存储服务：这些都是装配已发布的服务槽。
/// 文件服务缺席（没有工作区绑定）或工具运行时缺席时只记一条 WARN 并跳过——团队档案要落盘，
/// 缺文件服务时插件本就不该挂载。已在册时直接返回：对话运行时因模型服务重新发布而再次挂载时，
/// 依赖它的本插件已按代次重启。
async fn mount_agent_team(
    runtime: &mut BuiltinRuntime,
    tool_runtime: Option<&ToolRuntimeHandle>,
    data_dir: &Path,
    startup_runtime: Option<&AgentRuntimeService>,
) -> io::Result<()> {
    let Some(tools) = tool_runtime else {
        tracing::warn!("tool runtime is absent; the agent team plugin is not mounted");
        return Ok(());
    };
    if runtime.context().get::<AgentTeamService>().is_ok() {
        return Ok(());
    }
    let Ok(files) = runtime.service::<FileSystemService>() else {
        tracing::warn!("the file system service is absent; the agent team plugin is not mounted");
        return Ok(());
    };
    let teams_root = data_dir.join("teams");
    if let Some(service) = startup_runtime {
        use codeagent_plugin_agent_team::team::{ArchiveLayer, TeamPaths};
        let archive = ArchiveLayer::new(
            files,
            TeamPaths::new(teams_root.clone()),
            core_contracts::CancellationToken::new(),
        );
        use agent_runtime_contracts::services::execution_and_scheduling::AgentRecoveryService;
        let recovery = runtime.service::<AgentRecoveryService>().ok();
        match archive
            .reconcile_in_process_members(service, |sid| {
                recovery
                    .as_ref()
                    .is_none_or(|s| s.api.protects(sid).unwrap_or(true))
            })
            .await
        {
            Ok(0) => {}
            Ok(released) => tracing::info!(released, "interrupted team members detached"),
            Err(error) => {
                tracing::warn!(code = error.code(), "team member reconciliation incomplete")
            }
        }
    }
    super::host_assembly::mount_serving_service::<_, AgentTeamService>(runtime, data_dir, || {
        (
            codeagent_plugin_agent_team::AgentTeamPlugin,
            codeagent_plugin_agent_team::AgentTeamConfig {
                tool_authority: tools.authority.clone(),
                teams_root,
            },
        )
    })
    .await?;
    Ok(())
}

/// 挂载 execution-plans 插件：goal 的续推、两个目标工具、`/goal` 命令和 HTTP 路由。
///
/// 依赖工具运行时、对话运行时、会话与会话元数据服务；另有三个可选服务（模型运行时、斜杠命令
/// 注册表、HTTP 服务），缺席时对应的入口不登记。Cordis 只在 `apply` 时解析一次可选依赖，所以
/// 必须在 HTTP 服务发布之后挂载，否则目标的 HTTP 路由永远登记不上。
///
/// 工具运行时缺席时只记一条 WARN 并跳过：两个目标工具没有地方注册。除句柄外还要看运行时里的
/// 服务是否仍在册：进入只读恢复时业务插件已由 `retire` 退役，句柄却还留在 `state` 里，而对话
/// 运行时等必需依赖此时同样不在，挂载只会以缺依赖失败。已在册时直接返回，理由同
/// `mount_agent_coordination`：对话运行时因模型服务重新发布而再次挂载时，依赖它的本插件已按
/// 代次重启。
pub(super) async fn mount_execution_plans(
    runtime: &mut BuiltinRuntime,
    data_dir: &Path,
    tool_runtime: Option<&ToolRuntimeHandle>,
) -> io::Result<()> {
    let tools = match tool_runtime.filter(|_| {
        runtime
            .service::<tool_execution_contracts::ToolRuntimeService>()
            .is_ok()
    }) {
        Some(tools) => tools,
        None => {
            tracing::warn!("tool runtime is absent; execution plans are not mounted");
            return Ok(());
        }
    };
    if runtime
        .context()
        .get::<codeagent_plugin_execution_plans::goal::service::GoalServiceHandle>()
        .is_ok()
    {
        return Ok(());
    }
    super::host_assembly::mount_serving_service::<
        _,
        codeagent_plugin_execution_plans::goal::service::GoalServiceHandle,
    >(runtime, data_dir, || {
        (
            codeagent_plugin_execution_plans::ExecutionPlansPlugin,
            codeagent_plugin_execution_plans::ExecutionPlansConfig {
                tool_authority: tools.authority.clone(),
                evaluator: None,
                workflow: Some(codeagent_plugin_execution_plans::workflow::plugin::WorkflowConfig {
                    config_home:
                        codeagent_plugin_session_management::codeagent::session::config::config_home(
                        ),
                    project_root: std::env::current_dir().unwrap_or_default(),
                }),
            },
        )
    })
    .await?;
    Ok(())
}

pub(super) async fn mount_session_controller(
    runtime: &mut BuiltinRuntime,
    data_dir: &Path,
) -> io::Result<()> {
    runtime
        .mount_handle(
            PluginId::from("shared_host.headless"),
            codeagent_plugin_cli_headless_commands::SharedHeadlessPlugin,
            (),
        )
        .await?;
    let slot = codeagent_plugin_session_controller::PLUGIN_ID;
    let replacement = super::host_assembly::take_serving_replacement(&runtime.context(), slot)?;
    if let Some(replacement) = replacement {
        super::host_assembly::mount_selected_replacement(slot, replacement, runtime, data_dir)
            .await?;
    } else {
        runtime
            .mount_handle(
                PluginId::from(slot),
                codeagent_plugin_session_controller::SessionControllerPlugin,
                (),
            )
            .await?;
    }
    // 输入历史与运行中的实例无关，只按项目目录读写用户级 `history.jsonl`；配置根沿用
    // `<data-dir>/.cac`，与转录、技能、设置的布局一致。端点随本插件的代次注册和撤销。
    const HISTORY_SLOT: &str = "session-prompt-history";
    if let Some(replacement) =
        super::host_assembly::take_serving_replacement(&runtime.context(), HISTORY_SLOT)?
    {
        return super::host_assembly::mount_selected_replacement(
            HISTORY_SLOT,
            replacement,
            runtime,
            data_dir,
        )
        .await;
    }
    let history = runtime
        .mount(
            PluginId::from(HISTORY_SLOT),
            codeagent_plugin_session_controller::PromptHistoryPlugin,
            codeagent_plugin_session_controller::PromptHistoryConfig {
                config_home: data_dir.to_path_buf(),
            },
        )
        .await?;
    if history != FiberState::Active {
        return Err(io::Error::other(format!(
            "built-in plugin session-prompt-history did not become active: {history:?}"
        )));
    }
    Ok(())
}

pub(super) async fn mount_recovery(
    runtime: &mut BuiltinRuntime,
    state: &mut ServerState,
) -> io::Result<Arc<RecoveryService>> {
    let app = runtime
        .mount_service::<_, AppService>(AppPlugin::new(), state.app.clone())
        .await?;
    state.bind_app(app)?;
    runtime
        .mount_service::<_, RecoveryService>(
            RecoveryPlugin::new(),
            crate::persistence::SNAPSHOT_SCHEMA_VERSION.into(),
        )
        .await
}

pub(super) fn synchronize_startup(
    recovery: &RecoveryService,
) -> Result<
    crate::persistence::RecoverySummary,
    codeagent_plugin_session_management::storage::StorageError,
> {
    use crate::mock_runtime::recovery::{RecoveryError, RecoveryServiceError};
    use codeagent_plugin_session_management::storage::StorageError;

    let report = recovery
        .synchronize_startup()
        .map_err(|error| match error {
            RecoveryServiceError::Recovery(RecoveryError::Storage(error)) => error.into(),
            other => StorageError::Recovery(other.to_string()),
        })?;
    crate::persistence::summarize_recovery_scan(report)
}

pub(super) async fn retire(
    runtime: &mut BuiltinRuntime,
    mounts: &mut RuntimeMounts,
    state: &mut ServerState,
) -> io::Result<()> {
    // AgentKernel 代次先于其依赖（模型／工具／存储）逆序退役。
    if let Some(activation) = state.execution_host.agent_kernel.take() {
        core_bootstrap_agent_kernel::retire(
            &mut super::KernelRuntimeHost(&mut *runtime),
            activation,
        )
        .await?;
    }
    // 先关闭模型请求日志入口并等写入线程排空，进入只读恢复后不能再追加请求。
    runtime
        .unmount(&PluginId::from(
            cac_llm_contracts::services::RequestLog::NAME,
        ))
        .await?;
    // 插件管理向 MCP 客户端登记了插件携带的服务器，必须先于它卸载，移除
    // 服务器时 MCP 客户端还在。
    runtime
        .unmount(&PluginId::from(PluginManagementService::NAME))
        .await?;
    // 沙箱业务插件监听命令工具的创建进程事件，必须先于命令工具的执行插件和工具运行时卸载；执行插件紧随其后。
    runtime
        .unmount(&PluginId::from("codeagent.sandbox.orchestration"))
        .await?;
    runtime
        .unmount(&PluginId::from(
            sandbox_execution_contracts::SandboxRuntimeService::NAME,
        ))
        .await?;
    // MCP 客户端持有工具运行时里的登记，必须先于运行时卸载，才能逐项注销。
    runtime.unmount(&PluginId::from(McpService::NAME)).await?;
    // 上下文注入依赖斜杠注册表和两个目录，必须先于它们卸载。
    if let Some(assembly) = mounts.skill_commands.take() {
        retire_skill_command(runtime, assembly).await?;
    }
    // task-list 工具在 serve 阶段晚于其余工具挂载，退役时先于 open 阶段的工具装配卸载。
    runtime
        .unmount(&PluginId::from("codeagent.tools.task-list"))
        .await?;
    if let Some(assembly) = mounts.tools.take() {
        tools::retire(runtime, assembly).await?;
    }
    runtime
        .unmount(&PluginId::from(WorktreeToolService::NAME))
        .await?;
    tool_runtime::retire(runtime).await?;
    // Workspace 登记库经基础存储访问，先于存储服务退役。
    runtime
        .unmount(&PluginId::from(WorkspaceService::NAME))
        .await?;
    storage::retire(runtime).await?;
    file_system::retire(runtime).await?;
    for name in [
        MemoryDreamService::NAME,
        MemoryAutoExperienceService::NAME,
        MemoryAutoWorkspaceService::NAME,
        MemoryEliminateService::NAME,
        MemoryMigrationService::NAME,
        MemoryExperienceService::NAME,
        MemoryAgentsService::NAME,
        MemoryRulesService::NAME,
        MemoryGlobalService::NAME,
        MemoryWorkspaceService::NAME,
        MemoryStatsService::NAME,
        "memory-index-fts5",
        MemoryIndexService::NAME,
        // 四个 context LLM 服务依赖会话服务、上下文服务与模型目录，先于它们卸载。
        ContextBtwService::NAME,
        ContextRecapService::NAME,
        ContextPromptSuggestionService::NAME,
        ContextPromptOptimizeService::NAME,
        // 扩展资产最先退役，顺序与挂载时相反：技能插件在 apply 时向斜杠注册表
        // 注册了技能和命令的 `/<name>`，必须先于注册表卸载，否则注册表会先消失，
        // 插件手里的 RAII 句柄就无处注销。插件管理在函数开头已经退役。
        // 技能插件手里还有 `Skill`、`skill_search` 两个工具的登记收据；收据被
        // 释放时不调用工具运行时，所以它可以留在工具运行时退役之后卸载。
        // 命令目录由技能插件一并发布，随它退役，没有单独的条目。
        SubagentCatalogService::NAME,
        SkillCatalogService::NAME,
        SlashCommandRegistryService::NAME,
        SessionWorktreeService::NAME,
        GitService::NAME,
        crate::device_credentials::DeviceCredentials::NAME,
        "shared_host.headless",
        codeagent_plugin_session_controller::PLUGIN_ID,
        AgentRuntimeService::NAME,
        CompactService::NAME,
        SessionStateService::NAME,
        WasiHostService::NAME,
        ExecutorService::NAME,
        WorkerHostService::NAME,
        PluginManagerService::NAME,
        SnapshotCaptureService::NAME,
        TurnContextService::NAME,
        TurnAdmissionService::NAME,
        EffectLedgerService::NAME,
        RuntimeApprovalService::NAME,
        // 进入只读恢复前一并撤下问答服务：此后新的提问无处登记，HTTP 侧统一返回不可用。
        AskUserQuestionService::NAME,
        TaskJobsService::NAME,
        TaskToolService::NAME,
        TurnLifecycleService::NAME,
        NotificationService::NAME,
        FeatureFlagSdk::NAME,
        ProfileService::NAME,
        RecoveryService::NAME,
        AppService::NAME,
        ToolTelemetryService::NAME,
        StorageTelemetryService::NAME,
        codeagent_plugin_otel_telemetry::PLUGIN_ID,
        EnvironmentProvider::NAME,
    ] {
        runtime.unmount(&PluginId::from(name)).await?;
    }
    Ok(())
}

/// 把注册表事件投影为 `task.*` 领域事件并发布到 Cordis 事件总线。
///
/// 注册表产出的属性已经带有归属与投递提示（`TaskEventRouting`，以 `_jobs` 前缀字段
/// 序列化）；这里按事件类型还原成强类型属性后发布，SSE 映射负责剥离内部字段。
#[derive(Debug)]
enum TaskEventEmitError {
    InvalidPayload,
    Dispatch(DispatchError),
}

impl From<serde_json::Error> for TaskEventEmitError {
    fn from(_: serde_json::Error) -> Self {
        Self::InvalidPayload
    }
}

impl From<DispatchError> for TaskEventEmitError {
    fn from(error: DispatchError) -> Self {
        Self::Dispatch(error)
    }
}

fn emit_task_event(context: &cordis_rs::Context, event: &JobEvent) {
    let result = match event.event_type {
        JobEventType::Started => {
            serde_json::from_value::<TaskStartedProperties>(event.properties.clone())
                .map_err(TaskEventEmitError::from)
                .and_then(|properties| {
                    let session_id = properties.session_id.clone();
                    let event =
                        task_event_envelope::envelope::<TaskStarted>(&session_id, properties);
                    context
                        .emit::<TaskStarted>(event)
                        .map_err(TaskEventEmitError::from)
                })
        }
        JobEventType::Progress => {
            serde_json::from_value::<TaskProgressProperties>(event.properties.clone())
                .map_err(TaskEventEmitError::from)
                .and_then(|properties| {
                    let session_id = properties.session_id.clone();
                    let event =
                        task_event_envelope::envelope::<TaskProgress>(&session_id, properties);
                    context
                        .emit::<TaskProgress>(event)
                        .map_err(TaskEventEmitError::from)
                })
        }
        JobEventType::Notification => {
            serde_json::from_value::<TaskNotificationProperties>(event.properties.clone())
                .map_err(TaskEventEmitError::from)
                .and_then(|properties| {
                    let session_id = properties.session_id.clone();
                    let event =
                        task_event_envelope::envelope::<TaskNotification>(&session_id, properties);
                    context
                        .emit::<TaskNotification>(event)
                        .map_err(TaskEventEmitError::from)
                })
        }
    };
    if let Err(error) = result {
        let error_type = match &error {
            TaskEventEmitError::InvalidPayload => "invalid_payload",
            TaskEventEmitError::Dispatch(error) => event_dispatch_error_type(error),
        };
        tracing::warn!(
            target: crate::observability::LOCAL_BACKGROUND_JOBS_TARGET,
            event_type = ?event.event_type,
            "error.type" = error_type,
            "task_event_emit_failed"
        );
    }
}

/// Cordis 派发错误的稳定分类；取值与 Agent Runtime 的事件派发日志保持一致。
fn event_dispatch_error_type(error: &DispatchError) -> &'static str {
    /// Cordis 把回调的 panic 转成错误时使用的固定文字。
    const CALLBACK_PANICKED: &str = "event callback panicked";
    let callback = |failures: &[cordis_plugin_sdk::CallbackFailure]| {
        if failures
            .iter()
            .any(|failure| failure.error.to_string() == CALLBACK_PANICKED)
        {
            "listener_panicked"
        } else {
            "listener_failed"
        }
    };
    match error {
        DispatchError::Callbacks(failures) => callback(failures),
        DispatchError::Terminal(error) if error.to_string() == CALLBACK_PANICKED => {
            "listener_panicked"
        }
        DispatchError::Terminal(_) => "listener_failed",
        DispatchError::WrongMode { .. } => "wrong_mode",
        DispatchError::UnsupportedListener { .. } => "unsupported_listener",
        DispatchError::Check { .. } => "dispatch_check_failed",
        DispatchError::InvalidEventName => "invalid_event_name",
        DispatchError::ForeignRuntime => "foreign_runtime",
        DispatchError::EventTypeConflict(_) => "event_type_conflict",
        DispatchError::SequenceExhausted => "sequence_exhausted",
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/runtime_plugins/tests.rs"]
mod tests;
