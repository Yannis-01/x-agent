//! ServerState、HTTP DTO 和统一错误响应模型。
//!
//! 这些类型定义协议边界，路由处理器只负责解析请求和调用应用服务。

use crate::{
    device_credentials::{DeviceCredentials, TokenScope},
    service::{critical_kernel::KernelService, critical_policy::PolicyService},
    turn_runner::{TurnRunner, TurnRunnerError},
};
use agent_app::{AppAccessError, AppService, AppState};
use agent_capability_gateway::CapabilityGateway;
use agent_contracts::{
    EffectLedger, RuntimeApprovalStore, SessionBranchWriter, SessionCreator, SessionMessageReader,
    TurnContextStore, TurnLifecycleStore, VerifiedEventReader,
};
use agent_kernel::{KernelModelProvider, KernelTextGateway};
use agent_storage_sqlite::{SqliteStore, StorageError};
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex, MutexGuard, TryLockError},
};
use subtle::ConstantTimeEq;

#[cfg(test)]
#[path = "../tests/unit/models/tests.rs"]
mod tests;
pub type SharedState = Arc<Mutex<AppState>>;
type AdmissionProvider = dyn Fn() -> Option<agent_kernel::TextProviderIdentity> + Send + Sync;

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
    #[default]
    Standalone,
    Unavailable,
    Managed(Arc<PolicyService>),
}

/// 进程内服务依赖。配置令牌后保护写接口、持久事件和快照，健康检查供本机监控。
#[derive(Clone)]
pub struct ServerState {
    pub app: SharedState,
    managed_app: Option<Arc<AppService>>,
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
    recovery_evidence: Option<Arc<agent_recovery::RecoveryEvidenceService>>,
    tool_telemetry: Option<Arc<crate::observability::tool_metrics::ToolTelemetryService>>,
    /// 应用层能力门禁，所有高风险能力调用都通过该共享状态审批。
    pub capability_gateway: Arc<Mutex<CapabilityGateway>>,
    policy: PolicyBinding,
    pub(crate) managed_kernel: Option<Arc<KernelService>>,
    pub(crate) managed_memory: Option<Arc<agent_plugins_memory::MemoryService>>,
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
    ) -> Result<Self, agent_storage_sqlite::StorageError> {
        let app = crate::persistence::restore_app(&storage)?;
        let mut state = Self::with_storage(storage);
        state.app = Arc::new(Mutex::new(app));
        Ok(state)
    }

    pub(crate) fn bind_turn_admission(&mut self, service: Arc<crate::turns::TurnAdmissionService>) {
        self.turn_admission = Some(service);
    }

    pub(crate) fn turn_admission(&self) -> Option<&dyn agent_contracts::TurnAdmissionStore> {
        match &self.turn_admission {
            Some(service) => Some(service.as_ref()),
            None => self
                .storage
                .as_ref()
                .map(|store| store as &dyn agent_contracts::TurnAdmissionStore),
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

    pub(crate) fn notification_inbox(&self) -> Option<Arc<dyn agent_contracts::NotificationInbox>> {
        match &self.notification_inbox {
            Some(service) => Some(service.clone()),
            None if self.verified_events.is_none() => self
                .storage
                .clone()
                .map(|store| Arc::new(store) as Arc<dyn agent_contracts::NotificationInbox>),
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

    pub(crate) fn bind_session_creator(
        &mut self,
        service: Arc<crate::sessions::SessionCreateService>,
    ) {
        self.session_creator = Some(service);
    }

    pub(crate) fn bind_session_deletion(
        &mut self,
        service: Arc<crate::session_deletion::SessionDeletionService>,
    ) {
        self.session_deletion = Some(service);
    }

    pub(crate) fn session_deletion(
        &self,
    ) -> Option<Arc<crate::session_deletion::SessionDeletionService>> {
        self.session_deletion.clone()
    }

    pub(crate) fn bind_session_lifecycle(
        &mut self,
        service: Arc<crate::session_lifecycle::SessionLifecycleService>,
    ) {
        self.session_lifecycle = Some(service);
    }

    pub(crate) fn session_lifecycle_backend(&self) -> Option<crate::session_lifecycle::Backend> {
        use crate::session_lifecycle::Backend;
        match &self.session_lifecycle {
            Some(service) => Some(Backend::Managed(service.clone())),
            None if self.verified_events.is_none() => self.storage.clone().map(Backend::Standalone),
            None => None,
        }
    }

    pub(crate) fn bind_session_branch(
        &mut self,
        service: Arc<crate::session_branches::SessionBranchService>,
    ) {
        self.session_branch = Some(service);
    }

    pub(crate) fn session_branch_writer(&self) -> Option<Arc<dyn SessionBranchWriter>> {
        match &self.session_branch {
            Some(service) => Some(service.clone()),
            None if self.verified_events.is_none() => self.storage.as_ref().map(|store| {
                let writer: Arc<dyn SessionBranchWriter> = Arc::new(store.clone());
                writer
            }),
            None => None,
        }
    }

    pub(crate) fn bind_session_messages(
        &mut self,
        service: Arc<crate::session_messages::SessionMessageService>,
    ) {
        self.session_messages = Some(service);
    }

    pub(crate) fn session_message_reader(&self) -> Option<Arc<dyn SessionMessageReader>> {
        match &self.session_messages {
            Some(service) => Some(service.clone()),
            None if self.verified_events.is_none() => self.storage.as_ref().map(|store| {
                let reader: Arc<dyn SessionMessageReader> = Arc::new(store.clone());
                reader
            }),
            None => None,
        }
    }

    pub(crate) fn bind_session_catalog(
        &mut self,
        service: Arc<crate::session_catalog::SessionCatalogService>,
    ) {
        self.session_catalog = Some(service);
    }

    pub(crate) fn session_catalog_reader(
        &self,
    ) -> Option<Arc<dyn agent_contracts::SessionCatalogReader>> {
        match &self.session_catalog {
            Some(service) => Some(service.clone()),
            // 嵌入式状态与夹具没有插件装配。生产状态安装读端口后不会走此分支。
            None => self.storage.as_ref().map(|store| {
                let backend: Arc<dyn agent_contracts::SessionCatalogReader> =
                    Arc::new(store.clone());
                backend
            }),
        }
    }

    pub(crate) fn session_creator(&self) -> Option<&dyn SessionCreator> {
        match &self.session_creator {
            Some(service) => Some(service.as_ref()),
            None => self
                .storage
                .as_ref()
                .map(|store| store as &dyn SessionCreator),
        }
    }

    pub(crate) fn bind_session_artifacts(
        &mut self,
        service: Arc<crate::session_artifacts::SessionArtifactService>,
    ) {
        self.session_artifacts = Some(service);
    }

    pub(crate) fn session_artifact_reader(
        &self,
    ) -> Option<Arc<crate::session_artifacts::SessionArtifactService>> {
        self.session_artifacts
            .as_ref()
            .filter(|service| service.is_active())
            .cloned()
    }

    pub(crate) fn bind_session_projection(
        &mut self,
        service: Arc<crate::session_projection::SessionProjectionService>,
    ) {
        self.session_projection = Some(service);
    }

    pub(crate) fn session_projection_reader(
        &self,
    ) -> Option<Arc<dyn agent_contracts::SessionProjectionReader>> {
        match &self.session_projection {
            Some(service) => Some(service.clone()),
            None if self.verified_events.is_none() => self.storage.as_ref().map(|store| {
                let reader: Arc<dyn agent_contracts::SessionProjectionReader> =
                    Arc::new(store.clone());
                reader
            }),
            None => None,
        }
    }

    pub(crate) fn allows_ephemeral_session_access(&self) -> bool {
        self.session_projection.is_none()
            && self.verified_events.is_none()
            && self.storage.is_none()
    }

    pub(crate) fn bind_session_export(
        &mut self,
        service: Arc<crate::session_export::SessionExportService>,
    ) {
        self.session_export = Some(service);
    }

    pub(crate) fn session_export_store(
        &self,
    ) -> Option<Arc<crate::session_export::SessionExportService>> {
        self.session_export.clone()
    }

    pub(crate) fn bind_recovery_evidence(
        &mut self,
        service: Arc<agent_recovery::RecoveryEvidenceService>,
    ) {
        self.recovery_evidence = Some(service);
    }

    pub(crate) fn recovery_evidence(&self) -> Option<Arc<agent_recovery::RecoveryEvidenceService>> {
        self.recovery_evidence.clone()
    }

    pub(crate) fn bind_tool_telemetry(
        &mut self,
        service: Arc<crate::observability::tool_metrics::ToolTelemetryService>,
    ) {
        self.tool_telemetry = Some(service);
    }

    pub(crate) fn tool_telemetry(
        &self,
    ) -> Option<&crate::observability::tool_metrics::ToolTelemetryService> {
        self.tool_telemetry.as_deref()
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

    pub(crate) fn lock_app(&self) -> Result<MutexGuard<'_, AppState>, AppAccessError> {
        match &self.managed_app {
            Some(service) => service.lock(),
            None => self.app.lock().map_err(|_| AppAccessError::Poisoned),
        }
    }

    pub(crate) fn try_lock_app(&self) -> Result<MutexGuard<'_, AppState>, AppAccessError> {
        match &self.managed_app {
            Some(service) => service.try_lock(),
            None => self.app.try_lock().map_err(|error| match error {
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

    pub(crate) fn lock_policy(&self) -> Option<MutexGuard<'_, CapabilityGateway>> {
        match &self.policy {
            PolicyBinding::Standalone => self.capability_gateway.lock().ok(),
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
        turn_id: &agent_contracts::TurnId,
        state_version: i64,
    ) -> Result<agent_app::TurnSnapshot, crate::TurnPersistenceError> {
        self.finish_turn_inner(turn_id, state_version, None)
    }

    /// 用同一事务提交助手输出、完成事实和后继任务，不暴露尚未提交的消息引用。
    pub fn finish_turn_with_output(
        &self,
        turn_id: &agent_contracts::TurnId,
        state_version: i64,
        output: &str,
    ) -> Result<agent_app::TurnSnapshot, crate::TurnPersistenceError> {
        let output_json =
            serde_json::to_string(output).map_err(|_| agent_app::AppError::InvalidRequest)?;
        self.finish_turn_inner(turn_id, state_version, Some(&output_json))
    }

    fn finish_turn_inner(
        &self,
        turn_id: &agent_contracts::TurnId,
        state_version: i64,
        output_json: Option<&str>,
    ) -> Result<agent_app::TurnSnapshot, crate::TurnPersistenceError> {
        self.lock_app()
            .map_err(|_| StorageError::Recovery("application coordinator unavailable".into()))?
            .finish_turn_with(turn_id, state_version, |transition, promotion| {
                crate::persistence::persist_completion(self, transition, promotion, output_json)
            })
    }

    /// 执行器按有效版本跨审批或提交失败，不允许恢复或完成别的 Turn。
    pub fn persist_turn_state(
        &self,
        turn_id: &agent_contracts::TurnId,
        state_version: i64,
        next: agent_contracts::TurnState,
    ) -> Result<agent_app::TurnSnapshot, crate::TurnPersistenceError> {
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
}

impl Default for ServerState {
    fn default() -> Self {
        Self {
            app: Arc::new(Mutex::new(AppState::default())),
            managed_app: None,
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

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub service: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSessionRequest {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub config_profile: Option<String>,
}

#[derive(Serialize)]
pub struct SessionResponse {
    pub session_id: String,
    pub state: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitTurnRequest {
    pub request_id: String,
    pub idempotency_key: String,
    pub input: String,
    #[serde(default)]
    pub branch_id: Option<String>,
    #[serde(default)]
    pub client_capabilities: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelTurnRequest {
    pub request_id: String,
    pub idempotency_key: String,
    pub reason: String,
    pub state_version: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeTurnRequest {
    pub request_id: String,
    pub idempotency_key: String,
    pub state_version: i64,
}

#[derive(Serialize)]
pub struct TurnResponse {
    pub turn_id: String,
    pub state: String,
    pub state_version: i64,
}

#[derive(Serialize)]
pub struct ErrorResponse {
    #[serde(rename = "type")]
    pub error_type: String,
    pub title: String,
    pub status: u16,
    pub code: String,
    pub detail: String,
    pub instance: Option<String>,
    pub request_id: Option<String>,
    pub retryable: bool,
    pub retry_after: Option<u64>,
    pub details: BTreeMap<String, String>,
}

impl ErrorResponse {
    /// 根据稳定错误码构造兼容 Problem Details 的错误响应体。
    pub(crate) fn new(code: impl Into<String>, detail: impl Into<String>, retryable: bool) -> Self {
        let code = code.into();
        let status = match code.as_str() {
            "not_found" => StatusCode::NOT_FOUND,
            "permission_denied" => StatusCode::FORBIDDEN,
            "queue_full" | "rate_limited" | "resource_exhausted" => StatusCode::TOO_MANY_REQUESTS,
            "conflict"
            | "version_incompatible"
            | "side_effect_unknown"
            | "session_recovery_required" => StatusCode::CONFLICT,
            "unavailable" | "state_migration_failed" => StatusCode::SERVICE_UNAVAILABLE,
            "timeout" => StatusCode::GATEWAY_TIMEOUT,
            "cancelled" => StatusCode::from_u16(499).unwrap_or(StatusCode::BAD_REQUEST),
            "internal" => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::BAD_REQUEST,
        };
        Self {
            error_type: format!("https://codeagent/errors/{code}"),
            title: code.replace('_', " "),
            status: status.as_u16(),
            code,
            detail: detail.into(),
            instance: None,
            request_id: None,
            retryable,
            retry_after: None,
            details: BTreeMap::new(),
        }
    }

    pub(crate) fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    pub(crate) fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status.as_u16();
        self
    }
}

#[derive(Serialize)]
pub struct ServiceStatusResponse {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_fault: Option<agent_storage_sqlite::RuntimeStorageFault>,
    pub active_sessions: usize,
    pub last_successful_full_backup_unix_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_retention_days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_backup_recovery: Option<BackupRecoveryTiming>,
    pub can_stop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_logout: Option<bool>,
    pub can_create_backup: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_notification_delivery: Option<crate::desktop_notifications::DesktopDeliveryStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observations: Option<crate::RuntimeObservations>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackupRecoveryTiming {
    pub duration_millis: u64,
    pub completed_at_unix_seconds: u64,
    pub reached: BackupRecoveryReadiness,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupRecoveryReadiness {
    ReadOnlyMaintenance,
}

#[derive(Deserialize)]
pub struct EventQuery {
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityHttpRequest {
    pub request_id: String,
    pub subject_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub plugin_id: String,
    pub plugin_version: String,
    pub capability: String,
    pub action: String,
    pub parameter_digest: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    pub risk: String,
    pub policy_version: String,
    /// 兼容旧客户端的输入字段，审批有效期由服务端计算。
    #[serde(default)]
    pub now: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRespondRequest {
    #[serde(flatten)]
    pub capability: CapabilityHttpRequest,
    pub decision: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub turn_state_version: Option<i64>,
    #[serde(default)]
    pub approval_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PolicyDecisionResponse {
    pub decision: String,
    pub approval_id: Option<String>,
    pub expires_at: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Serialize)]
pub struct EventView {
    pub event_id: String,
    pub event_type: String,
    pub event_version: i64,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub sequence: i64,
    pub cursor: String,
    pub durability: &'static str,
    pub payload_json: Option<String>,
    pub payload_digest: String,
    pub occurred_at: String,
}

#[derive(Serialize)]
pub struct EventBatchResponse {
    pub session_id: String,
    pub events: Vec<EventView>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

#[derive(Serialize)]
pub struct SessionSnapshotResponse {
    pub session_id: String,
    pub state: String,
    pub state_version: i64,
    pub snapshot_id: Option<String>,
    pub last_sequence: i64,
    pub snapshot_json: Option<String>,
    pub schema_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_until_unix_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_catalog: Option<agent_contracts::SessionBranchCatalog>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) recovery: Option<SessionRecoveryView>,
}

#[derive(Serialize)]
pub(crate) struct SessionRecoveryView {
    pub state: String,
    pub revision: i64,
    pub issue_code: String,
    pub sequence: Option<i64>,
}

#[derive(Serialize)]
pub struct CapabilitiesResponse {
    pub protocol_version: &'static str,
    pub transports: Vec<&'static str>,
    pub features: Vec<&'static str>,
}

#[derive(Serialize)]
pub struct RecoveryResponse {
    pub state: String,
    pub sessions_checked: usize,
    pub issues: usize,
    pub recoverable_turns: usize,
}
