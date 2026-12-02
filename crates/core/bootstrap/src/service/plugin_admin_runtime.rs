//! 已配置 Worker 的应用层生命周期管理。

use super::{
    access::detached_writes::{DetachedWritePermit, DetachedWrites},
    worker_startup::{WorkerBinding, WorkerLauncher},
};
use crate::{VerifiedWorkerProvider, VerifiedWorkerTextTool, worker_memory::VerifiedWorkerMemory};
use codeagent_plugin_extension_management::{
    ActivationError, PluginActivation, PluginManagerService, PluginPackagePin, PluginRouter,
};
use codeagent_plugin_sandbox_isolation::executor::{RunningWorker, WorkerRecovery};
use codeagent_plugin_session_management::storage::SqliteStore;
use serde::Serialize;
use std::{
    io,
    sync::{Arc, Mutex as SyncMutex},
    time::Duration,
};
use tokio::{
    sync::{Mutex, OwnedMutexGuard, watch},
    time::Instant,
};

mod registry;
mod state;
pub(crate) use registry::{
    PluginAdminAdapter, PluginAdminHandle, PluginAdminMutation, PluginAdminRegistry,
};
#[cfg(test)]
#[path = "../../tests/unit/service/plugin_admin_runtime/tests/registry.rs"]
mod registry_tests;
use state::RunningSelection;

#[derive(Clone)]
pub(super) struct WorkerRecoveryGate {
    mutation: PluginAdminMutation,
    drain: watch::Receiver<bool>,
    storage: watch::Receiver<bool>,
    sqlite: SqliteStore,
}

pub(super) struct WorkerRecoveryPermit<'a> {
    _drain: watch::Ref<'a, bool>,
    _storage: watch::Ref<'a, bool>,
}

enum WorkerMaintenanceAdmission {
    Background { _permit: DetachedWritePermit },
    SafetyCleanup,
}

impl WorkerRecoveryGate {
    fn closed(&self) -> bool {
        self.mutation.is_frozen()
            || self.sqlite.runtime_fault().is_some()
            || *self.drain.borrow()
            || *self.storage.borrow()
    }

    fn admit_tick(&self, background: &DetachedWrites) -> Option<WorkerMaintenanceAdmission> {
        // 主库故障、停机排空或插件冻结均是进程内不可逆的关闭，只允许既有安全收束。
        if self.closed() {
            return Some(WorkerMaintenanceAdmission::SafetyCleanup);
        }
        background
            .admit()
            .map(|permit| WorkerMaintenanceAdmission::Background { _permit: permit })
    }

    pub(super) fn permit(&self) -> Option<WorkerRecoveryPermit<'_>> {
        // 挂载路由是同步提交。持有读取护栏，排空或维护不能插入判定与挂载之间。
        let drain = self.drain.borrow();
        let storage = self.storage.borrow();
        if *drain || *storage || self.mutation.is_frozen() || self.sqlite.runtime_fault().is_some()
        {
            return None;
        }
        Some(WorkerRecoveryPermit {
            _drain: drain,
            _storage: storage,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PluginAdminAction {
    Promote,
    Rollback,
    Disable,
}

#[derive(Clone, Debug)]
pub(crate) struct PluginAdminCommand {
    pub plugin_id: String,
    pub action: PluginAdminAction,
    pub expected_revision: u64,
    pub target_version: String,
    pub package_sha256: String,
    pub command_digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct PluginAdminStatus {
    pub plugin_id: String,
    pub revision: u64,
    pub active_version: Option<String>,
    pub active_package_sha256: Option<String>,
    pub previous_version: Option<String>,
    pub previous_package_sha256: Option<String>,
    #[serde(skip)]
    pub state_sha256: Option<String>,
    #[serde(skip)]
    pub requires_state_migration: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PluginAdminError {
    NotFound,
    Conflict,
    Denied,
    Unavailable,
    InDoubt,
}

impl PluginAdminStatus {
    pub(crate) fn validate(&self, command: &PluginAdminCommand) -> Result<(), PluginAdminError> {
        if command.plugin_id != self.plugin_id {
            return Err(PluginAdminError::NotFound);
        }
        if command.expected_revision != self.revision {
            return Err(PluginAdminError::Conflict);
        }
        let (version, digest) = match command.action {
            PluginAdminAction::Promote => {
                return if self.active_version.as_deref() == Some(command.target_version.as_str()) {
                    Err(PluginAdminError::Conflict)
                } else {
                    Ok(())
                };
            }
            PluginAdminAction::Rollback => (&self.previous_version, &self.previous_package_sha256),
            PluginAdminAction::Disable => (&self.active_version, &self.active_package_sha256),
        };
        if version.as_deref() == Some(&command.target_version)
            && digest.as_deref() == Some(&command.package_sha256)
        {
            Ok(())
        } else {
            Err(PluginAdminError::Conflict)
        }
    }
}

#[derive(Clone)]
pub(super) enum OnlineWorkerCapability {
    Text(VerifiedWorkerTextTool),
    Provider(VerifiedWorkerProvider),
    Memory(VerifiedWorkerMemory),
}

impl OnlineWorkerCapability {
    fn has_leases(&self) -> bool {
        match self {
            Self::Text(tool) => tool.has_leases(),
            Self::Provider(provider) => provider.has_leases(),
            Self::Memory(ranker) => ranker.has_leases(),
        }
    }

    fn is_ready(&self) -> bool {
        match self {
            Self::Text(tool) => tool.is_ready(),
            Self::Provider(provider) => provider.is_ready(),
            Self::Memory(ranker) => ranker.is_ready(),
        }
    }
}

#[derive(Default)]
struct PublishedWorkerRoutes {
    active: Option<OnlineWorkerCapability>,
    previous: Option<(OnlineWorkerCapability, Instant)>,
}

#[derive(Clone)]
pub(crate) struct PluginAdminRuntime {
    state: Arc<Mutex<RunningSelection>>,
    routes: Arc<SyncMutex<PublishedWorkerRoutes>>,
    manager: Arc<PluginManagerService>,
    operation: Option<codeagent_plugin_agent_runtime_v2::v1::agent_loop::TextOperation>,
    provider: bool,
    memory: bool,
    plugin_id: String,
    mutation: PluginAdminMutation,
    sqlite: SqliteStore,
}

impl PluginAdminRuntime {
    pub(super) async fn start(
        launcher: WorkerLauncher,
        binding: WorkerBinding,
        store: SqliteStore,
    ) -> io::Result<Self> {
        let plugin_id = binding.plugin_id().to_owned();
        let operation = binding.operation();
        let provider = binding.is_provider();
        let memory = binding.is_memory();
        let manager = launcher.manager();
        let routes = Arc::new(SyncMutex::new(PublishedWorkerRoutes::default()));
        let state =
            RunningSelection::start(launcher, binding, routes.clone(), store.clone()).await?;
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
            routes,
            manager,
            operation,
            provider,
            memory,
            plugin_id,
            mutation: PluginAdminMutation::default(),
            sqlite: store,
        })
    }

    /// 未终结的授权仍需当前持久选版作为恢复证据，冻结自动持久化直至服务重启对账。
    pub(crate) fn freeze_plugin_admin_automation(&self) {
        self.mutation.freeze();
    }

    pub(super) async fn stop(&self) -> io::Result<()> {
        self.state.lock().await.stop().await
    }

    pub(super) async fn validate_ready(&self) -> io::Result<()> {
        self.state.lock().await.validate_ready()
    }

    pub(super) async fn run(
        &self,
        mut shutdown: watch::Receiver<bool>,
        drain: watch::Receiver<bool>,
        storage: watch::Receiver<bool>,
        background: DetachedWrites,
    ) -> io::Result<()> {
        let gate = WorkerRecoveryGate {
            mutation: self.mutation.clone(),
            drain,
            storage,
            sqlite: self.sqlite.clone(),
        };
        let mut interval = tokio::time::interval(Duration::from_millis(200));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = async { let _ = shutdown.wait_for(|stopping| *stopping).await; } => return self.stop().await,
                _ = interval.tick() => {
                    if let Some(_mutation) = self.mutation.try_acquire()
                        && let Some(_admission) = gate.admit_tick(&background)
                    {
                        // 维护会等待本轮完整收束，包含可能已启动的候选与持久选版提交。
                        self.state.lock().await.maintain(&gate).await;
                    }
                }
            }
        }
    }

    /// 当前和上一版本同时读取。返回值本身持有实例租约，升级期间不等待候选探测。
    fn candidates<T>(
        &self,
        convert: impl Fn(&OnlineWorkerCapability) -> Option<T>,
    ) -> (Option<T>, Option<T>) {
        self.manager
            .select_route(|| self.read_candidates(convert))
            .unwrap_or_default()
    }

    fn read_candidates<T>(
        &self,
        convert: impl Fn(&OnlineWorkerCapability) -> Option<T>,
    ) -> (Option<T>, Option<T>) {
        self.routes.lock().map_or_else(
            |_| (None, None),
            |routes| {
                let active = routes
                    .active
                    .as_ref()
                    .filter(|capability| capability.is_ready())
                    .and_then(&convert);
                let previous = routes
                    .previous
                    .as_ref()
                    .filter(|(capability, expires)| {
                        *expires > Instant::now() && capability.is_ready()
                    })
                    .and_then(|(capability, _)| convert(capability));
                (active, previous)
            },
        )
    }

    pub(crate) fn manager_available(&self) -> bool {
        self.manager.is_available()
    }

    pub(crate) fn text_tool_candidates(
        &self,
    ) -> (
        Option<VerifiedWorkerTextTool>,
        Option<VerifiedWorkerTextTool>,
    ) {
        self.candidates(|capability| match capability {
            OnlineWorkerCapability::Text(tool) => Some(tool.clone()),
            OnlineWorkerCapability::Provider(_) | OnlineWorkerCapability::Memory(_) => None,
        })
    }

    pub(crate) fn provider_candidates(
        &self,
    ) -> (
        Option<VerifiedWorkerProvider>,
        Option<VerifiedWorkerProvider>,
    ) {
        self.candidates(|capability| match capability {
            OnlineWorkerCapability::Provider(provider) => Some(provider.clone()),
            OnlineWorkerCapability::Text(_) | OnlineWorkerCapability::Memory(_) => None,
        })
    }

    pub(crate) fn memory_candidates(
        &self,
    ) -> (Option<VerifiedWorkerMemory>, Option<VerifiedWorkerMemory>) {
        self.candidates(|capability| match capability {
            OnlineWorkerCapability::Memory(ranker) => Some(ranker.clone()),
            OnlineWorkerCapability::Text(_) | OnlineWorkerCapability::Provider(_) => None,
        })
    }

    pub(crate) fn is_provider(&self) -> bool {
        self.provider
    }

    pub(crate) fn is_memory(&self) -> bool {
        self.memory
    }

    pub(crate) fn text_tool_operation(
        &self,
    ) -> Option<codeagent_plugin_agent_runtime_v2::v1::agent_loop::TextOperation> {
        self.operation
    }

    pub(crate) fn configured_identity(
        &self,
    ) -> (
        &str,
        Option<codeagent_plugin_agent_runtime_v2::v1::agent_loop::TextOperation>,
    ) {
        (&self.plugin_id, self.operation)
    }
}

#[async_trait::async_trait]
impl PluginAdminAdapter for PluginAdminRuntime {
    fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    async fn admin_status(&self, plugin_id: &str) -> Result<PluginAdminStatus, PluginAdminError> {
        let state = self.state.lock().await;
        state.visible_status(plugin_id)
    }

    // 被动状态和手工健康检查只读取已装配实例，维护期间仍可诊断。
    async fn observe_runtime(
        &self,
        plugin_id: &str,
    ) -> Result<
        (
            PluginAdminStatus,
            Option<super::worker_health::WorkerHealthView>,
        ),
        PluginAdminError,
    > {
        let state = self.state.lock().await;
        let selection = state.visible_status(plugin_id)?;
        let health = state.observe_health(&selection);
        Ok((selection, Some(health)))
    }

    async fn manual_worker_target(
        &self,
    ) -> Result<Option<super::worker_health::WorkerProbeTarget>, PluginAdminError> {
        let state = self.state.lock().await;
        let selection = state.visible_status(&self.plugin_id)?;
        Ok(Some(state.worker_probe_target(&selection)))
    }

    async fn apply_plugin_admin(
        &self,
        command: PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        if self.mutation.is_frozen() {
            return Err(PluginAdminError::Unavailable);
        }
        let state = self.state.clone();
        // HTTP 连接的取消不能打断已经持久化的切流操作。
        tokio::spawn(async move { state.lock().await.apply(command).await })
            .await
            .map_err(|_| PluginAdminError::InDoubt)?
    }

    async fn preview_plugin_admin(
        &self,
        command: &PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        if self.mutation.is_frozen() {
            return Err(PluginAdminError::Unavailable);
        }
        let state = self.state.lock().await;
        state.preview(command).await
    }

    async fn prepare_plugin_admin_baseline(
        &self,
        command: &PluginAdminCommand,
        allow_initialize: bool,
    ) -> Result<(), PluginAdminError> {
        if self.mutation.is_frozen() {
            return Err(PluginAdminError::Unavailable);
        }
        self.state
            .lock()
            .await
            .prepare_baseline(command, allow_initialize)
            .await
    }

    /// 同一插件的授权事务、切换及收据发布共同排斥监督任务的自动持久化。
    async fn acquire_plugin_admin_permit(&self) -> OwnedMutexGuard<()> {
        self.mutation.acquire().await
    }

    fn freeze_plugin_admin_automation(&self) {
        PluginAdminRuntime::freeze_plugin_admin_automation(self);
    }

    async fn settle_plugin_admin(
        &self,
        command_digest: &str,
        committed: bool,
    ) -> Result<(), PluginAdminError> {
        self.state
            .lock()
            .await
            .settle_migration(command_digest, committed)
            .await
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/plugin_admin_runtime/tests.rs"]
mod tests;
