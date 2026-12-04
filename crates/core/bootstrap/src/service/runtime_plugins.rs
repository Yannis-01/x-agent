//! 装配可写服务的运行插件，并复用已恢复的应用状态和配置发布源。
use super::builtin_runtime::BuiltinRuntime;
use super::snapshot_worker::{SnapshotCapturePlugin, SnapshotCaptureService};
use crate::approval::store::{RuntimeApprovalPlugin, RuntimeApprovalService};
use crate::observability::storage_metrics::StorageTelemetryService;
use crate::observability::tool_metrics::ToolTelemetryService;
use crate::persistence::{TurnLifecyclePlugin, TurnLifecycleService};
use crate::{
    ServerState,
    notifications::{NotificationPlugin, NotificationService},
    session_artifacts::{SessionArtifactPlugin, SessionArtifactService},
    session_branches::{SessionBranchPlugin, SessionBranchService},
    session_deletion::{SessionDeletionPlugin, SessionDeletionService},
    session_lifecycle::{SessionLifecyclePlugin, SessionLifecycleService},
    side_effects::{EffectLedgerPlugin, EffectLedgerService},
    turn_runner::{TurnContextPlugin, TurnContextService},
    turns::{TurnAdmissionPlugin, TurnAdmissionService},
};
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_agent_runtime::v1::application::{AppPlugin, AppService};
use codeagent_plugin_agent_runtime::v1::recovery::{RecoveryPlugin, RecoveryService};
use codeagent_plugin_configuration_and_feature_flags::{
    FeatureFlagsPlugin, ProfilePlugin, ProfileService, PublishedProfile,
    feature_flags::config_from_process,
};
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginManagerPlugin, PluginManagerService,
};
use codeagent_plugin_memory_management::{MemoryService, SqliteMemoryPlugin};
use codeagent_plugin_sandbox_isolation::executor::{ExecutorPlugin, ExecutorService};
use codeagent_plugin_sandbox_isolation::wasm_host::{WasiHostPlugin, WasiHostService, WasmLimits};
use codeagent_plugin_sandbox_isolation::worker_host::{WorkerHostPlugin, WorkerHostService};
use codeagent_plugin_session_management::codeagent::context_token_meter::ContextTokenMeter;
use codeagent_plugin_session_management::codeagent::session::config::SessionConfig;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::JsonlStoreConfig;
use codeagent_plugin_session_management::plugin::codeagent::context::ContextPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_attachments::ContextAttachmentsPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt::ContextPromptPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::transcript_jsonl::TranscriptJsonl;
use codeagent_plugin_session_management::storage::{
    SessionDeletionFence, SqliteSessionDeletionStore,
};
use configuration_and_feature_flags_contracts::services::feature_flags::FeatureFlagSdk;
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextPromptService, ContextService, ContextTokenMeterService,
};
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_rs::{FiberState, Service};
use core_contracts::PluginId;
use std::{io, path::Path, sync::Arc};

mod file_system;
mod storage;

pub(super) async fn mount(
    runtime: &mut BuiltinRuntime,
    state: &mut ServerState,
    profile: Option<PublishedProfile>,
    data_dir: &Path,
    deletion_fence: SessionDeletionFence,
    feature_flags: super::FeatureFlagStartup,
) -> io::Result<()> {
    if let Some(profile) = profile {
        let snapshot = profile.current();
        runtime
            .mount_service::<_, ProfileService>(ProfilePlugin::new(), profile)
            .await?;
        state.file_system = Some(file_system::mount(runtime, &snapshot.profile).await?);
    }
    state.storage_service = Some(storage::mount(runtime).await?);
    let mut config = config_from_process(crate::PRODUCT_VERSION);
    config.provider = feature_flags.provider;
    config.refresh_interval = feature_flags.refresh_interval.or(config.refresh_interval);
    runtime
        .mount_service::<_, FeatureFlagSdk>(FeatureFlagsPlugin, config)
        .await?;
    mount_context(runtime, data_dir).await?;
    let storage = runtime
        .service::<codeagent_plugin_session_management::storage::SqliteStore>()
        .map_err(io::Error::other)?;
    let artifacts = runtime
        .mount_service::<_, SessionArtifactService>(SessionArtifactPlugin, storage.clone())
        .await?;
    state.bind_session_artifacts(artifacts);
    let deletion = runtime
        .mount_service::<_, SessionDeletionService>(
            SessionDeletionPlugin,
            Arc::new(SqliteSessionDeletionStore::new(
                storage.clone(),
                data_dir.to_owned(),
                deletion_fence,
                crate::side_effects::MAX_ARTIFACT_BYTES,
            )),
        )
        .await?;
    state.bind_session_deletion(deletion);
    let session_lifecycle = runtime
        .mount_service::<_, SessionLifecycleService>(SessionLifecyclePlugin, storage.clone())
        .await?;
    state.bind_session_lifecycle(session_lifecycle);
    let notifications = runtime
        .mount_service::<_, NotificationService>(NotificationPlugin, storage.clone())
        .await?;
    state.bind_notification_inbox(notifications);
    let branches = runtime
        .mount_service::<_, SessionBranchService>(SessionBranchPlugin, storage.clone())
        .await?;
    state.bind_session_branch(branches);
    let lifecycle = runtime
        .mount_service::<_, TurnLifecycleService>(TurnLifecyclePlugin, storage.clone())
        .await?;
    state.bind_turn_lifecycle(lifecycle);
    let approval = runtime
        .mount_service::<_, RuntimeApprovalService>(RuntimeApprovalPlugin, storage.clone())
        .await?;
    state.bind_runtime_approval(approval);
    let ledger = runtime
        .mount_service::<_, EffectLedgerService>(EffectLedgerPlugin, storage.clone())
        .await?;
    state.bind_effect_ledger(ledger);
    let admission = runtime
        .mount_service::<_, TurnAdmissionService>(TurnAdmissionPlugin, storage.clone())
        .await?;
    state.bind_turn_admission(admission);
    let context = runtime
        .mount_service::<_, TurnContextService>(TurnContextPlugin, storage.clone())
        .await?;
    state.bind_turn_context(context);
    runtime
        .mount_service::<_, SnapshotCaptureService>(SnapshotCapturePlugin, storage)
        .await?;
    runtime
        .mount_service::<_, PluginManagerService>(PluginManagerPlugin, HostCompatibility::default())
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
    state.managed_memory = Some(
        runtime
            .mount_service::<_, MemoryService>(SqliteMemoryPlugin, ())
            .await?,
    );
    mount_permissions(runtime, state).await
}

/// 加载权限插件和审批插件：SDK 的权限接口、工具执行前的权限判断和"始终允许"都由它们提供。
/// 权限插件先加载，审批插件启动时会使用它发布的服务。
async fn mount_permissions(
    runtime: &mut BuiltinRuntime,
    state: &mut ServerState,
) -> io::Result<()> {
    use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
    use codeagent_plugin_permission::contracts::services::permission_rules::EditPermissionRulesService;
    use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;

    runtime
        .mount_service::<_, SessionPermissionModeService>(
            codeagent_plugin_permission::PermissionEvaluatePlugin,
            codeagent_plugin_permission::PermissionConfig::default(),
        )
        .await?;
    // 规则编辑服务只在配置模块可读写时提供；没有它时，规则接口和"始终允许"写入规则不可用。
    let rules = runtime.service::<EditPermissionRulesService>().ok();
    let approval = runtime
        .mount_service::<_, PermissionApprovalService>(
            codeagent_plugin_permission_approval::PermissionApprovalPlugin,
            codeagent_plugin_permission_approval::ApprovalConfig::default(),
        )
        .await?;
    state.bind_permission_services(approval, rules);
    Ok(())
}

/// 挂载 context/session 组件栈：transcript -> meta -> session -> prompt/attachments/context。
pub(super) async fn mount_context(runtime: &mut BuiltinRuntime, data_dir: &Path) -> io::Result<()> {
    let config_home = data_dir.join("session");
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
                db_path: Some(data_dir.join("session_meta.db")),
            },
        )
        .await?;
    runtime
        .mount_service::<_, SessionService>(
            SessionPlugin,
            SessionConfig {
                config_home,
                ..SessionConfig::from_env()
            },
        )
        .await?;
    runtime
        .mount_service::<_, ContextPromptService>(ContextPromptPlugin, ())
        .await?;
    runtime
        .mount_service::<_, ContextAttachmentsService>(ContextAttachmentsPlugin, ())
        .await?;
    runtime
        .mount_service::<_, ContextTokenMeterService>(ContextTokenMeter::new(), ())
        .await?;
    runtime
        .mount_service::<_, ContextService>(ContextPlugin, ())
        .await?;
    Ok(())
}

/// 挂载可写服务使用的对话运行时：先发布宿主模型服务，再发布 Runtime 服务。
/// 未配置模型时 Loop 跳过模型请求；退役时由 Cordis 按代次撤销。
pub(super) async fn mount_v2(
    runtime: &mut BuiltinRuntime,
    model: Option<codeagent_plugin_agent_runtime::LlmRuntimeService>,
) -> io::Result<Arc<AgentRuntimeService>> {
    if let Some(model) = model {
        runtime
            .mount_service::<_, codeagent_plugin_agent_runtime::LlmRuntimeService>(
                codeagent_plugin_agent_runtime::LlmRuntimePlugin::new(model),
                (),
            )
            .await?;
    }
    runtime
        .mount_service::<_, AgentRuntimeService>(
            codeagent_plugin_agent_runtime::AgentRuntimePlugin,
            (),
        )
        .await
}

/// 挂载会话控制路由。它在 Runtime 之后挂载，依赖的服务此时都已发布；
/// 自身不发布服务，路由随插件代次注册和撤销。
pub(super) async fn mount_session_controller(runtime: &mut BuiltinRuntime) -> io::Result<()> {
    runtime
        .mount_handle(
            PluginId::from(codeagent_plugin_session_controller::PLUGIN_ID),
            codeagent_plugin_session_controller::SessionControllerPlugin,
            (),
        )
        .await?;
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
    use codeagent_plugin_agent_runtime::v1::recovery::{RecoveryError, RecoveryServiceError};
    use codeagent_plugin_session_management::storage::StorageError;

    let report = recovery
        .synchronize_startup()
        .map_err(|error| match error {
            RecoveryServiceError::Recovery(RecoveryError::Storage(error)) => error.into(),
            other => StorageError::Recovery(other.to_string()),
        })?;
    crate::persistence::summarize_recovery_scan(report)
}

pub(super) async fn retire(runtime: &mut BuiltinRuntime) -> io::Result<()> {
    storage::retire(runtime).await?;
    file_system::retire(runtime).await?;
    for name in [
        crate::device_credentials::DeviceCredentials::NAME,
        codeagent_plugin_session_controller::PLUGIN_ID,
        AgentRuntimeService::NAME,
        codeagent_plugin_agent_runtime::LlmRuntimeService::NAME,
        MemoryService::NAME,
        WasiHostService::NAME,
        ExecutorService::NAME,
        WorkerHostService::NAME,
        PluginManagerService::NAME,
        SnapshotCaptureService::NAME,
        TurnContextService::NAME,
        TurnAdmissionService::NAME,
        EffectLedgerService::NAME,
        RuntimeApprovalService::NAME,
        TurnLifecycleService::NAME,
        SessionBranchService::NAME,
        NotificationService::NAME,
        SessionLifecycleService::NAME,
        SessionDeletionService::NAME,
        SessionArtifactService::NAME,
        FeatureFlagSdk::NAME,
        ProfileService::NAME,
        RecoveryService::NAME,
        AppService::NAME,
        ToolTelemetryService::NAME,
        StorageTelemetryService::NAME,
    ] {
        runtime.unmount(&PluginId::from(name)).await?;
    }
    Ok(())
}
