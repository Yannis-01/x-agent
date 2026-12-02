//! 可信本机启动器显式选择已安装的原生 Worker，维护服务不运行第三方进程。

use super::{
    LocalService, ReasonCode,
    critical_policy::PolicyService,
    plugin_admin_runtime::{OnlineWorkerCapability, PluginAdminRuntime, WorkerRecoveryGate},
    report_status,
    worker_health::{OptionalDependencyDiagnostic, WorkerDependencyRole},
};
use crate::{
    VerifiedWorkerProvider, VerifiedWorkerTextTool, memory_ranker,
    side_effects::WorkerArtifactDriver,
    worker_memory::VerifiedWorkerMemory,
    worker_route::{VerifiedWorkerRoute, WorkerRoutePolicy},
    worker_stateful::{PluginStateGate, StatefulToolContext},
    worker_text_tool::capability,
};
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{TextOperation, TextProviderIdentity};
use codeagent_plugin_configuration_and_feature_flags::{Profile, PublishedProfile};
use codeagent_plugin_extension_management::{
    ActivationError, CapabilityDecl, InstallationError, PermissionSet, PluginManagerService,
    PluginManifest, PluginPackagePin, PluginRouter, ReplacePolicy, RuntimeKind, StateMigration,
    VerifiedStateSchema,
};
use codeagent_plugin_sandbox_isolation::executor::{
    ExecutorService, RunningWorker, WorkerInvocationMode, WorkerProcessError, WorkerStateSnapshot,
    WorkerStateStartup,
};
use codeagent_plugin_sandbox_isolation::worker_host::rpc::{
    ReadOnlyWorker, WorkerReadError, WorkerReadiness,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::watch;

#[derive(Clone)]
pub struct WorkerBinding {
    plugin: String,
    version: String,
    digest: String,
    selection: WorkerSelection,
    streaming: bool,
    hydrate: bool,
}

#[derive(Clone, Copy)]
enum WorkerSelection {
    Control,
    Text(TextOperation),
    Provider,
    Memory,
    ArtifactExecutor,
}

impl WorkerSelection {
    fn dependency_role(self) -> WorkerDependencyRole {
        match self {
            Self::Control => WorkerDependencyRole::Control,
            Self::Text(_) => WorkerDependencyRole::TextTool,
            Self::Provider => WorkerDependencyRole::ModelProvider,
            Self::Memory => WorkerDependencyRole::MemoryRanker,
            Self::ArtifactExecutor => WorkerDependencyRole::ArtifactExecutor,
        }
    }

    fn matches(self, capabilities: &[CapabilityDecl]) -> bool {
        match self {
            Self::Control => true,
            Self::Text(operation) => capabilities == [capability(operation)],
            Self::Provider => matches!(capabilities, [capability]
                if capability.capability_type == "provider" && capability.service_version == 1),
            Self::Memory => capabilities == [memory_ranker::capability()],
            Self::ArtifactExecutor => matches!(capabilities, [capability]
                if capability.capability_type == "executor"
                    && capability.name == "executor.save_note"
                    && capability.service_version == 1),
        }
    }
}

impl WorkerBinding {
    /// 仅显式白名单签名文本能力可向宿主提议持久状态变更。
    pub fn parse_stateful_text_tool(value: &str) -> io::Result<Self> {
        let mut binding = Self::parse_text_tool(value)?;
        binding.hydrate = true;
        Ok(binding)
    }

    pub fn is_stateful_text(&self) -> bool {
        self.hydrate && matches!(self.selection, WorkerSelection::Text(_))
    }

    /// 装入宿主持久快照前 Worker 不可就绪。仅用于原生控制绑定。
    pub fn parse_stateful_control(value: &str) -> io::Result<Self> {
        let mut binding = Self::parse(value)?;
        binding.hydrate = true;
        Ok(binding)
    }

    pub(super) fn requires_hydration(&self) -> bool {
        self.hydrate
    }

    pub(super) fn is_control(&self) -> bool {
        matches!(self.selection, WorkerSelection::Control)
    }

    pub(super) fn accepts(&self, manifest: &PluginManifest) -> bool {
        manifest.runtime_kind == RuntimeKind::Worker
            && manifest.permissions == PermissionSet::default()
            && self.selection.matches(&manifest.capabilities)
            && (!self.hydrate || manifest.state_migration != StateMigration::None)
            && (!self.is_memory()
                || (manifest.replace_policy == ReplacePolicy::Allowlisted
                    && manifest.state_migration == StateMigration::None))
    }

    pub(super) fn pin(&self) -> PluginPackagePin {
        PluginPackagePin {
            version: self.version.clone(),
            package_sha256: self.digest.clone(),
        }
    }

    pub(super) fn with_pin(&self, pin: &PluginPackagePin) -> Self {
        Self {
            version: pin.version.clone(),
            digest: pin.package_sha256.clone(),
            ..self.clone()
        }
    }

    fn route_policy(&self, policy: &Weak<PolicyService>) -> WorkerRoutePolicy {
        if !self.hydrate
            && matches!(
                self.selection,
                WorkerSelection::Text(_) | WorkerSelection::Provider | WorkerSelection::Memory
            )
        {
            WorkerRoutePolicy::ReadOnly(policy.clone())
        } else {
            WorkerRoutePolicy::IdentityOnly
        }
    }

    pub(super) fn online_capability(
        &self,
        worker: &RunningWorker,
        capability_name: Option<String>,
        stateful: Option<StatefulToolContext>,
        launcher: &WorkerLauncher,
    ) -> io::Result<Option<OnlineWorkerCapability>> {
        if matches!(self.selection, WorkerSelection::Control) {
            return Ok(None);
        }
        if self.is_stateful_text() != stateful.is_some() {
            return Err(io::Error::other(
                "Worker private state route context is unavailable",
            ));
        }
        let mut digest = [0; 32];
        hex::decode_to_slice(&self.digest, &mut digest).map_err(io::Error::other)?;
        let identity = TextProviderIdentity {
            plugin_id: self.plugin.clone().into(),
            plugin_version: self.version.clone().into(),
            config_digest: digest,
        };
        let remote = worker
            .remote()
            .ok_or_else(|| io::Error::other("isolated Worker invocation channel was lost"))?;
        let route = VerifiedWorkerRoute::pinned(
            identity,
            remote,
            launcher.manager(),
            worker.candidate().readiness_observer(),
            launcher.inventory.dispatch_fence(&self.plugin, self.pin()),
            self.route_policy(&launcher.policy),
        );
        let capability = match self.selection {
            WorkerSelection::Text(operation) => OnlineWorkerCapability::Text(
                VerifiedWorkerTextTool::new(operation, route)
                    .with_streaming(self.streaming)
                    .with_stateful_context(stateful),
            ),
            WorkerSelection::Provider => {
                OnlineWorkerCapability::Provider(VerifiedWorkerProvider::new(
                    route,
                    capability_name.ok_or_else(|| {
                        io::Error::other("isolated Worker provider capability was lost")
                    })?,
                ))
            }
            WorkerSelection::Memory => {
                OnlineWorkerCapability::Memory(VerifiedWorkerMemory::new(route))
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Worker binding has no online capability",
                ));
            }
        };
        Ok(Some(capability))
    }

    pub fn parse_text_tool(value: &str) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected read-only operation=Worker ID@version#sha256",
            )
        };
        let (operation, pin) = value.split_once('=').ok_or_else(invalid)?;
        let operation = match operation {
            "uppercase" => TextOperation::Uppercase,
            "count_characters" => TextOperation::CountCharacters,
            _ => return Err(invalid()),
        };
        let mut binding = Self::parse(pin)?;
        binding.selection = WorkerSelection::Text(operation);
        Ok(binding)
    }

    /// 固定同一签名包和只读能力，另外显式选择流式调用协议。
    pub fn parse_stream_text_tool(value: &str) -> io::Result<Self> {
        let mut binding = Self::parse_text_tool(value)?;
        binding.streaming = true;
        Ok(binding)
    }

    pub fn parse_provider(value: &str) -> io::Result<Self> {
        let mut binding = Self::parse(value)?;
        binding.selection = WorkerSelection::Provider;
        Ok(binding)
    }

    pub fn is_provider(&self) -> bool {
        matches!(self.selection, WorkerSelection::Provider)
    }

    /// 原生记忆排序只接受精确签名包的受管一元能力。
    pub fn parse_memory(value: &str) -> io::Result<Self> {
        let mut binding = Self::parse(value)?;
        binding.selection = WorkerSelection::Memory;
        Ok(binding)
    }

    pub fn is_memory(&self) -> bool {
        matches!(self.selection, WorkerSelection::Memory)
    }

    /// 仅允许显式固定的无宿主权限 Worker 进入附件执行适配层。
    pub fn parse_executor(value: &str) -> io::Result<Self> {
        let mut binding = Self::parse(value)?;
        binding.selection = WorkerSelection::ArtifactExecutor;
        Ok(binding)
    }

    pub fn is_executor(&self) -> bool {
        matches!(self.selection, WorkerSelection::ArtifactExecutor)
    }

    pub fn operation(&self) -> Option<TextOperation> {
        if let WorkerSelection::Text(operation) = self.selection {
            Some(operation)
        } else {
            None
        }
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin
    }

    pub fn parse(value: &str) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected exact Worker ID@version#sha256",
            )
        };
        let (versioned, digest) = value.split_once('#').ok_or_else(invalid)?;
        let (plugin, version) = versioned.split_once('@').ok_or_else(invalid)?;
        let valid = |part: &str| {
            (1..=128).contains(&part.len())
                && part.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+')
                })
        };
        if !valid(plugin)
            || !valid(version)
            || digest.len() != 64
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(invalid());
        }
        Ok(Self {
            plugin: plugin.to_owned(),
            version: version.to_owned(),
            digest: digest.to_owned(),
            selection: WorkerSelection::Control,
            streaming: false,
            hydrate: false,
        })
    }
}

impl LocalService {
    /// 调用时已经持有服务实例锁。包按当前信任根重新验签，摘要来自启动器。
    pub async fn attach_installed_worker(
        &mut self,
        binding: WorkerBinding,
        profile: &Profile,
    ) -> io::Result<()> {
        if self.maintenance {
            return Ok(());
        }
        if self.installed_worker.is_some() || self.plugin_admin.is_some() {
            return Err(io::Error::other(
                "a Worker is already configured for this service instance",
            ));
        }
        if matches!(binding.selection, WorkerSelection::Control)
            || binding.is_stateful_text()
            || binding.is_memory()
        {
            return self.attach_installed_online_worker(binding, profile).await;
        }
        self.attach_fixed_worker(binding, profile).await
    }

    async fn attach_fixed_worker(
        &mut self,
        binding: WorkerBinding,
        profile: &Profile,
    ) -> io::Result<()> {
        self.reject_wasi_worker_conflict(
            binding.plugin_id(),
            binding.operation(),
            binding.is_provider(),
        )?;
        if matches!(binding.selection, WorkerSelection::ArtifactExecutor)
            && !profile.runtime.artifact_tool_enabled
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Worker executor requires the artifact tool",
            ));
        }
        let worker = self.prepare_worker(binding).await.inspect_err(|_| {
            report_status(&self.status_file, ReasonCode::RuntimeUnavailable);
        })?;
        self.installed_worker = Some(worker);
        Ok(())
    }

    /// 在线切换只接纳已签名的只读能力。固定 Provider 继续按启动参数装配。
    pub async fn attach_installed_online_worker(
        &mut self,
        binding: WorkerBinding,
        profile: &Profile,
    ) -> io::Result<()> {
        if self.maintenance {
            return Ok(());
        }
        if self.installed_worker.is_some() || self.plugin_admin.is_some() || binding.is_executor() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Worker binding does not support online management",
            ));
        }
        if binding.is_memory()
            && (!self.runtime_profile.memory_retrieval_enabled || self.has_wasi_memory_binding())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Worker Memory requires enabled retrieval and a single memory binding",
            ));
        }
        self.reject_wasi_worker_conflict(
            binding.plugin_id(),
            binding.operation(),
            binding.is_provider(),
        )?;
        let launcher = self.worker_launcher()?;
        if binding.is_provider() && !launcher.allow_online_provider(&binding).await? {
            return self.attach_fixed_worker(binding, profile).await;
        }
        let store = self
            .state
            .storage
            .clone()
            .ok_or_else(|| io::Error::other("Worker administration requires storage"))?;
        let pending =
            Self::plugin_admin_recovery_pending(store.clone(), binding.plugin_id()).await?;
        let admin = PluginAdminRuntime::start(launcher, binding, store).await?;
        if pending {
            // 无法结算的历史授权仍需原选版作为证据，本次启动仅服务现有的健康版本。
            admin.freeze_plugin_admin_automation();
        }
        self.plugin_admin = Some(admin);
        Ok(())
    }

    async fn plugin_admin_recovery_pending(
        store: codeagent_plugin_session_management::storage::SqliteStore,
        plugin_id: &str,
    ) -> io::Result<bool> {
        let plugin_id = plugin_id.to_owned();
        tokio::task::spawn_blocking(move || store.has_pending_plugin_admin(&plugin_id))
            .await
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }

    pub fn has_online_worker_provider(&self) -> bool {
        self.plugin_admin
            .as_ref()
            .is_some_and(PluginAdminRuntime::is_provider)
    }

    pub(crate) fn has_online_worker_memory(&self) -> bool {
        self.plugin_admin
            .as_ref()
            .is_some_and(PluginAdminRuntime::is_memory)
    }

    pub(super) fn configured_worker_identity(&self) -> Option<(&str, Option<TextOperation>, bool)> {
        self.plugin_admin
            .as_ref()
            .map(|runtime| {
                let (plugin_id, operation) = runtime.configured_identity();
                (plugin_id, operation, runtime.is_provider())
            })
            .or_else(|| {
                self.installed_worker.as_ref().map(|worker| {
                    (
                        worker.plugin_id.as_str(),
                        worker.operation,
                        worker.provider.is_some(),
                    )
                })
            })
    }

    pub fn verified_worker_text_tool(&self) -> Option<VerifiedWorkerTextTool> {
        self.installed_worker
            .as_ref()
            .and_then(|worker| worker.text_tool.clone())
    }

    pub fn verified_worker_provider(&self) -> Option<VerifiedWorkerProvider> {
        self.installed_worker
            .as_ref()
            .and_then(|worker| worker.provider.clone())
    }

    pub(crate) fn verified_worker_executor(&self) -> Option<WorkerArtifactDriver> {
        self.installed_worker
            .as_ref()
            .and_then(|worker| worker.executor.clone())
    }

    pub fn worker_executor_fingerprint(&self) -> Option<[u8; 32]> {
        self.verified_worker_executor()
            .map(|executor| executor.fingerprint())
    }

    fn worker_launcher(&self) -> io::Result<WorkerLauncher> {
        Ok(WorkerLauncher {
            executor: self
                .runtime
                .service::<ExecutorService>()
                .map_err(io::Error::other)?,
            manager: self
                .runtime
                .service::<PluginManagerService>()
                .map_err(io::Error::other)?,
            inventory: self
                .plugin_inventory
                .clone()
                .ok_or_else(|| io::Error::other("Worker trust is unavailable"))?,
            data_directory: self.data_dir.clone(),
            instance_lock: self.instance_lock.clone(),
            policy: self
                .state
                .managed_policy()
                .map(Arc::downgrade)
                .ok_or_else(|| io::Error::other("Worker requires the managed Policy service"))?,
            profile: self
                .published_profile()
                .ok_or_else(|| io::Error::other("Worker requires a published Profile"))?,
        })
    }

    async fn prepare_worker(&self, binding: WorkerBinding) -> io::Result<InstalledWorkerRuntime> {
        let plugin_id = binding.plugin_id().to_owned();
        let pin = binding.pin();
        let operation = binding.operation();
        let launcher = self.worker_launcher()?;
        let registration = launcher.register_startup(&plugin_id, &pin).await?;
        let (mut router, worker, capability_name) = launcher
            .launch(launcher.new_router()?, binding.clone())
            .await?;
        if worker.candidate().promote(&mut router).is_err() {
            let _ = worker.stop().await;
            return Err(io::Error::other(
                "isolated Worker stopped before publication",
            ));
        }
        let health = super::worker_health::FixedWorkerHealth::capture(
            plugin_id.clone(),
            binding.pin(),
            &worker,
            router.load_entry(&plugin_id, &pin.version).ok(),
            launcher.probe_fence(&plugin_id, pin.clone()),
        );
        let router = Arc::new(Mutex::new(router));
        let policy = binding.route_policy(&launcher.policy);
        let (text_tool, provider, executor) =
            if matches!(binding.selection, WorkerSelection::Control) {
                (None, None, None)
            } else {
                let mut package_digest = [0; 32];
                if let (Some(remote), Some(capability_name)) = (worker.remote(), capability_name)
                    && hex::decode_to_slice(binding.digest, &mut package_digest).is_ok()
                {
                    let identity = TextProviderIdentity {
                        plugin_id: binding.plugin.into(),
                        plugin_version: binding.version.into(),
                        config_digest: package_digest,
                    };
                    let route = VerifiedWorkerRoute::new(
                        identity,
                        remote,
                        launcher.manager(),
                        router.clone(),
                        worker.candidate().readiness_observer(),
                        launcher.inventory.dispatch_fence(&plugin_id, pin),
                        policy,
                    );
                    match binding.selection {
                        WorkerSelection::Text(operation) => (
                            Some(
                                VerifiedWorkerTextTool::new(operation, route)
                                    .with_streaming(binding.streaming),
                            ),
                            None,
                            None,
                        ),
                        WorkerSelection::Provider => (
                            None,
                            Some(VerifiedWorkerProvider::new(route, capability_name)),
                            None,
                        ),
                        WorkerSelection::ArtifactExecutor => {
                            (None, None, Some(WorkerArtifactDriver::new(route)))
                        }
                        WorkerSelection::Control | WorkerSelection::Memory => {
                            unreachable!("only fixed business bindings are prepared here")
                        }
                    }
                } else {
                    let _ = worker.stop().await;
                    return Err(io::Error::other(
                        "isolated Worker invocation channel was lost",
                    ));
                }
            };
        registration.keep();
        Ok(InstalledWorkerRuntime {
            plugin_id,
            inventory: launcher.inventory,
            health,
            operation,
            router,
            worker,
            text_tool,
            provider,
            executor,
        })
    }
}

#[derive(Clone)]
pub(super) struct WorkerLauncher {
    executor: Arc<ExecutorService>,
    manager: Arc<PluginManagerService>,
    pub(super) inventory: crate::InstalledPluginInventory,
    data_directory: PathBuf,
    instance_lock: Arc<std::fs::File>,
    policy: Weak<PolicyService>,
    profile: PublishedProfile,
}

pub(super) struct WorkerStartupRegistration {
    inventory: crate::InstalledPluginInventory,
    plugin_id: Option<String>,
}

impl WorkerStartupRegistration {
    pub(super) fn keep(mut self) {
        self.plugin_id = None;
    }
}

impl Drop for WorkerStartupRegistration {
    fn drop(&mut self) {
        // Worker 尚未公开路由。启动失败时释放已经核验的装配位置。
        if let Some(id) = &self.plugin_id {
            self.inventory.finish_runtime_selection(id, None);
        }
    }
}

impl WorkerLauncher {
    pub(super) fn probe_fence(
        &self,
        plugin_id: &str,
        pin: PluginPackagePin,
    ) -> super::worker_health::WorkerProbeFence {
        super::worker_health::WorkerProbeFence::new(
            self.manager(),
            self.inventory.dispatch_fence(plugin_id, pin),
            self.instance_lock.clone(),
        )
    }

    pub(super) fn manager(&self) -> Arc<PluginManagerService> {
        self.manager.clone()
    }

    pub(super) fn new_router(&self) -> io::Result<PluginRouter> {
        self.manager.new_router().map_err(io::Error::other)
    }

    pub(super) fn manager_available(&self) -> bool {
        self.manager.is_available()
    }

    pub(super) fn restart_cooldown(&self) -> std::time::Duration {
        std::time::Duration::from_secs(
            self.profile
                .current()
                .profile
                .runtime
                .plugin_health
                .cooldown_seconds,
        )
    }

    pub(super) async fn is_restartable(&self, id: &str, pin: &PluginPackagePin) -> bool {
        let inventory = self.inventory.clone();
        let (id, pin) = (id.to_owned(), pin.clone());
        tokio::task::spawn_blocking(move || {
            inventory.load_pinned(&id, &pin).is_ok_and(|package| {
                let manifest = &package.plugin().manifest;
                manifest.replace_policy == ReplacePolicy::Allowlisted
                    && manifest.state_migration == StateMigration::None
            })
        })
        .await
        .unwrap_or(false)
    }

    pub(super) async fn register_startup(
        &self,
        id: &str,
        pin: &PluginPackagePin,
    ) -> io::Result<WorkerStartupRegistration> {
        let inventory = self.inventory.clone();
        let id = id.to_owned();
        let package = (id.clone(), pin.clone());
        tokio::task::spawn_blocking(move || {
            inventory.register_runtime_startup(&[package])?;
            Ok(WorkerStartupRegistration {
                inventory,
                plugin_id: Some(id),
            })
        })
        .await
        .map_err(io::Error::other)?
    }

    pub(super) async fn stateful_tool_context(
        &self,
        binding: &WorkerBinding,
        store: &SqliteStore,
        gate: PluginStateGate,
        activation_revision: u64,
    ) -> io::Result<Option<StatefulToolContext>> {
        if !binding.is_stateful_text() {
            return Ok(None);
        }
        let inventory = self.inventory.clone();
        let binding = binding.clone();
        let store = store.clone();
        tokio::task::spawn_blocking(move || {
            let pin = binding.pin();
            let plugin_id = binding.plugin_id().to_owned();
            let package = inventory
                .load_pinned(&plugin_id, &pin)
                .map_err(io::Error::other)?;
            if !binding.accepts(&package.plugin().manifest) {
                return Err(io::Error::other(
                    "Worker manifest cannot bind stateful text",
                ));
            }
            let schema =
                Arc::new(VerifiedStateSchema::from_package(&package).map_err(io::Error::other)?);
            Ok(Some(StatefulToolContext {
                store,
                gate,
                plugin_id,
                pin,
                schema,
                activation_revision,
            }))
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn allow_online_provider(&self, binding: &WorkerBinding) -> io::Result<bool> {
        let inventory = self.inventory.clone();
        let binding = binding.clone();
        tokio::task::spawn_blocking(move || {
            if inventory
                .activation(binding.plugin_id())
                .map_err(io::Error::other)?
                .is_some()
            {
                // 已由管理面选版时，重启沿用持久选择，包括显式停用状态。
                return Ok(true);
            }
            let id = binding.plugin_id();
            let pin = binding.pin();
            let manifest = match inventory.load_pinned(id, &pin) {
                Ok(package) => package.plugin().manifest.clone(),
                Err(ActivationError::Installation(InstallationError::Revoked)) => inventory
                    .emergency_worker_baseline(id, &pin)
                    .map_err(io::Error::other)?
                    .filter(|manifest| binding.accepts(manifest))
                    .ok_or_else(|| io::Error::other(InstallationError::Revoked))?,
                Err(error) => return Err(io::Error::other(error)),
            };
            Ok(manifest.replace_policy == ReplacePolicy::Allowlisted
                && manifest.state_migration == StateMigration::None)
        })
        .await
        .map_err(io::Error::other)?
    }

    pub(super) async fn launch(
        &self,
        router: PluginRouter,
        binding: WorkerBinding,
    ) -> io::Result<(PluginRouter, RunningWorker, Option<String>)> {
        self.launch_with_state(router, binding, None).await
    }

    pub(super) async fn launch_with_state(
        &self,
        router: PluginRouter,
        binding: WorkerBinding,
        startup_state: Option<WorkerStateSnapshot>,
    ) -> io::Result<(PluginRouter, RunningWorker, Option<String>)> {
        self.launch_guarded(router, binding, startup_state, None)
            .await
    }

    pub(super) async fn launch_guarded(
        &self,
        mut router: PluginRouter,
        binding: WorkerBinding,
        startup_state: Option<WorkerStateSnapshot>,
        gate: Option<WorkerRecoveryGate>,
    ) -> io::Result<(PluginRouter, RunningWorker, Option<String>)> {
        let Self {
            executor,
            manager,
            inventory,
            data_directory,
            instance_lock,
            profile,
            ..
        } = self.clone();
        let awaiting_restore = startup_state.is_none() && binding.requires_hydration();
        let startup_state = match startup_state {
            Some(snapshot) => WorkerStateStartup::Restore(snapshot),
            None if awaiting_restore => WorkerStateStartup::Candidate,
            None => WorkerStateStartup::Legacy,
        };
        let runtime = tokio::runtime::Handle::current();
        let (router, worker, capability_name, dependencies) =
            tokio::task::spawn_blocking(move || {
                let _runtime = runtime.enter();
                let pin = binding.pin();
                inventory.track_worker_launch(binding.plugin_id(), &pin, || {
                    let package = inventory
                        .load_verified(&binding.plugin, &binding.version)
                        .map_err(|_| io::Error::other("installed Worker failed verification"))?;
                    manager
                        .accept_verified(&package)
                        .map_err(io::Error::other)?;
                    let manifest = &package.plugin().manifest;
                    if package.package_sha256() != binding.digest || !binding.accepts(manifest) {
                        return Err(io::Error::other(
                            "installed Worker differs from its configured pin",
                        ));
                    }
                    if !binding.is_control()
                        && !binding.is_stateful_text()
                        && manifest.state_migration != StateMigration::None
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "Worker business capabilities do not support private state hydration",
                        ));
                    }
                    let staging = private_staging_root(&data_directory)?;
                    let acquire_creation_permit = || {
                        if !manager.is_available() {
                            return Err(io::Error::other("plugin manager is unavailable"));
                        }
                        let publication =
                            inventory.worker_creation_permit(binding.plugin_id(), &pin)?;
                        let recovery = gate
                            .as_ref()
                            .map(|gate| {
                                gate.permit().ok_or_else(|| {
                                    io::Error::new(
                                        io::ErrorKind::Interrupted,
                                        "Worker startup was cancelled before process creation",
                                    )
                                })
                            })
                            .transpose()?;
                        if !manager.is_available() {
                            return Err(io::Error::other("plugin manager is unavailable"));
                        }
                        Ok((publication, recovery))
                    };
                    let worker = executor
                        .launch_verified_with_live_profile_guarded(
                            &mut router,
                            &package,
                            &staging,
                            NoHostCapabilities,
                            |_| {},
                            profile,
                            None,
                            async { Ok(()) },
                            instance_lock,
                            match binding.selection {
                                WorkerSelection::Control => None,
                                WorkerSelection::Text(_) if binding.is_stateful_text() => {
                                    Some(WorkerInvocationMode::StatefulTextTool)
                                }
                                WorkerSelection::Text(_) => Some(WorkerInvocationMode::TextTool),
                                WorkerSelection::Provider => {
                                    Some(WorkerInvocationMode::ModelProvider)
                                }
                                WorkerSelection::Memory => Some(WorkerInvocationMode::MemoryRanker),
                                WorkerSelection::ArtifactExecutor => {
                                    Some(WorkerInvocationMode::ArtifactExecutor)
                                }
                            },
                            startup_state,
                            acquire_creation_permit,
                        )
                        .map_err(launch_error)?;
                    let capability_name = manifest
                        .capabilities
                        .first()
                        .map(|entry| entry.name.clone());
                    let dependencies = router
                        .load_entry(binding.plugin_id(), &pin.version)
                        .ok()
                        .and_then(|load| {
                            OptionalDependencyDiagnostic::from_load(
                                load,
                                binding.selection.dependency_role(),
                            )
                        });
                    let termination = worker.termination();
                    Ok(((router, worker, capability_name, dependencies), termination))
                })
            })
            .await
            .map_err(io::Error::other)??;
        if awaiting_restore {
            if let Err(error) = worker.wait_for_state_channel().await {
                let _ = worker.stop().await;
                return Err(io::Error::other(error));
            }
        } else {
            let readiness = worker.candidate().wait_for_startup().await;
            if readiness != WorkerReadiness::Ready {
                let outcome = worker.stop().await.err().map(|error| error.kind());
                return Err(io::Error::other(format!(
                    "isolated Worker failed its startup handshake or probe ({readiness:?}, {outcome:?})"
                )));
            }
        }
        if !self.manager_available() {
            let _ = worker.stop().await;
            return Err(io::Error::other("plugin manager is unavailable"));
        }
        if let Some(diagnostic) = dependencies {
            diagnostic.record();
        }
        Ok((router, worker, capability_name))
    }
}

/// 进程可完成握手与探测；宿主适配器没有为其委托业务能力。
struct NoHostCapabilities;

#[async_trait::async_trait]
impl ReadOnlyWorker for NoHostCapabilities {
    async fn invoke(&self, _: &str, _: Vec<u8>) -> Result<Vec<u8>, WorkerReadError> {
        Err(WorkerReadError)
    }
}

#[must_use]
pub struct InstalledWorkerRuntime {
    plugin_id: String,
    inventory: crate::InstalledPluginInventory,
    health: super::worker_health::FixedWorkerHealth,
    operation: Option<TextOperation>,
    router: Arc<Mutex<PluginRouter>>,
    worker: RunningWorker,
    text_tool: Option<VerifiedWorkerTextTool>,
    provider: Option<VerifiedWorkerProvider>,
    executor: Option<WorkerArtifactDriver>,
}

impl InstalledWorkerRuntime {
    pub(super) fn health_observation(&self) -> super::worker_health::FixedWorkerHealth {
        self.health.clone()
    }

    /// 凭据准备可能耗时，提交队列恢复前再次确认同一 Worker 仍存活。
    pub(super) fn validate_ready(&self) -> io::Result<()> {
        if self.worker.is_ready() {
            Ok(())
        } else {
            Err(io::Error::other(
                "isolated Worker disconnected during service startup",
            ))
        }
    }

    pub(super) async fn stop(self) -> io::Result<()> {
        let result = self.worker.stop().await;
        self.inventory
            .finish_runtime_selection(&self.plugin_id, None);
        result
    }

    /// 正常停机收束 Worker。非预期断开则撤下路由，保留本机服务供排障。
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) -> io::Result<()> {
        let Self {
            router,
            worker,
            inventory,
            plugin_id,
            ..
        } = self;
        let result = tokio::select! {
            biased;
            () = async { let _ = shutdown.wait_for(|stopping| *stopping).await; } => worker.stop().await,
            _ = worker.candidate().wait_for_disconnect() => {
                let withdrew = router.lock().ok().is_some_and(|mut router|
                    worker.candidate().recover_disconnected(&mut *router, None).is_ok());
                if !withdrew {
                    eprintln!("CodeAgent isolated Worker route was closed");
                }
                let _ = worker.stop().await;
                eprintln!("CodeAgent isolated Worker disconnected");
                Ok(())
            }
        };
        inventory.finish_runtime_selection(&plugin_id, None);
        result
    }
}

fn private_staging_root(data: &Path) -> io::Result<PathBuf> {
    let directory = data.canonicalize()?.join("worker-runtime");
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    match builder.create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if !std::fs::symlink_metadata(&directory)?.is_dir() || directory.canonicalize()? != directory {
        return Err(io::Error::other("invalid Worker staging directory"));
    }
    Ok(directory)
}

fn launch_error(error: WorkerProcessError) -> io::Error {
    match error {
        WorkerProcessError::IsolationUnavailable => io::Error::new(
            io::ErrorKind::Unsupported,
            "isolated Worker launch is unavailable",
        ),
        _ => io::Error::other("isolated Worker could not start with its verified profile"),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/worker_startup/tests/binding.rs"]
mod binding_tests;

#[cfg(test)]
#[path = "../../tests/unit/service/worker_startup/tests/memory.rs"]
mod memory_tests;
