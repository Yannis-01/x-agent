//! 启动器声明 WASI 角色，运行时只发布已验证、可替换的同角色版本。

use super::{LocalService, critical_policy::PolicyService};
use crate::{
    InstalledPluginInventory, WasiMemoryBinding, WasiTextBinding, WasiTextCatalog,
    plugin_inventory::WasiDispatchFence, wasi_memory::WasiMemory,
};
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::TextOperation;
use codeagent_plugin_extension_management::{
    ActivationError, InstallationError, PluginManagerService, PluginPackagePin, ReplacePolicy,
    StateMigration, VerifiedPluginPackage,
};
use codeagent_plugin_sandbox_isolation::wasm_host::{WasiHostService, WasmHost};
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

mod admin;
mod candidate;
mod dependencies;
mod health;
#[cfg(test)]
#[path = "../../tests/unit/service/wasi_online/tests/manager.rs"]
mod manager_tests;
#[cfg(test)]
#[path = "../../tests/unit/service/wasi_online/tests/policy.rs"]
mod policy_tests;
mod probe;
mod startup;
mod supervision;
pub(crate) use admin::WasiAdminRuntime;
use admin::WasiAdminSetup;
pub(crate) use health::WasiHealthView;
use startup::StartupReservation;

const ROLLBACK_WINDOW: Duration = Duration::from_secs(60);
type Routes = Arc<Mutex<BTreeMap<String, PublishedRelease>>>;

#[derive(Clone)]
pub(crate) struct WasiOnline {
    routes: Routes,
    manager: Arc<PluginManagerService>,
    host: Arc<WasmHost>,
    admins: Vec<WasiAdminRuntime>,
    operations: Vec<TextOperation>,
    memory_binding: bool,
}

#[derive(Clone, Default)]
pub(crate) struct WasiSnapshot {
    pub(crate) tools: WasiTextCatalog,
    pub(crate) memory: Option<Arc<WasiMemory>>,
    pin: Option<PluginPackagePin>,
    fence: Option<WasiDispatchFence>,
    missing_optional_services: usize,
}

struct PublishedRelease {
    active: Option<Arc<WasiSnapshot>>,
    previous: Option<(Arc<WasiSnapshot>, Instant)>,
    managed: bool,
}

#[derive(Clone, Default)]
struct Roles {
    operations: Vec<TextOperation>,
    memory: bool,
}

impl LocalService {
    /// 将所有启用的 WASI 能力放到同一装配快照，由每次 Turn 派发选定版本。
    pub async fn configure_wasi(
        &mut self,
        text: &[WasiTextBinding],
        memory: Option<&WasiMemoryBinding>,
    ) -> io::Result<()> {
        if self.maintenance || (text.is_empty() && memory.is_none()) {
            return Ok(());
        }
        if self.wasi_online.is_some()
            || self.wasi_memory.is_some()
            || (memory.is_some()
                && (!self.runtime_profile.memory_retrieval_enabled
                    || self.has_online_worker_memory()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid WASI configuration",
            ));
        }
        for binding in text {
            self.reject_worker_for_wasi_role(binding.plugin_id(), Some(binding.operation()))?;
        }
        if let Some(binding) = memory {
            self.reject_worker_for_wasi_role(binding.plugin_id(), None)?;
        }
        let policy = self.wasi_policy()?;
        let inventory = self
            .plugin_inventory
            .clone()
            .ok_or_else(|| io::Error::other("WASI requires an installation store"))?;
        let store = self
            .state
            .storage
            .clone()
            .ok_or_else(|| io::Error::other("WASI assembly requires storage"))?;
        let configured = configured_roles(text, memory)?;
        let host = self.wasi_host_service()?;
        let manager = self.plugin_manager_service()?;
        let health_policy = supervision::policy(&self.runtime_profile.plugin_health);
        let (online, reservation) = tokio::task::spawn_blocking(move || {
            WasiOnline::load(
                configured,
                inventory,
                store,
                health_policy,
                policy,
                &host,
                manager,
            )
        })
        .await
        .map_err(io::Error::other)??;
        online.probe_startup().await?;
        if !online.manager_available() {
            return Err(io::Error::other("plugin manager is unavailable"));
        }
        reservation.keep();
        self.wasi_online = Some(online);
        Ok(())
    }

    pub(super) fn plugin_manager_service(&self) -> io::Result<Arc<PluginManagerService>> {
        self.runtime
            .service::<PluginManagerService>()
            .map_err(io::Error::other)
    }

    pub(super) fn wasi_host_service(&self) -> io::Result<Arc<WasiHostService>> {
        self.runtime
            .service::<WasiHostService>()
            .map_err(io::Error::other)
    }

    pub(super) fn wasi_policy(&self) -> io::Result<Weak<PolicyService>> {
        // 已装配的路线只记住当前代际，保留快照不能切换到后来发布的授权。
        self.state
            .managed_policy()
            .filter(|policy| policy.is_active())
            .map(Arc::downgrade)
            .ok_or_else(|| io::Error::other("WASI requires an active Policy service"))
    }

    pub(super) fn reject_worker_for_wasi_role(
        &self,
        plugin_id: &str,
        operation: Option<TextOperation>,
    ) -> io::Result<()> {
        if self.configured_worker_identity().is_some_and(
            |(worker_id, worker_operation, provider)| {
                provider
                    || plugin_id == worker_id
                    || operation.is_some_and(|operation| Some(operation) == worker_operation)
            },
        ) {
            return Err(conflicting_worker_route());
        }
        Ok(())
    }

    pub(super) fn reject_wasi_worker_conflict(
        &self,
        plugin_id: &str,
        operation: Option<TextOperation>,
        provider: bool,
    ) -> io::Result<()> {
        let conflict = self.wasi_online.as_ref().is_some_and(|wasi| {
            provider
                || wasi
                    .routes
                    .lock()
                    .map_or(true, |routes| routes.contains_key(plugin_id))
                || operation.is_some_and(|operation| wasi.operations.contains(&operation))
        }) || self
            .wasi_memory
            .as_ref()
            .is_some_and(|memory| provider || memory.plugin_id() == plugin_id);
        if conflict {
            return Err(conflicting_worker_route());
        }
        Ok(())
    }
}

fn conflicting_worker_route() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "conflicting WASI and Worker plugin identity or text operation",
    )
}

type Configured = BTreeMap<String, (String, Roles)>;

fn configured_roles(
    text: &[WasiTextBinding],
    memory: Option<&WasiMemoryBinding>,
) -> io::Result<Configured> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "conflicting WASI routes");
    let mut configured = Configured::new();
    let mut operations = Vec::new();
    for binding in text {
        let (version, roles) = configured
            .entry(binding.plugin_id().to_owned())
            .or_insert_with(|| (binding.version().to_owned(), Roles::default()));
        if version != binding.version() || operations.contains(&binding.operation()) {
            return Err(invalid());
        }
        operations.push(binding.operation());
        roles.operations.push(binding.operation());
    }
    if let Some(memory) = memory
        && configured
            .insert(
                memory.plugin_id().to_owned(),
                (
                    memory.version().to_owned(),
                    Roles {
                        memory: true,
                        operations: Vec::new(),
                    },
                ),
            )
            .is_some()
    {
        return Err(invalid());
    }
    Ok(configured)
}

impl WasiOnline {
    fn load(
        configured: Configured,
        inventory: InstalledPluginInventory,
        store: codeagent_plugin_session_management::storage::SqliteStore,
        health_policy: codeagent_plugin_extension_management::RuntimeHealthPolicy,
        policy: Weak<PolicyService>,
        wasi_host: &WasiHostService,
        manager: Arc<PluginManagerService>,
    ) -> io::Result<(Self, StartupReservation)> {
        if !manager.is_available() {
            return Err(io::Error::other("plugin manager is unavailable"));
        }
        let routes = Routes::default();
        let host = Arc::new(wasi_host.new_host().map_err(io::Error::other)?);
        host.configure_wasi_health(health_policy, tokio::time::Instant::now().into_std())
            .map_err(io::Error::other)?;
        let mut online = Self {
            routes,
            manager: manager.clone(),
            host: host.clone(),
            admins: Vec::new(),
            operations: Vec::new(),
            memory_binding: false,
        };
        let mut active_pins = Vec::new();
        for (id, (version, roles)) in configured {
            online.operations.extend(roles.operations.iter().copied());
            online.memory_binding |= roles.memory;
            let durable = inventory.activation(&id).map_err(io::Error::other)?;
            let (pin, active, managed) = load_release(
                (&id, &version),
                &roles,
                &host,
                &inventory,
                durable.as_ref(),
                &policy,
                &manager,
            )?;
            if active.is_some() {
                active_pins.push((id.clone(), pin.clone()));
            }
            if managed {
                let pending = store
                    .has_pending_plugin_admin(&id)
                    .map_err(io::Error::other)?;
                online.admins.push(WasiAdminRuntime::new(
                    WasiAdminSetup {
                        id: id.clone(),
                        roles,
                        inventory: inventory.clone(),
                        host: host.clone(),
                        manager: manager.clone(),
                        policy: policy.clone(),
                        routes: online.routes.clone(),
                        bootstrap: pin,
                    },
                    durable,
                    pending,
                ));
            }
            online
                .routes
                .lock()
                .expect("startup routes remain private")
                .insert(
                    id,
                    PublishedRelease {
                        active,
                        previous: None,
                        managed,
                    },
                );
        }
        let reservation = StartupReservation::reserve(inventory, active_pins)?;
        Ok((online, reservation))
    }

    pub(crate) fn admins(&self) -> &[WasiAdminRuntime] {
        &self.admins
    }

    pub(crate) fn operations(&self) -> &[TextOperation] {
        &self.operations
    }

    pub(super) fn has_memory_binding(&self) -> bool {
        self.memory_binding
    }

    pub(crate) fn active(&self) -> WasiSnapshot {
        self.manager
            .select_route(|| self.read_active())
            .unwrap_or_default()
    }

    fn read_active(&self) -> WasiSnapshot {
        let Ok(routes) = self.routes.lock() else {
            return WasiSnapshot::default();
        };
        let mut snapshot = WasiSnapshot::default();
        for release in routes.values().filter_map(|entry| {
            entry
                .active
                .as_deref()
                .filter(|snapshot| !snapshot.is_stopped())
        }) {
            snapshot.append(release);
        }
        snapshot
    }

    pub(crate) fn candidates(&self) -> Vec<WasiSnapshot> {
        self.manager
            .select_route(|| self.read_candidates())
            .unwrap_or_default()
    }

    fn read_candidates(&self) -> Vec<WasiSnapshot> {
        let Ok(mut routes) = self.routes.lock() else {
            return Vec::new();
        };
        let mut candidates = vec![WasiSnapshot::default()];
        let now = Instant::now();
        for route in routes.values_mut() {
            if route
                .previous
                .as_ref()
                .is_some_and(|(_, expires)| *expires <= now)
            {
                route.previous = None;
            }
            let active = route
                .active
                .as_deref()
                .filter(|snapshot| !snapshot.is_stopped());
            let mut alternatives = vec![active];
            if let Some((previous, _)) = &route.previous
                && !previous.is_stopped()
            {
                alternatives.push(Some(previous));
            }
            // 停用本身也是固定快照。索引只接受既有持久指纹，不能替换包版本。
            if route.managed && active.is_some() {
                alternatives.push(None);
            }
            candidates = alternatives
                .into_iter()
                .flat_map(|release| {
                    candidates.iter().cloned().map(move |mut snapshot| {
                        if let Some(release) = release {
                            snapshot.append(release);
                        }
                        snapshot
                    })
                })
                .collect();
        }
        candidates
    }

    pub(crate) fn manager_available(&self) -> bool {
        self.manager.is_available()
    }
}

fn load_release(
    (id, version): (&str, &str),
    roles: &Roles,
    host: &WasmHost,
    inventory: &InstalledPluginInventory,
    durable: Option<&codeagent_plugin_extension_management::PluginActivation>,
    policy: &Weak<PolicyService>,
    manager: &Arc<PluginManagerService>,
) -> io::Result<(PluginPackagePin, Option<Arc<WasiSnapshot>>, bool)> {
    let seed = match durable {
        Some(selection) => match &selection.active {
            Some(pin) => inventory.load_pinned(id, pin),
            None => {
                // 显式停用无需旧工件即可启动服务。重新上线时才重验旧授权基准。
                let previous = selection
                    .previous
                    .clone()
                    .ok_or_else(|| io::Error::other("WASI selection has no release identity"))?;
                return Ok((previous, None, true));
            }
        },
        None => inventory
            .load_verified(id, version)
            .map_err(ActivationError::Installation),
    };
    let seed = match seed {
        Ok(package) => package,
        Err(ActivationError::Installation(InstallationError::Revoked)) => {
            let expected = durable.and_then(|selection| selection.active.as_ref());
            let version = expected.map_or(version, |pin| pin.version.as_str());
            if let Some((pin, manifest)) = inventory
                .emergency_wasi_baseline(id, version)
                .map_err(io::Error::other)?
                && expected.is_none_or(|expected| expected == &pin)
                && replaceable(&manifest)
            {
                // 历史签名恢复管理入口。旧工件保持撤下，等待操作者选择新包。
                return Ok((pin, None, true));
            }
            return Err(io::Error::other(InstallationError::Revoked));
        }
        Err(error) => return Err(io::Error::other(error)),
    };
    manager.accept_verified(&seed).map_err(io::Error::other)?;
    let managed = replaceable(&seed.plugin().manifest);
    if durable.is_some() && !managed {
        return Err(io::Error::other(
            "durable WASI selection is no longer replaceable",
        ));
    }
    let pin = PluginPackagePin::from(&seed);
    Ok((
        pin,
        Some(Arc::new(
            roles.compile(host, &seed, inventory, policy, manager)?,
        )),
        managed,
    ))
}

impl WasiSnapshot {
    fn is_stopped(&self) -> bool {
        self.fence
            .as_ref()
            .is_some_and(WasiDispatchFence::is_stopped)
    }

    fn append(&mut self, other: &Self) {
        self.tools.append(&other.tools);
        if let Some(memory) = &other.memory {
            self.memory = Some(Arc::clone(memory));
        }
    }
}

impl Roles {
    fn compile(
        &self,
        host: &WasmHost,
        package: &VerifiedPluginPackage,
        inventory: &InstalledPluginInventory,
        policy: &Weak<PolicyService>,
        manager: &Arc<PluginManagerService>,
    ) -> io::Result<WasiSnapshot> {
        let pin = PluginPackagePin::from(package);
        let fence = inventory.wasi_dispatch_fence(
            &package.plugin().manifest.plugin_id,
            pin.clone(),
            manager.clone(),
        );
        Ok(WasiSnapshot {
            tools: WasiTextCatalog::from_package(host, &self.operations, package, &fence, policy)?,
            fence: Some(fence.clone()),
            memory: self
                .memory
                .then(|| WasiMemory::load_with_host(host, package, fence, policy.clone()))
                .transpose()?
                .map(Arc::new),
            pin: Some(pin),
            // 当前 WASI 配置没有业务宿主导入，同名来宾能力也不能满足宿主依赖。
            missing_optional_services: package.plugin().manifest.optional_services.len(),
        })
    }
}

fn replaceable(manifest: &codeagent_plugin_extension_management::PluginManifest) -> bool {
    manifest.replace_policy == ReplacePolicy::Allowlisted
        && manifest.state_migration == StateMigration::None
}
