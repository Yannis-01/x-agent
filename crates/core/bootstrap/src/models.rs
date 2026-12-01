//! 服务端共享状态及原生能力绑定。
//!
//! HTTP 请求与响应模型放在 http 模块。这里维护处理器所需的运行代次引用，
//! 兼容独立嵌入入口的本地存储访问。

use crate::{
    device_credentials::{DeviceCredentials, TokenScope},
    service::{critical_kernel::KernelService, critical_policy::PolicyService},
    turn_runner::{TurnRunner, TurnRunnerError},
};
use axum::http::HeaderMap;
use codeagent_plugin_agent_runtime::agent_loop::{KernelModelProvider, KernelTextGateway};
use codeagent_plugin_agent_runtime::application::{AppAccessError, AppService, AppState};
use codeagent_plugin_authorization_and_approval::gateway::CapabilityGateway;
use codeagent_plugin_session_management::storage::{SqliteStore, StorageError};
use core_contracts::{
    EffectLedger, RuntimeApprovalStore, TurnContextStore, TurnLifecycleStore, VerifiedEventReader,
};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    io,
    sync::{Arc, Mutex, TryLockError},
};
use subtle::ConstantTimeEq;

mod http;
mod session_ports;

pub use http::*;

#[cfg(test)]
#[path = "../tests/unit/models/tests.rs"]
mod tests;
pub type SharedState = Arc<Mutex<AppState>>;
type AdmissionProvider = dyn Fn() -> Option<codeagent_plugin_agent_runtime::agent_loop::TextProviderIdentity>
    + Send
    + Sync;

/// 已校验的请求身份。启动器使用进程级授权，设备请求仍按数据所有者限制访问。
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
    managed_app: Option<Arc<AppService>>,
    pub(crate) settings: Option<Arc<crate::settings_http::HostSettings>>,
    turn_admission: Option<Arc<crate::turns::TurnAdmissionService>>,
    turn_context: Option<Arc<crate::turn_runner::TurnContextService>>,
    pub auth_token: Option<String>,
    pub(crate) devices: Option<DeviceCredentials>,
    /// 配置后，Session 和 Turn 接纳会同步写入 SQLite。
    pub storage: Option<SqliteStore>,
    verified_events: Option<Arc<crate::events::EventReadService>>,
    turn_lifecycle: Option<Arc<crate::persistence::TurnLifecycleService>>,
    runtime_approval: Option<Arc<crate::approval::store::RuntimeApprovalService>>,
    notification_inbox: Option<Arc<crate::notifications::NotificationService>>,
    effect_ledger: Option<Arc<crate::side_effects::EffectLedgerService>>,
    session_creator: Option<Arc<crate::sessions::SessionCreateService>>,
    session_deletion: Option<Arc<crate::session_deletion::SessionDeletionService>>,
    session_lifecycle: Option<Arc<crate::session_lifecycle::SessionLifecycleService>>,
    session_branch: Option<Arc<crate::session_branches::SessionBranchService>>,
    session_messages: Option<Arc<crate::session_messages::SessionMessageService>>,
    session_catalog: Option<Arc<crate::session_catalog::SessionCatalogService>>,
    session_projection: Option<Arc<crate::session_projection::SessionProjectionService>>,
    session_artifacts: Option<Arc<crate::session_artifacts::SessionArtifactService>>,
    session_export: Option<Arc<crate::session_export::SessionExportService>>,
    recovery_evidence:
        Option<Arc<codeagent_plugin_agent_runtime::recovery::RecoveryEvidenceService>>,
    tool_telemetry: Option<Arc<crate::observability::tool_metrics::ToolTelemetryService>>,
    /// 应用层能力门禁，所有高风险能力调用都通过该共享状态审批。
    pub capability_gateway: Arc<Mutex<CapabilityGateway>>,
    policy: PolicyBinding,
    pub(crate) managed_kernel: Option<Arc<KernelService>>,
    pub(crate) managed_memory: Option<Arc<codeagent_plugin_memory_management::MemoryService>>,
    pub(crate) reapprovals: crate::approval::renewal::ReapprovalQueue,
    pub(crate) transients: crate::events::TransientHub,
    pub(crate) model_credentials: Option<Arc<crate::service::model_credentials::ModelCredentials>>,
    pub(crate) admission_provider: Option<Arc<AdmissionProvider>>,
    pub(crate) maintenance_dispatch: Option<crate::scheduler::MaintenanceDispatch>,
}

impl ServerState {
    pub fn with_auth_token(token: impl Into<String>) -> Self {
        Self {
            app: Arc::new(Mutex::new(AppState::default())),
            managed_app: None,
            settings: None,
            turn_admission: None,
            turn_context: None,
            auth_token: Some(token.into()),
            devices: None,
            storage: None,
            verified_events: None,
            turn_lifecycle: None,
            runtime_approval: None,
            notification_inbox: None,
            effect_ledger: None,
            session_creator: None,
            session_deletion: None,
            session_lifecycle: None,
            session_branch: None,
            session_messages: None,
            session_catalog: None,
            session_projection: None,
            session_artifacts: None,
            session_export: None,
            recovery_evidence: None,
            tool_telemetry: None,
            capability_gateway: Arc::new(Mutex::new(CapabilityGateway::default())),
            policy: PolicyBinding::default(),
            managed_kernel: None,
            managed_memory: None,
            reapprovals: Default::default(),
            transients: Default::default(),
            model_credentials: None,
            admission_provider: None,
            maintenance_dispatch: None,
        }
    }

    /// 使用持久化存储创建服务状态，保留现有内存 AppState 作为运行时协调器。
    pub fn with_storage(storage: SqliteStore) -> Self {
        let app = AppState::with_queue_limit(storage.queue_limit())
            .expect("storage validates the shared queue capacity");
        Self {
            app: Arc::new(Mutex::new(app)),
            managed_app: None,
            settings: None,
            turn_admission: None,
            turn_context: None,
            auth_token: None,
            devices: None,
            storage: Some(storage),
            verified_events: None,
            turn_lifecycle: None,
            runtime_approval: None,
            notification_inbox: None,
            effect_ledger: None,
            session_creator: None,
            session_deletion: None,
            session_lifecycle: None,
            session_branch: None,
            session_messages: None,
            session_catalog: None,
            session_projection: None,
            session_artifacts: None,
            session_export: None,
            recovery_evidence: None,
            tool_telemetry: None,
            capability_gateway: Arc::new(Mutex::new(CapabilityGateway::default())),
            policy: PolicyBinding::default(),
            managed_kernel: None,
            managed_memory: None,
            reapprovals: Default::default(),
            transients: Default::default(),
            model_credentials: None,
            admission_provider: None,
            maintenance_dispatch: None,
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

    pub(crate) fn bind_turn_admission(&mut self, service: Arc<crate::turns::TurnAdmissionService>) {
        self.turn_admission = Some(service);
    }

    pub(crate) fn turn_admission(&self) -> Option<&dyn core_contracts::TurnAdmissionStore> {
        match &self.turn_admission {
            Some(service) => Some(service.as_ref()),
            None => self
                .storage
                .as_ref()
                .map(|store| store as &dyn core_contracts::TurnAdmissionStore),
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

    pub(crate) fn notification_inbox(&self) -> Option<Arc<dyn core_contracts::NotificationInbox>> {
        match &self.notification_inbox {
            Some(service) => Some(service.clone()),
            None if self.verified_events.is_none() => self
                .storage
                .clone()
                .map(|store| Arc::new(store) as Arc<dyn core_contracts::NotificationInbox>),
            None => None,
        }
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
        service: Arc<codeagent_plugin_agent_runtime::recovery::RecoveryEvidenceService>,
    ) {
        self.recovery_evidence = Some(service);
    }

    pub(crate) fn recovery_evidence(
        &self,
    ) -> Option<Arc<codeagent_plugin_agent_runtime::recovery::RecoveryEvidenceService>> {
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

    pub(crate) fn lock_app(&self) -> Result<core_services::base::AppGuard<'_>, AppAccessError> {
        match &self.managed_app {
            Some(service) => service.lock(),
            None => self
                .app
                .lock()
                .map(codeagent_plugin_agent_runtime::application::guard_state)
                .map_err(|_| AppAccessError::Poisoned),
        }
    }

    pub(crate) fn try_lock_app(&self) -> Result<core_services::base::AppGuard<'_>, AppAccessError> {
        match &self.managed_app {
            Some(service) => service.try_lock(),
            None => self
                .app
                .try_lock()
                .map(codeagent_plugin_agent_runtime::application::guard_state)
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

    pub(crate) fn lock_policy(&self) -> Option<core_services::base::GatewayGuard<'_>> {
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
    ) -> Result<
        codeagent_plugin_agent_runtime::application::TurnSnapshot,
        crate::TurnPersistenceError,
    > {
        self.finish_turn_inner(turn_id, state_version, None)
    }

    /// 用同一事务提交助手输出、完成事实和后继任务，不暴露尚未提交的消息引用。
    pub fn finish_turn_with_output(
        &self,
        turn_id: &core_contracts::TurnId,
        state_version: i64,
        output: &str,
    ) -> Result<
        codeagent_plugin_agent_runtime::application::TurnSnapshot,
        crate::TurnPersistenceError,
    > {
        let output_json = serde_json::to_string(output)
            .map_err(|_| codeagent_plugin_agent_runtime::application::AppError::InvalidRequest)?;
        self.finish_turn_inner(turn_id, state_version, Some(&output_json))
    }

    fn finish_turn_inner(
        &self,
        turn_id: &core_contracts::TurnId,
        state_version: i64,
        output_json: Option<&str>,
    ) -> Result<
        codeagent_plugin_agent_runtime::application::TurnSnapshot,
        crate::TurnPersistenceError,
    > {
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
    ) -> Result<
        codeagent_plugin_agent_runtime::application::TurnSnapshot,
        crate::TurnPersistenceError,
    > {
        self.lock_app()
            .map_err(|_| StorageError::Recovery("application coordinator unavailable".into()))?
            .transition_turn_with(turn_id, state_version, next, |transition, promotion| {
                crate::persistence::persist_runtime_turn_state(self, transition, promotion)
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
        self.identify_any(headers, &[scope])
            .map(|(identity, _)| identity)
    }

    pub(crate) fn identify_any(
        &self,
        headers: &HeaderMap,
        scopes: &[TokenScope],
    ) -> Option<(RequestIdentity, TokenScope)> {
        let (identity, granted) = self.authenticated_scopes(headers, scopes)?;
        let scope = scopes.iter().find(|s| granted.contains(s))?;
        Some((identity, *scope))
    }

    /// Evaluate all privileges for one request against the same authenticated credential.
    pub(crate) fn authenticated_scopes<'a>(
        &self,
        headers: &HeaderMap,
        scopes: &'a [TokenScope],
    ) -> Option<(RequestIdentity, Cow<'a, [TokenScope]>)> {
        scopes.first()?;
        if self.auth_token.is_none() && self.devices.is_none() {
            return Some((RequestIdentity::Launcher, Cow::Borrowed(scopes)));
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
            return Some((RequestIdentity::Launcher, Cow::Borrowed(scopes)));
        }
        let principal = self
            .devices
            .as_ref()?
            .authenticate_any(token, scopes)
            .ok()??;
        let granted = if principal.scopes.contains(&TokenScope::Bootstrap) {
            Cow::Borrowed(&[TokenScope::Bootstrap][..])
        } else {
            Cow::Owned(principal.scopes)
        };
        // 单用户服务只接纳所属用户的设备；其它主体不能通过传输层切换身份。
        (principal.owner_id == "local-user").then_some((
            RequestIdentity::Device {
                owner_id: principal.owner_id,
                device_id: principal.device_id,
            },
            granted,
        ))
    }
}

impl Default for ServerState {
    fn default() -> Self {
        Self {
            app: Arc::new(Mutex::new(AppState::default())),
            managed_app: None,
            settings: None,
            turn_admission: None,
            turn_context: None,
            auth_token: None,
            devices: None,
            storage: None,
            verified_events: None,
            turn_lifecycle: None,
            runtime_approval: None,
            notification_inbox: None,
            effect_ledger: None,
            session_creator: None,
            session_deletion: None,
            session_lifecycle: None,
            session_branch: None,
            session_messages: None,
            session_catalog: None,
            session_projection: None,
            session_artifacts: None,
            session_export: None,
            recovery_evidence: None,
            tool_telemetry: None,
            capability_gateway: Arc::new(Mutex::new(CapabilityGateway::default())),
            policy: PolicyBinding::default(),
            managed_kernel: None,
            managed_memory: None,
            reapprovals: Default::default(),
            transients: Default::default(),
            model_credentials: None,
            admission_provider: None,
            maintenance_dispatch: None,
        }
    }
}

impl ServerState {
    pub(crate) fn tool_telemetry_handle(
        &self,
    ) -> Option<Arc<core_services::base::ToolTelemetryService>> {
        self.tool_telemetry
            .clone()
            .or_else(crate::observability::tool_metrics::standalone_service)
    }
}
