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
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_session_management::storage::{SqliteStore, StorageError};
use codeagent_plugin_session_management::turn_storage::SqliteTurnAdmissionService;
use core_contracts::{ModelRouteScope, TurnLifecycleStore};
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

/// 处理器共享的应用状态和已装配端口。克隆共享现有句柄及代次。
/// 托管路径优先使用 Cordis 服务，代次不可用时由对应端口拒绝新操作。
#[derive(Clone)]
pub struct ServerState {
    pub app: SharedState,
    pub(crate) host: crate::service::host_activity::HostLifecycle,
    managed_app: Option<Arc<AppService>>,
    pub auth_token: Option<String>,
    pub(crate) devices: Option<DeviceCredentials>,
    /// 配置后，Session 和 Turn 接纳会同步写入 SQLite。
    pub storage: Option<SqliteStore>,
    runtime_approval: Option<Arc<crate::approval::store::RuntimeApprovalService>>,
    pub(crate) tool_runtime: Option<Arc<crate::service::ToolRuntimeHandle>>,
    /// 应用层能力门禁，所有高风险能力调用都通过该共享状态审批。
    pub capability_gateway: Arc<Mutex<CapabilityGateway>>,
    policy: PolicyBinding,
    pub(crate) reapprovals: crate::approval::renewal::ReapprovalQueue,
    pub(crate) transients: crate::events::TransientHub,
    /// Server lifecycle events are dispatched through this Cordis context.
    lifecycle_context: Option<cordis_rs::Context>,
    pub(crate) model_credentials: Option<Arc<crate::service::model_credentials::ModelCredentials>>,
    pub(crate) admission_provider: Option<Arc<AdmissionProvider>>,
    model_catalog: Option<Arc<model_access_contracts::services::LlmRuntime>>,
    pub(crate) desktop_install_bin: Option<std::path::PathBuf>,
    /// 执行宿主的调度与内核装配句柄；克隆时沿用各句柄的共享语义。
    pub(crate) execution_host: crate::scheduler::ExecutionHostState,
}

pub(crate) struct ModelCatalogReader {
    catalog: Option<Arc<model_access_contracts::services::LlmRuntime>>,
    context: Option<cordis_rs::Context>,
}

fn model_provider_settings(
    context: Option<cordis_rs::Context>,
) -> io::Result<Option<Arc<codeagent_plugin_model_custom::ProviderManagement>>> {
    let Some(service) = context.and_then(|context| {
        context
            .get::<codeagent_plugin_model_custom::CustomModels>()
            .ok()
    }) else {
        return Ok(None);
    };
    service
        .call(|models, _| models.provider_settings())
        .map_err(io::Error::other)
}

impl ModelCatalogReader {
    fn custom_models(&self) -> Option<Arc<codeagent_plugin_model_custom::CustomModels>> {
        let context = self.context.clone()?;
        let reference = context
            .get::<codeagent_plugin_model_custom::CustomModels>()
            .ok()?;
        Some(reference.trace(context).original().clone())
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
            .catalog
            .clone()
            .ok_or_else(|| io::Error::other("model catalog unavailable"))?;
        codeagent_plugin_model_custom::read_catalog(
            self.custom_models(),
            model_provider_settings(self.context.clone())?,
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

    /// Converts a host catalog publication into the plugin's neutral read model.
    pub(crate) fn catalog_read(
        snapshot: codeagent_plugin_cac_llm::ModelCatalogSnapshot,
        declared: std::collections::BTreeMap<
            String,
            codeagent_plugin_model_custom::provider_store::DeclaredCandidate,
        >,
    ) -> codeagent_plugin_model_selection::CatalogRead {
        use codeagent_plugin_cac_llm::CatalogProviderSource;
        use codeagent_plugin_model_custom::provider_store::CandidateUnavailable;
        use codeagent_plugin_model_selection::{
            CatalogProviderRead, DeclaredProviderRead, DeclaredUnavailable,
        };

        codeagent_plugin_model_selection::CatalogRead {
            providers: snapshot
                .providers
                .into_iter()
                .map(|provider| CatalogProviderRead {
                    custom: matches!(provider.source, CatalogProviderSource::Custom),
                    id: provider.id,
                    name: provider.name,
                    model_ids: provider.model_ids,
                    unavailable_reason: provider.unavailable_reason,
                })
                .collect(),
            defaults: snapshot.defaults,
            declared: declared
                .into_iter()
                .map(|(id, entry)| {
                    let unavailable = match entry.unavailable_reason {
                        CandidateUnavailable::Disabled => DeclaredUnavailable::Disabled,
                        CandidateUnavailable::MissingCredential => {
                            DeclaredUnavailable::MissingCredential
                        }
                        CandidateUnavailable::MissingModel => DeclaredUnavailable::MissingModel,
                        _ => DeclaredUnavailable::Other,
                    };
                    (
                        id,
                        DeclaredProviderRead {
                            name: entry.name,
                            model_ids: entry.model_ids,
                            model_names: entry.model_names,
                            base_url: entry.base_url,
                            credential_configured: entry.credential_configured,
                            read_only: entry.read_only,
                            unavailable,
                        },
                    )
                })
                .collect(),
        }
    }
}

impl ServerState {
    /// Create an unbound state around the given runtime coordinator.
    fn with_app(app: AppState) -> Self {
        Self {
            app: Arc::new(Mutex::new(app)),
            managed_app: None,
            host: Default::default(),
            auth_token: None,
            devices: None,
            storage: None,
            runtime_approval: None,
            tool_runtime: None,
            capability_gateway: Arc::new(Mutex::new(CapabilityGateway::default())),
            policy: PolicyBinding::default(),
            reapprovals: Default::default(),
            transients: Default::default(),
            lifecycle_context: None,
            model_credentials: None,
            admission_provider: None,
            model_catalog: None,
            desktop_install_bin: None,
            execution_host: Default::default(),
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

    pub(crate) fn agent_runtime(
        &self,
    ) -> Option<Arc<agent_runtime_contracts::services::AgentRuntimeService>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<agent_runtime_contracts::services::AgentRuntimeService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    pub(crate) fn session_service(
        &self,
    ) -> Option<Arc<context_management_contracts::session::service::SessionService>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<context_management_contracts::session::service::SessionService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    pub(crate) fn session_media(
        &self,
    ) -> Option<Arc<context_management_contracts::session::service::SessionMediaService>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<context_management_contracts::session::service::SessionMediaService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    pub(crate) fn permission_approval(&self) -> Option<Arc<PermissionApprovalService>> {
        let context = self.lifecycle_context()?;
        let reference = context.get::<PermissionApprovalService>().ok()?;
        Some(reference.trace(context).original().clone())
    }

    pub(crate) fn ask_user_question(
        &self,
    ) -> Option<Arc<codeagent_plugin_tool_ask_user::AskUserQuestionService>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<codeagent_plugin_tool_ask_user::AskUserQuestionService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    /// 当前代次的任务注册表；未装配后台任务插件时返回 `None`。
    pub(crate) fn task_jobs(
        &self,
    ) -> Option<Arc<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    pub(crate) fn commit_turn_admission(
        &self,
        plan: TurnAdmissionPlan<'_>,
        model_name: Option<&str>,
    ) -> Result<TurnAdmissionWrite, TurnAdmissionError> {
        if let Some(service) = self.registered_turn_admission() {
            return service.commit_admission_with_model_name(plan, model_name);
        }
        // 生产装配在接纳服务退役后拒绝回退到裸存储；独立入口仍可使用随状态提供的存储。
        if self.managed_app.is_some() {
            return Err(TurnAdmissionError::Unavailable(None));
        }
        self.storage
            .as_ref()
            .ok_or(TurnAdmissionError::Unavailable(None))?
            .commit_admission_with_model_name(plan, model_name)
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

    pub(crate) fn model_provider_settings(
        &self,
    ) -> io::Result<Option<Arc<codeagent_plugin_model_custom::ProviderManagement>>> {
        model_provider_settings(self.lifecycle_context())
    }

    pub(crate) fn model_catalog_reader(&self) -> ModelCatalogReader {
        ModelCatalogReader {
            catalog: self.model_catalog_handle(),
            context: self.lifecycle_context(),
        }
    }

    pub(crate) fn model_selector(&self) -> Option<cordis_rs::ServiceRef<ModelSelector>> {
        self.lifecycle_context()?.get().ok()
    }

    fn registered_turn_admission(&self) -> Option<Arc<SqliteTurnAdmissionService>> {
        let context = self.lifecycle_context()?;
        let reference = context.get::<SqliteTurnAdmissionService>().ok()?;
        Some(reference.trace(context).original().clone())
    }

    /// 当前代次的 Turn 接纳后端；独立入口在没有服务时回退到随状态提供的存储。
    pub(crate) fn resolve_turn_admission(
        &self,
    ) -> Option<Arc<dyn agent_runtime_contracts::TurnAdmissionStore>> {
        if let Some(service) = self.registered_turn_admission() {
            return Some(service);
        }
        if self.managed_app.is_some() {
            return None;
        }
        self.storage
            .clone()
            .map(|store| Arc::new(store) as Arc<dyn agent_runtime_contracts::TurnAdmissionStore>)
    }

    fn registered_turn_context(&self) -> Option<Arc<dyn TurnContextStore>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<crate::turn_runner::TurnContextService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    /// 当前代次的 Turn 上下文；独立入口在没有服务时回退到随状态提供的存储。
    pub(crate) fn turn_context(&self) -> Option<Arc<dyn TurnContextStore>> {
        if let Some(service) = self.registered_turn_context() {
            return Some(service);
        }
        // 仅独立执行用例能使用自带存储。托管状态缺少端口时拒绝新的模型输入。
        if self.managed_app.is_some() {
            return None;
        }
        self.storage
            .clone()
            .map(|store| Arc::new(store) as Arc<dyn TurnContextStore>)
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

    pub(crate) fn turn_lifecycle(&self) -> Option<Arc<dyn TurnLifecycleStore>> {
        if let Some(context) = self.lifecycle_context()
            && let Ok(reference) = context.get::<crate::persistence::TurnLifecycleService>()
        {
            return Some(reference.trace(context).original().clone() as Arc<dyn TurnLifecycleStore>);
        }
        self.storage
            .clone()
            .map(|store| Arc::new(store) as Arc<dyn TurnLifecycleStore>)
    }

    pub(crate) fn notification_inbox(
        &self,
    ) -> Option<Arc<dyn sdk_integration_contracts::NotificationInbox>> {
        let context = self.lifecycle_context();
        if let Some(context) = context.as_ref()
            && let Ok(reference) = context.get::<crate::notifications::NotificationService>()
        {
            return Some(reference.trace(context.clone()).original().clone());
        }
        // 托管状态已经发布校验读取器时，不能退回裸存储。
        if self.registered_event_reader().is_some() {
            return None;
        }
        self.storage
            .clone()
            .map(|store| Arc::new(store) as Arc<dyn sdk_integration_contracts::NotificationInbox>)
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

    /// 只有独立、无数据库的入口可以使用进程内临时审批。
    pub(crate) fn permits_ephemeral_approval(&self) -> bool {
        self.managed_app.is_none()
            && self.storage.is_none()
            && matches!(self.policy, PolicyBinding::Standalone)
    }

    pub(crate) fn effect_ledger(&self) -> Option<Arc<dyn EffectLedger>> {
        if let Some(context) = self.lifecycle_context()
            && let Ok(reference) = context.get::<crate::side_effects::EffectLedgerService>()
        {
            return Some(reference.trace(context).original().clone() as Arc<dyn EffectLedger>);
        }
        // 仅独立调用入口使用直接提供的账本。生产服务与维护态按绑定代次访问。
        if self.managed_app.is_none() && !matches!(self.policy, PolicyBinding::Unavailable) {
            return self
                .storage
                .clone()
                .map(|store| Arc::new(store) as Arc<dyn EffectLedger>);
        }
        None
    }

    pub(crate) fn bind_lifecycle_context(&mut self, context: cordis_rs::Context) {
        self.lifecycle_context = Some(context);
    }

    pub(crate) fn lifecycle_context(&self) -> Option<cordis_rs::Context> {
        self.lifecycle_context.clone()
    }

    /// 当前代次的事件作用域目录；未装配时返回 `None`。
    pub(crate) fn event_scopes(
        &self,
    ) -> Option<Arc<core_runtime_services::event_scopes::EventScopesService>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<core_runtime_services::event_scopes::EventScopesService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    /// 当前代次的 SSE 事件总线；未装配时返回 `None`。
    pub(crate) fn sse_event_bus(
        &self,
    ) -> Option<Arc<codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    pub(crate) fn recovery_evidence(
        &self,
    ) -> Option<Arc<crate::mock_runtime::recovery::RecoveryEvidenceService>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<crate::mock_runtime::recovery::RecoveryEvidenceService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    fn registered_event_reader(&self) -> Option<Arc<crate::events::EventReadService>> {
        let context = self.lifecycle_context()?;
        let reference = context.get::<crate::events::EventReadService>().ok()?;
        Some(reference.trace(context).original().clone())
    }

    pub(crate) fn verified_event_reader(
        &self,
        standalone: &SqliteStore,
    ) -> Arc<crate::events::EventReadService> {
        if let Some(service) = self.registered_event_reader() {
            return service;
        }
        Arc::new(crate::events::EventReadService::new(Arc::new(
            standalone.clone(),
        )))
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

    pub(crate) fn registered_kernel(&self) -> Option<Arc<KernelService>> {
        let context = self.lifecycle_context()?;
        let reference = context.get::<KernelService>().ok()?;
        Some(reference.trace(context).original().clone())
    }

    pub(crate) fn turn_runner<'a, P: KernelModelProvider, G: KernelTextGateway>(
        &self,
        provider: &'a P,
        gateway: &'a G,
    ) -> Result<TurnRunner<'a, P, G>, TurnRunnerError> {
        let kernel = self.registered_kernel();
        match (&self.policy, kernel) {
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
        Self::identify_with_credentials(
            self.auth_token.as_deref(),
            self.devices.as_ref(),
            headers,
            scope,
        )
    }

    pub(crate) fn identify_with_credentials(
        auth_token: Option<&str>,
        devices: Option<&DeviceCredentials>,
        headers: &HeaderMap,
        scope: TokenScope,
    ) -> Option<RequestIdentity> {
        if auth_token.is_none() && devices.is_none() {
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
        if auth_token.is_some_and(|expected| {
            bool::from(Sha256::digest(token).ct_eq(&Sha256::digest(expected)))
        }) {
            return Some(RequestIdentity::Launcher);
        }
        let principal = devices?.authenticate(token, scope).ok()??;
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
                if self.host.resident.as_ref().is_some_and(|r| r.device_id.as_ref() == device_id.as_str())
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
    fn registered_tool_telemetry(
        &self,
    ) -> Option<Arc<observability_service_contracts::services::ToolTelemetryService>> {
        let context = self.lifecycle_context()?;
        let reference = context
            .get::<observability_service_contracts::services::ToolTelemetryService>()
            .ok()?;
        Some(reference.trace(context).original().clone())
    }

    pub(crate) fn tool_telemetry_handle(
        &self,
    ) -> Option<Arc<observability_service_contracts::services::ToolTelemetryService>> {
        self.registered_tool_telemetry()
            .or_else(crate::observability::tool_metrics::standalone_service)
    }
}
