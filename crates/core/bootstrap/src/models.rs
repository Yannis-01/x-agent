//! 服务端共享状态及原生能力绑定。
//!
//! HTTP 请求与响应模型放在 http 模块。这里维护处理器所需的运行代次引用，
//! 兼容独立嵌入入口的本地存储访问。

use crate::mock_runtime::agent_loop::{KernelModelProvider, KernelTextGateway};
use crate::mock_runtime::application::{AppAccessError, AppService, AppState};
use crate::{
    device_credentials::{DeviceCredentials, TokenScope},
    service::{critical_kernel::KernelService, critical_policy::PolicyService},
    turn_runner::{TurnRunner, TurnRunnerError},
};
use agent_runtime_contracts::{
    EffectLedger, TurnAdmissionError, TurnAdmissionPlan, TurnAdmissionScope, TurnAdmissionWrite,
    TurnContextStore,
};
use authorization_and_approval_contracts::RuntimeApprovalStore;
use axum::http::HeaderMap;
use codeagent_plugin_authorization_and_approval::gateway::CapabilityGateway;
use codeagent_plugin_session_management::storage::{SqliteStore, StorageError};
use codeagent_plugin_session_management::turn_storage::SqliteTurnAdmissionService;
use core_contracts::{ModelRouteScope, TurnLifecycleStore, VerifiedEventReader};
use core_runtime_services::llm::LlmRuntimeService;
use model_selection_contracts::services::ModelSelector;
use sha2::{Digest, Sha256};
use std::{
    io,
    sync::{Arc, Mutex, TryLockError},
};
use subtle::ConstantTimeEq;

mod http;

pub use http::*;

#[cfg(test)]
#[path = "../tests/unit/models/tests.rs"]
mod tests;
pub type SharedState = Arc<Mutex<AppState>>;
type AdmissionProvider =
    dyn Fn() -> Option<crate::mock_runtime::agent_loop::TextProviderIdentity> + Send + Sync;
pub(crate) type ModelSettingsLoader =
    dyn Fn(&ModelRouteScope, &str) -> io::Result<()> + Send + Sync;

/// 已校验的请求身份。启动器使用进程级授权，设备请求仍按数据所有者限制访问。
#[derive(Clone)]
pub(crate) enum RequestIdentity {
    Launcher,
    Device { owner_id: String, device_id: String },
}

impl RequestIdentity {
    pub(crate) fn session_owner(&self) -> Option<&str> {
        match self {
            Self::Launcher => None,
            Self::Device { owner_id, .. } => Some(owner_id),
        }
    }

    pub(crate) fn admission_scope(&self) -> TurnAdmissionScope<'_> {
        self.session_owner()
            .map_or(TurnAdmissionScope::Launcher, TurnAdmissionScope::Owner)
    }
}

#[derive(Clone, Default)]
enum PolicyBinding {
    // 独立嵌入与生产不可用采用不同状态，避免退役后回退到独立授权实例。
    #[default]
    Standalone,
    Unavailable,
    Managed(Arc<PolicyService>),
}

pub(crate) type ResidentLogout = dyn Fn(&str) -> std::io::Result<()> + Send + Sync;

/// 处理器共享的应用状态和已装配端口。克隆共享现有句柄及代次。
/// 托管路径优先使用 Cordis 服务，代次不可用时由对应端口拒绝新操作。
#[derive(Clone)]
pub struct ServerState {
    pub app: SharedState,
    managed_app: Option<Arc<AppService>>,
    /// V2 对话运行时。会话命令入口通过它把技能或命令的正文作为提示词提交到
    /// 调用方指定的会话。
    pub(crate) live_progress: crate::service::live_progress::LiveProgress,
    pub(crate) execution_recovery: Option<crate::service::execution_recovery::Journal>,
    agent_runtime: Option<Arc<agent_runtime_contracts::services::AgentRuntimeService>>,
    turn_admission: Option<Arc<SqliteTurnAdmissionService>>,
    turn_context: Option<Arc<crate::turn_runner::TurnContextService>>,
    pub auth_token: Option<String>,
    pub(crate) devices: Option<DeviceCredentials>,
    pub(crate) resident_device_id: Option<Arc<str>>,
    pub(crate) resident_logout: Option<Arc<ResidentLogout>>,
    /// 配置后，Session 和 Turn 接纳会同步写入 SQLite。
    pub storage: Option<SqliteStore>,
    verified_events: Option<Arc<crate::events::EventReadService>>,
    turn_lifecycle: Option<Arc<crate::persistence::TurnLifecycleService>>,
    runtime_approval: Option<Arc<crate::approval::store::RuntimeApprovalService>>,
    // SDK 权限接口使用的两个服务：审批插件和权限插件的规则编辑服务。
    permission_approval: Option<Arc<crate::permission_http::ApprovalService>>,
    rule_editor: Option<Arc<crate::permission_http::RuleEditor>>,
    directory_manager: Option<Arc<crate::permission_http::DirectoryManager>>,
    permission_explainer: Option<Arc<crate::permission_http::Explainer>>,
    // 权限服务所在的 Cordis 上下文：设置后权限接口每次请求都解析当前代次的服务。
    permission_context: Option<cordis_rs::Context>,
    notification_inbox: Option<Arc<crate::notifications::NotificationService>>,
    effect_ledger: Option<Arc<crate::side_effects::EffectLedgerService>>,
    pub(crate) file_system: Option<fs_contracts::services::FileSystemService>,
    pub(crate) storage_service: Option<std::sync::Arc<storage_contracts::services::StorageService>>,
    pub(crate) tool_runtime: Option<Arc<crate::service::ToolRuntimeHandle>>,
    pub(crate) tool_assembly: Option<crate::service::ToolAssembly>,
    /// 挂载的 `Skill` 工具和上下文注入插件，退役时倒序卸载。
    pub(crate) skill_command_assembly: Option<crate::service::SkillCommandAssembly>,
    pub(crate) subprocess_host:
        Option<std::sync::Arc<codeagent_plugin_local_subprocess_executor::LocalSubprocessHost>>,
    recovery_evidence: Option<Arc<crate::mock_runtime::recovery::RecoveryEvidenceService>>,
    tool_telemetry: Option<Arc<crate::observability::tool_metrics::ToolTelemetryService>>,
    /// 应用层能力门禁，所有高风险能力调用都通过该共享状态审批。
    pub capability_gateway: Arc<Mutex<CapabilityGateway>>,
    policy: PolicyBinding,
    pub(crate) managed_kernel: Option<Arc<KernelService>>,
    pub(crate) managed_memory: Option<Arc<codeagent_plugin_memory_management::MemoryService>>,
    pub(crate) managed_slash_commands:
        Option<Arc<skill_command_contracts::SlashCommandRegistryService>>,
    pub(crate) managed_skills: Option<Arc<skill_command_contracts::SkillCatalogService>>,
    pub(crate) managed_commands: Option<Arc<skill_command_contracts::CommandCatalogService>>,
    /// MCP 服务。未装配时 MCP 接口统一返回不可用。
    managed_mcp: Option<Arc<mcp_contracts::McpService>>,
    /// 子代理定义目录。只用于回答“有哪些子代理及其定义”；派发与执行不经过它。
    pub(crate) managed_subagents:
        Option<Arc<subagent_management_contracts::SubagentCatalogService>>,
    /// 目录型 Agent 插件的管理服务：安装记录、市场、启停，以及插件携带的
    /// 技能、命令和子代理的来源登记。
    pub(crate) managed_plugins: Option<Arc<plugin_management_contracts::PluginManagementService>>,
    /// 上下文附件服务。上下文注入把可用资产清单登记为它的静态附件段。
    pub(crate) context_attachments:
        Option<Arc<context_management_contracts::context::service::ContextAttachmentsService>>,
    pub(crate) reapprovals: crate::approval::renewal::ReapprovalQueue,
    pub(crate) transients: crate::events::TransientHub,
    // 执行入口直接拿宿主作用域目录，避免通过 SSE 服务反查业务归属。
    pub(crate) event_scopes: Option<Arc<core_runtime_services::event_scopes::EventScopesService>>,
    sse_event_bus: Option<Arc<codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService>>,
    /// Server lifecycle events are dispatched through this Cordis context.
    lifecycle_context: Option<cordis_rs::Context>,
    /// Serializes reload requests for this service instance.
    pub(crate) reload_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) model_credentials: Option<Arc<crate::service::model_credentials::ModelCredentials>>,
    pub(crate) admission_provider: Option<Arc<AdmissionProvider>>,
    model_catalog: Option<Arc<model_access_contracts::services::LlmRuntime>>,
    llm_runtime_service: Option<Arc<LlmRuntimeService>>,
    pub(crate) active_custom_models: Option<Arc<codeagent_plugin_model_custom::CustomModels>>,
    pub(crate) model_settings_loader: Option<Arc<ModelSettingsLoader>>,
    pub(crate) desktop_install_bin: Option<std::path::PathBuf>,
    pub(crate) global_settings: Option<
        cordis_rs::ServiceRef<codeagent_plugin_configuration_and_feature_flags::UserGlobalSettings>,
    >,
    pub(crate) model_provider_management:
        Option<Arc<crate::model_provider_http::ProviderManagement>>,
    model_selector: Option<Arc<ModelSelector>>,
    /// `AskUserQuestion` 的装配结果；缺省表示本次启动没有启用问答工具。
    pub(crate) ask_user_question:
        Option<Arc<codeagent_plugin_tool_ask_user::AskUserQuestionService>>,
    pub(crate) transcript_model_selector:
        Option<cordis_rs::ServiceRef<model_selection_contracts::TranscriptModelSelector>>,
    pub(crate) session_media:
        Option<Arc<context_management_contracts::session::service::SessionMediaService>>,
    session_service: Option<Arc<context_management_contracts::session::service::SessionService>>,
    pub(crate) workspaces:
        Option<cordis_rs::ServiceRef<codeagent_plugin_workspace_management::WorkspaceService>>,
    pub(crate) session_directories: Option<
        cordis_rs::ServiceRef<
            codeagent_plugin_session_management::plugin::codeagent::session::SessionDirectoryLookup,
        >,
    >,
    pub(crate) maintenance_dispatch: Option<crate::scheduler::MaintenanceDispatch>,
    /// 任务注册表；缺省表示本次启动没有装配后台任务插件。
    pub(crate) handoff: Option<std::path::PathBuf>,
    pub(crate) host_config: Option<std::path::PathBuf>,
    pub(crate) job_activity: codeagent_plugin_task_jobs::plugin::jobs::JobActivity,
    pub(crate) task_jobs: Option<Arc<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>>,
}

impl ServerState {
    /// Create an unbound state around the given runtime coordinator.
    fn with_app(app: AppState) -> Self {
        Self {
            app: Arc::new(Mutex::new(app)),
            managed_app: None,
            live_progress: Default::default(),
            execution_recovery: None,
            agent_runtime: None,
            turn_admission: None,
            turn_context: None,
            auth_token: None,
            devices: None,
            resident_device_id: None,
            resident_logout: None,
            storage: None,
            verified_events: None,
            turn_lifecycle: None,
            runtime_approval: None,
            permission_approval: None,
            permission_context: None,
            rule_editor: None,
            directory_manager: None,
            permission_explainer: None,
            notification_inbox: None,
            effect_ledger: None,
            file_system: None,
            storage_service: None,
            tool_runtime: None,
            tool_assembly: None,
            skill_command_assembly: None,
            subprocess_host: None,
            recovery_evidence: None,
            tool_telemetry: None,
            capability_gateway: Arc::new(Mutex::new(CapabilityGateway::default())),
            policy: PolicyBinding::default(),
            managed_kernel: None,
            managed_memory: None,
            managed_slash_commands: None,
            managed_skills: None,
            managed_commands: None,
            managed_mcp: None,
            managed_subagents: None,
            managed_plugins: None,
            context_attachments: None,
            reapprovals: Default::default(),
            transients: Default::default(),
            event_scopes: None,
            sse_event_bus: None,
            lifecycle_context: None,
            reload_lock: Arc::new(tokio::sync::Mutex::const_new(())),
            model_credentials: None,
            admission_provider: None,
            model_catalog: None,
            llm_runtime_service: None,
            active_custom_models: None,
            model_settings_loader: None,
            desktop_install_bin: None,
            global_settings: None,
            model_provider_management: None,
            model_selector: None,
            ask_user_question: None,
            transcript_model_selector: None,
            session_media: None,
            session_service: None,
            workspaces: None,
            session_directories: None,
            maintenance_dispatch: None,
            task_jobs: None,
            handoff: None,
            host_config: None,
            job_activity: Default::default(),
        }
    }

    pub fn with_auth_token(token: impl Into<String>) -> Self {
        Self {
            auth_token: Some(token.into()),
            ..Self::with_app(AppState::default())
        }
    }

    /// 使用持久化存储创建服务状态，保留现有内存 AppState 作为运行时协调器。
    pub fn with_storage(storage: SqliteStore) -> Self {
        let app = AppState::with_queue_limit(storage.queue_limit())
            .expect("storage validates the shared queue capacity");
        Self {
            storage: Some(storage),
            ..Self::with_app(app)
        }
    }

    /// 在开始接收写请求前恢复 Session、队列和中断的执行槽。
    pub fn try_with_storage(
        storage: SqliteStore,
    ) -> Result<Self, codeagent_plugin_session_management::storage::StorageError> {
        let app = crate::persistence::restore_app(&storage)?;
        let mut state = Self::with_storage(storage);
        state.app = Arc::new(Mutex::new(app));
        Ok(state)
    }

    pub(crate) fn bind_slash_commands(
        &mut self,
        service: Arc<skill_command_contracts::SlashCommandRegistryService>,
    ) {
        self.managed_slash_commands = Some(service);
    }

    pub(crate) fn bind_skills(
        &mut self,
        service: Arc<skill_command_contracts::SkillCatalogService>,
    ) {
        self.managed_skills = Some(service);
    }

    pub(crate) fn bind_commands(
        &mut self,
        service: Arc<skill_command_contracts::CommandCatalogService>,
    ) {
        self.managed_commands = Some(service);
    }

    pub(crate) fn bind_mcp(&mut self, service: Arc<mcp_contracts::McpService>) {
        self.managed_mcp = Some(service);
    }

    /// MCP 服务；没有装配时返回 `None`。
    pub(crate) fn managed_mcp(&self) -> Option<&Arc<mcp_contracts::McpService>> {
        self.managed_mcp.as_ref()
    }

    pub(crate) fn bind_subagents(
        &mut self,
        service: Arc<subagent_management_contracts::SubagentCatalogService>,
    ) {
        self.managed_subagents = Some(service);
    }

    pub(crate) fn bind_plugins(
        &mut self,
        service: Arc<plugin_management_contracts::PluginManagementService>,
    ) {
        self.managed_plugins = Some(service);
    }

    pub(crate) fn bind_context_attachments(
        &mut self,
        service: Arc<context_management_contracts::context::service::ContextAttachmentsService>,
    ) {
        self.context_attachments = Some(service);
    }

    pub(crate) fn bind_session_service(
        &mut self,
        service: Arc<context_management_contracts::session::service::SessionService>,
    ) {
        self.session_service = Some(service);
    }

    pub(crate) fn session_service(
        &self,
    ) -> Option<&Arc<context_management_contracts::session::service::SessionService>> {
        self.session_service.as_ref()
    }

    pub(crate) fn bind_task_jobs(
        &mut self,
        service: Arc<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>,
    ) {
        self.task_jobs = Some(service);
    }

    /// 任务注册表。只读恢复下插件已退役，统一返回不可用。
    pub(crate) fn task_jobs(
        &self,
    ) -> Option<&Arc<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>> {
        if matches!(self.policy, PolicyBinding::Unavailable) {
            return None;
        }
        self.task_jobs.as_ref()
    }

    pub(crate) fn bind_turn_admission(&mut self, service: Arc<SqliteTurnAdmissionService>) {
        self.turn_admission = Some(service);
    }

    pub(crate) fn commit_turn_admission(
        &self,
        plan: TurnAdmissionPlan<'_>,
        model_name: Option<&str>,
    ) -> Result<TurnAdmissionWrite, TurnAdmissionError> {
        match &self.turn_admission {
            Some(service) => service.commit_admission_with_model_name(plan, model_name),
            None => self
                .storage
                .as_ref()
                .ok_or(TurnAdmissionError::Unavailable(None))?
                .commit_admission_with_model_name(plan, model_name),
        }
    }

    pub(crate) fn bind_model_catalog(
        &mut self,
        catalog: Arc<model_access_contracts::services::LlmRuntime>,
    ) {
        self.model_catalog = Some(catalog);
    }

    pub(crate) fn model_catalog(&self) -> Option<&model_access_contracts::services::LlmRuntime> {
        self.model_catalog.as_deref()
    }

    pub(crate) fn model_catalog_handle(
        &self,
    ) -> Option<Arc<model_access_contracts::services::LlmRuntime>> {
        self.model_catalog.clone()
    }

    pub(crate) fn catalog_contributors(
        &self,
    ) -> Option<cordis_rs::ServiceRef<model_access_contracts::services::CatalogContributorService>>
    {
        self.lifecycle_context()?.get().ok()
    }

    pub(crate) async fn model_catalog_snapshot(
        &self,
        scope: Option<ModelRouteScope>,
    ) -> io::Result<(
        codeagent_plugin_cac_llm::ModelCatalogSnapshot,
        std::collections::BTreeMap<
            String,
            codeagent_plugin_model_custom::provider_store::DeclaredCandidate,
        >,
    )> {
        let catalog = self
            .model_catalog_handle()
            .ok_or_else(|| io::Error::other("model catalog unavailable"))?;
        codeagent_plugin_model_custom::read_catalog(
            self.active_custom_models.clone(),
            self.model_provider_management
                .as_ref()
                .map(|management| management.published_settings()),
            scope,
            move |scope, ids, declared| {
                let candidates = declared
                    .iter()
                    .map(|(id, entry)| {
                        (
                            id.clone(),
                            (entry.model_ids.clone(), entry.unavailable_reason.code()),
                        )
                    })
                    .collect();
                let catalog = codeagent_plugin_cac_llm::assemble_model_catalog(
                    &catalog, scope, ids, candidates,
                );
                (catalog, declared)
            },
        )
        .await
    }

    pub(crate) fn bind_llm_runtime_service(&mut self, service: Arc<LlmRuntimeService>) {
        self.llm_runtime_service = Some(service);
    }

    pub(crate) fn llm_runtime_service(&self) -> Option<&LlmRuntimeService> {
        self.llm_runtime_service.as_deref()
    }

    pub(crate) fn bind_model_selector(&mut self, selector: Arc<ModelSelector>) {
        self.model_selector = Some(selector);
    }

    pub(crate) fn model_selector(&self) -> Option<&ModelSelector> {
        self.model_selector.as_deref()
    }

    pub(crate) fn turn_admission(
        &self,
    ) -> Option<&dyn agent_runtime_contracts::TurnAdmissionStore> {
        match &self.turn_admission {
            Some(service) => Some(service.as_ref()),
            None => self
                .storage
                .as_ref()
                .map(|store| store as &dyn agent_runtime_contracts::TurnAdmissionStore),
        }
    }

    pub(crate) fn bind_turn_context(
        &mut self,
        service: Arc<crate::turn_runner::TurnContextService>,
    ) {
        self.turn_context = Some(service);
    }

    pub(crate) fn turn_context(&self) -> Option<&dyn TurnContextStore> {
        match &self.turn_context {
            Some(service) => Some(service.as_ref()),
            // 仅独立执行用例能使用自带存储。托管状态缺少端口时拒绝新的模型输入。
            None if self.managed_app.is_none() => self
                .storage
                .as_ref()
                .map(|store| store as &dyn TurnContextStore),
            None => None,
        }
    }

    pub(crate) fn bind_app(&mut self, service: Arc<AppService>) -> io::Result<()> {
        if !service.owns_state(&self.app) || !service.is_active() {
            return Err(io::Error::other(
                "application service is unavailable or has a different coordinator",
            ));
        }
        self.managed_app = Some(service);
        Ok(())
    }

    /// 保存启动时装配好的 V2 对话运行时。
    pub(crate) fn bind_agent_runtime(
        &mut self,
        service: Arc<agent_runtime_contracts::services::AgentRuntimeService>,
    ) {
        self.agent_runtime = Some(service);
    }

    /// V2 对话运行时；维护模式下没有装配，返回 `None`。
    pub(crate) fn agent_runtime(
        &self,
    ) -> Option<Arc<agent_runtime_contracts::services::AgentRuntimeService>> {
        self.agent_runtime.clone()
    }

    pub(crate) fn bind_turn_lifecycle(
        &mut self,
        service: Arc<crate::persistence::TurnLifecycleService>,
    ) {
        self.turn_lifecycle = Some(service);
    }

    pub(crate) fn turn_lifecycle(&self) -> Option<&dyn TurnLifecycleStore> {
        match &self.turn_lifecycle {
            Some(service) => Some(service.as_ref()),
            None => self
                .storage
                .as_ref()
                .map(|store| store as &dyn TurnLifecycleStore),
        }
    }

    pub(crate) fn bind_notification_inbox(
        &mut self,
        service: Arc<crate::notifications::NotificationService>,
    ) {
        self.notification_inbox = Some(service);
    }

    pub(crate) fn notification_inbox(
        &self,
    ) -> Option<Arc<dyn sdk_integration_contracts::NotificationInbox>> {
        match &self.notification_inbox {
            Some(service) => Some(service.clone()),
            None if self.verified_events.is_none() => self.storage.clone().map(|store| {
                Arc::new(store) as Arc<dyn sdk_integration_contracts::NotificationInbox>
            }),
            None => None,
        }
    }

    pub(crate) fn permission_approval(
        &self,
    ) -> Option<&Arc<crate::permission_http::ApprovalService>> {
        self.permission_approval.as_ref()
    }

    pub(crate) fn rule_editor(&self) -> Option<&Arc<crate::permission_http::RuleEditor>> {
        self.rule_editor.as_ref()
    }

    pub(crate) fn directory_manager(
        &self,
    ) -> Option<&Arc<crate::permission_http::DirectoryManager>> {
        self.directory_manager.as_ref()
    }

    pub(crate) fn permission_explainer(&self) -> Option<&Arc<crate::permission_http::Explainer>> {
        self.permission_explainer.as_ref()
    }

    /// 登记权限服务所在的 Cordis 上下文。权限插件会在依赖变化后重启并重新发布服务，挂载时
    /// 取得的实例随即退役；权限接口改为每次请求解析当前实例，才看得到重启之后登记的审批请求。
    pub(crate) fn bind_permission_context(&mut self, context: cordis_rs::Context) {
        self.permission_context = Some(context);
    }

    pub(crate) fn permission_context(&self) -> Option<&cordis_rs::Context> {
        self.permission_context.as_ref()
    }

    /// 登记审批插件发布的风险解释服务；插件没有发布时权限解释接口返回服务不可用。
    pub(crate) fn bind_permission_explainer(
        &mut self,
        explainer: Option<Arc<crate::permission_http::Explainer>>,
    ) {
        self.permission_explainer = explainer;
    }

    pub(crate) fn bind_permission_services(
        &mut self,
        approval: Arc<crate::permission_http::ApprovalService>,
        rules: Option<Arc<crate::permission_http::RuleEditor>>,
        directories: Option<Arc<crate::permission_http::DirectoryManager>>,
    ) {
        self.permission_approval = Some(approval);
        self.rule_editor = rules;
        self.directory_manager = directories;
    }

    pub(crate) fn bind_runtime_approval(
        &mut self,
        service: Arc<crate::approval::store::RuntimeApprovalService>,
    ) {
        self.runtime_approval = Some(service);
    }

    pub(crate) fn runtime_approval(&self) -> Option<&dyn RuntimeApprovalStore> {
        match &self.runtime_approval {
            Some(service) => Some(service.as_ref()),
            // 仅独立入口使用随状态提供的存储。生产业务退役和恢复维护均禁止直接回退。
            None if self.managed_app.is_none()
                && !matches!(self.policy, PolicyBinding::Unavailable) =>
            {
                self.storage
                    .as_ref()
                    .map(|store| store as &dyn RuntimeApprovalStore)
            }
            None => None,
        }
    }

    pub(crate) fn bind_ask_user_question(
        &mut self,
        service: Arc<codeagent_plugin_tool_ask_user::AskUserQuestionService>,
    ) {
        self.ask_user_question = Some(service);
    }

    /// 问答服务。未装配或已转入只读恢复时三个接口统一返回不可用，而不是假装“没有问题”。
    ///
    /// 只读恢复下插件已退役，但这里仍持有它的句柄；因此与审批不同，恢复状态必须在
    /// 已绑定的情况下也生效，否则转入恢复后接口仍会继续接受答复与拒绝。
    pub(crate) fn ask_user_question(
        &self,
    ) -> Option<&Arc<codeagent_plugin_tool_ask_user::AskUserQuestionService>> {
        if matches!(self.policy, PolicyBinding::Unavailable) {
            return None;
        }
        self.ask_user_question.as_ref()
    }

    /// 只有独立、无数据库的入口可以使用进程内临时审批。
    pub(crate) fn permits_ephemeral_approval(&self) -> bool {
        self.managed_app.is_none()
            && self.storage.is_none()
            && matches!(self.policy, PolicyBinding::Standalone)
    }

    pub(crate) fn bind_effect_ledger(
        &mut self,
        ledger: Arc<crate::side_effects::EffectLedgerService>,
    ) {
        self.effect_ledger = Some(ledger);
    }

    pub(crate) fn effect_ledger(&self) -> Option<&dyn EffectLedger> {
        match &self.effect_ledger {
            Some(service) => Some(service.as_ref()),
            // 仅独立调用入口使用直接提供的账本。生产服务与维护态按绑定代次访问。
            None if self.managed_app.is_none()
                && !matches!(self.policy, PolicyBinding::Unavailable) =>
            {
                self.storage
                    .as_ref()
                    .map(|store| store as &dyn EffectLedger)
            }
            None => None,
        }
    }

    pub(crate) fn bind_verified_event_reader(
        &mut self,
        service: Arc<crate::events::EventReadService>,
    ) {
        self.verified_events = Some(service);
    }

    pub(crate) fn bind_recovery_evidence(
        &mut self,
        service: Arc<crate::mock_runtime::recovery::RecoveryEvidenceService>,
    ) {
        self.recovery_evidence = Some(service);
    }

    /// 绑定 SSE 事件总线服务（经 Cordis 组件装配发布）。
    pub fn bind_sse_event_bus(
        &mut self,
        service: Arc<codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService>,
    ) {
        self.sse_event_bus = Some(service);
    }

    pub(crate) fn bind_lifecycle_context(&mut self, context: cordis_rs::Context) {
        self.lifecycle_context = Some(context);
    }

    pub(crate) fn lifecycle_context(&self) -> Option<cordis_rs::Context> {
        self.lifecycle_context.clone()
    }

    /// SSE 事件总线服务句柄；未装配时返回 `None`。
    pub(crate) fn sse_event_bus(
        &self,
    ) -> Option<Arc<codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService>> {
        self.sse_event_bus.clone()
    }

    pub(crate) fn recovery_evidence(
        &self,
    ) -> Option<Arc<crate::mock_runtime::recovery::RecoveryEvidenceService>> {
        self.recovery_evidence.clone()
    }

    pub(crate) fn bind_tool_telemetry(
        &mut self,
        service: Arc<crate::observability::tool_metrics::ToolTelemetryService>,
    ) {
        self.tool_telemetry = Some(service);
    }

    pub(crate) fn verified_event_reader(
        &self,
        standalone: &SqliteStore,
    ) -> Arc<dyn VerifiedEventReader> {
        match &self.verified_events {
            Some(service) => service.clone(),
            None => Arc::new(standalone.clone()),
        }
    }

    pub(crate) fn lock_app(
        &self,
    ) -> Result<crate::mock_runtime::application::AppGuard<'_>, AppAccessError> {
        match &self.managed_app {
            Some(service) => service.lock(),
            None => self
                .app
                .lock()
                .map(crate::mock_runtime::application::guard_state)
                .map_err(|_| AppAccessError::Poisoned),
        }
    }

    pub(crate) fn try_lock_app(
        &self,
    ) -> Result<crate::mock_runtime::application::AppGuard<'_>, AppAccessError> {
        match &self.managed_app {
            Some(service) => service.try_lock(),
            None => self
                .app
                .try_lock()
                .map(crate::mock_runtime::application::guard_state)
                .map_err(|error| match error {
                    TryLockError::WouldBlock => AppAccessError::Busy,
                    TryLockError::Poisoned(_) => AppAccessError::Poisoned,
                }),
        }
    }

    /// 生产装配一旦要求 Cordis Policy，就不能回退到未受 generation 约束的兼容接口。
    pub(crate) fn disable_policy(&mut self) {
        self.policy = PolicyBinding::Unavailable;
    }

    pub(crate) fn bind_policy(&mut self, service: Arc<PolicyService>) -> io::Result<()> {
        self.disable_policy();
        if !service.owns_gateway(&self.capability_gateway) {
            return Err(io::Error::other(
                "Policy service has a different capability gateway",
            ));
        }
        self.policy = PolicyBinding::Managed(service);
        Ok(())
    }

    pub(crate) fn lock_policy(
        &self,
    ) -> Option<authorization_and_approval_contracts::services::GatewayGuard<'_>> {
        match &self.policy {
            PolicyBinding::Standalone => self
                .capability_gateway
                .lock()
                .ok()
                .map(codeagent_plugin_authorization_and_approval::gateway::guard_gateway),
            PolicyBinding::Unavailable => None,
            PolicyBinding::Managed(service) => service.lock(),
        }
    }

    pub(crate) fn managed_policy(&self) -> Option<&Arc<PolicyService>> {
        match &self.policy {
            PolicyBinding::Managed(service) => Some(service),
            _ => None,
        }
    }

    pub(crate) fn turn_runner<'a, P: KernelModelProvider, G: KernelTextGateway>(
        &self,
        provider: &'a P,
        gateway: &'a G,
    ) -> Result<TurnRunner<'a, P, G>, TurnRunnerError> {
        match (&self.policy, &self.managed_kernel) {
            (PolicyBinding::Unavailable, _) | (PolicyBinding::Managed(_), None) => {
                Err(TurnRunnerError::KernelUnavailable)
            }
            (_, Some(kernel)) => kernel
                .kernel(provider, gateway)
                .map(|kernel| TurnRunner::from_kernel(provider, kernel))
                .map_err(|_| TurnRunnerError::KernelUnavailable),
            (PolicyBinding::Standalone, None) => Ok(TurnRunner::new(provider, gateway)),
        }
    }

    /// 执行器完成已有租约对应的 Turn 后，按版本原子提交终态和后继执行槽。
    pub fn finish_turn(
        &self,
        turn_id: &core_contracts::TurnId,
        state_version: i64,
    ) -> Result<crate::mock_runtime::application::TurnSnapshot, crate::TurnPersistenceError> {
        self.finish_turn_inner(turn_id, state_version, None)
    }

    /// 用同一事务提交助手输出、完成事实和后继任务，不暴露尚未提交的消息引用。
    pub fn finish_turn_with_output(
        &self,
        turn_id: &core_contracts::TurnId,
        state_version: i64,
        output: &str,
    ) -> Result<crate::mock_runtime::application::TurnSnapshot, crate::TurnPersistenceError> {
        let output_json = serde_json::to_string(output)
            .map_err(|_| crate::mock_runtime::application::AppError::InvalidRequest)?;
        self.finish_turn_inner(turn_id, state_version, Some(&output_json))
    }

    fn finish_turn_inner(
        &self,
        turn_id: &core_contracts::TurnId,
        state_version: i64,
        output_json: Option<&str>,
    ) -> Result<crate::mock_runtime::application::TurnSnapshot, crate::TurnPersistenceError> {
        self.lock_app()
            .map_err(|_| StorageError::Recovery("application coordinator unavailable".into()))?
            .finish_turn_with(turn_id, state_version, |transition, promotion| {
                crate::persistence::persist_completion(self, transition, promotion, output_json)
            })
    }

    /// 执行器按有效版本跨审批或提交失败，不允许恢复或完成别的 Turn。
    pub fn persist_turn_state(
        &self,
        turn_id: &core_contracts::TurnId,
        state_version: i64,
        next: core_contracts::TurnState,
    ) -> Result<crate::mock_runtime::application::TurnSnapshot, crate::TurnPersistenceError> {
        self.persist_turn_state_with_model_error(turn_id, state_version, next, None)
    }

    pub(crate) fn persist_turn_state_with_model_error(
        &self,
        turn_id: &core_contracts::TurnId,
        state_version: i64,
        next: core_contracts::TurnState,
        model_error: Option<core_contracts::PublicModelError>,
    ) -> Result<crate::mock_runtime::application::TurnSnapshot, crate::TurnPersistenceError> {
        self.lock_app()
            .map_err(|_| StorageError::Recovery("application coordinator unavailable".into()))?
            .transition_turn_with(turn_id, state_version, next, |transition, promotion| {
                crate::persistence::persist_runtime_turn_state(
                    self,
                    transition,
                    promotion,
                    model_error,
                )
            })
    }

    pub(crate) fn allows_write(&self, headers: &HeaderMap) -> bool {
        self.identify(headers, TokenScope::Write).is_some()
    }

    pub(crate) fn allows_read(&self, headers: &HeaderMap) -> bool {
        self.identify(headers, TokenScope::Read).is_some()
    }

    pub(crate) fn identify(
        &self,
        headers: &HeaderMap,
        scope: TokenScope,
    ) -> Option<RequestIdentity> {
        if self.auth_token.is_none() && self.devices.is_none() {
            return Some(RequestIdentity::Launcher);
        }
        let mut authorization = headers.get_all(axum::http::header::AUTHORIZATION).iter();
        let token = authorization
            .next()?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")?;
        if authorization.next().is_some() || token.is_empty() {
            return None;
        }
        if self.auth_token.as_ref().is_some_and(|expected| {
            bool::from(Sha256::digest(token).ct_eq(&Sha256::digest(expected)))
        }) {
            return Some(RequestIdentity::Launcher);
        }
        let principal = self.devices.as_ref()?.authenticate(token, scope).ok()??;
        // Bootstrap 令牌持有 Read/Write 仅用于委托校验，绝不直接访问任何普通传输。
        if scope != TokenScope::Bootstrap && principal.scopes.contains(&TokenScope::Bootstrap) {
            return None;
        }
        // 单用户服务只接纳所属用户的设备；其它主体不能通过传输层切换身份。
        (principal.owner_id == "local-user").then_some(RequestIdentity::Device {
            owner_id: principal.owner_id,
            device_id: principal.device_id,
        })
    }

    pub(crate) fn is_native_resident_client(
        &self,
        identity: &RequestIdentity,
        headers: &HeaderMap,
    ) -> bool {
        matches!(
            identity,
            RequestIdentity::Device { device_id, .. }
                if self.resident_device_id.as_deref() == Some(device_id.as_str())
        ) && !headers.contains_key(axum::http::header::ORIGIN)
            && !headers
                .keys()
                .any(|name| name.as_str().starts_with("sec-fetch-"))
    }
}

impl Default for ServerState {
    fn default() -> Self {
        Self::with_app(AppState::default())
    }
}

impl ServerState {
    pub(crate) fn tool_telemetry_handle(
        &self,
    ) -> Option<Arc<observability_service_contracts::services::ToolTelemetryService>> {
        self.tool_telemetry
            .clone()
            .or_else(crate::observability::tool_metrics::standalone_service)
    }
}
