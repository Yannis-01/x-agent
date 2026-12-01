//! 同一插件的确认、签名校验、候选探测和持久选版沿用统一管理协议。

use super::{ROLLBACK_WINDOW, Roles, Routes, WasiHealthView, WasiSnapshot, replaceable};
use crate::{
    InstalledPluginInventory,
    service::critical_policy::PolicyService,
    service::plugin_admin_runtime::{
        PluginAdminAction, PluginAdminAdapter, PluginAdminCommand, PluginAdminError,
        PluginAdminMutation, PluginAdminStatus,
    },
};
use codeagent_plugin_extension_management::{
    ActivationError, InstallationError, ManagedPluginError, PluginActivation, PluginManagerService,
    PluginManifest, PluginPackagePin, VerifiedPluginPackage,
};
use codeagent_plugin_sandbox_isolation::wasm_host::WasmHost;
use std::{
    io,
    sync::{Arc, Weak},
    time::Instant,
};
use tokio::{
    sync::{Mutex, OwnedMutexGuard},
    task::spawn_blocking,
};

#[derive(Clone)]
pub(crate) struct WasiAdminRuntime {
    resources: Arc<WasiAdminSetup>,
    selection: Arc<Mutex<Option<PluginActivation>>>,
    mutation: PluginAdminMutation,
}

pub(super) struct WasiAdminSetup {
    pub(super) id: String,
    pub(super) roles: Roles,
    pub(super) inventory: InstalledPluginInventory,
    pub(super) host: Arc<WasmHost>,
    pub(super) manager: Arc<PluginManagerService>,
    pub(super) policy: Weak<PolicyService>,
    pub(super) routes: Routes,
    pub(super) bootstrap: PluginPackagePin,
}

impl WasiAdminRuntime {
    pub(super) fn new(
        resources: WasiAdminSetup,
        selection: Option<PluginActivation>,
        pending: bool,
    ) -> Self {
        let mutation = PluginAdminMutation::default();
        if pending {
            mutation.freeze();
        }
        Self {
            resources: Arc::new(resources),
            selection: Arc::new(Mutex::new(selection)),
            mutation,
        }
    }

    fn status(&self, current: Option<&PluginActivation>) -> PluginAdminStatus {
        let (active, previous, revision) =
            current.map_or((Some(&self.resources.bootstrap), None, 0), |record| {
                (
                    record.active.as_ref(),
                    record.previous.as_ref(),
                    record.revision,
                )
            });
        PluginAdminStatus {
            plugin_id: self.resources.id.clone(),
            revision,
            active_version: active.map(|pin| pin.version.clone()),
            active_package_sha256: active.map(|pin| pin.package_sha256.clone()),
            previous_version: previous.map(|pin| pin.version.clone()),
            previous_package_sha256: previous.map(|pin| pin.package_sha256.clone()),
            state_sha256: None,
            requires_state_migration: false,
        }
    }

    fn check_writable(&self) -> Result<(), PluginAdminError> {
        if self.mutation.is_frozen() || !self.resources.manager.is_available() {
            Err(PluginAdminError::Unavailable)
        } else {
            Ok(())
        }
    }

    fn current_pin<'a>(&'a self, selection: Option<&'a PluginActivation>) -> &'a PluginPackagePin {
        selection
            .and_then(|state| state.active.as_ref().or(state.previous.as_ref()))
            .unwrap_or(&self.resources.bootstrap)
    }

    async fn apply(
        &self,
        command: PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        self.check_writable()?;
        let mut selection = self.selection.lock().await;
        self.check_writable()?;
        self.status(selection.as_ref()).validate(&command)?;
        let baseline = self.current_pin(selection.as_ref()).clone();
        let active = self.resources.prepare_candidate(&command, baseline).await?;
        let resources = Arc::clone(&self.resources);
        let expected = selection.clone();
        let target = want_pin(&command);
        let candidate = active.clone();
        let published = spawn_blocking(move || {
            let next = (command.action != PluginAdminAction::Disable).then_some(&target);
            resources.inventory.publish_activation_with_command_if(
                &resources.id,
                expected.as_ref(),
                &resources.bootstrap,
                next,
                &command.command_digest,
                || {
                    // 签名复核和持久锁等待结束后，原子替换前再检查确切包与原 Policy 代际。
                    let route_ready = candidate.as_ref().is_none_or(|instance| {
                        resources
                            .policy
                            .upgrade()
                            .is_some_and(|policy| policy.is_active())
                            && instance.ready_for_dispatch()
                    });
                    (route_ready && resources.manager.is_available()).then_some(())
                },
            )
        })
        .await
        .map_err(|_| PluginAdminError::InDoubt)?;
        let record = match published {
            Ok(record) => record,
            Err(ActivationError::PublicationUncertain(_)) => {
                // 持久文件可能已切换，撤下可派发快照并留给重启对账。
                self.mutation.freeze();
                let _ = self.resources.publish(None, true);
                return Err(PluginAdminError::InDoubt);
            }
            Err(ActivationError::Conflict) if !self.resources.manager.is_available() => {
                return Err(PluginAdminError::Unavailable);
            }
            Err(error) => return Err(classify(error)),
        };
        self.resources.publish(active.clone(), false)?;
        *selection = Some(record);
        let status = self.status(selection.as_ref());
        drop(selection);
        if let Some(active) = active {
            active.record_optional_dependency_diagnostic();
        }
        Ok(status)
    }
}

#[async_trait::async_trait]
impl PluginAdminAdapter for WasiAdminRuntime {
    fn plugin_id(&self) -> &str {
        &self.resources.id
    }

    async fn admin_status(&self, plugin_id: &str) -> Result<PluginAdminStatus, PluginAdminError> {
        if plugin_id != self.plugin_id() {
            return Err(PluginAdminError::NotFound);
        }
        let current = self.selection.lock().await;
        Ok(self.status(current.as_ref()))
    }

    async fn observe_wasi_runtime(
        &self,
        plugin_id: &str,
    ) -> Result<Option<(PluginAdminStatus, WasiHealthView)>, PluginAdminError> {
        if plugin_id != self.plugin_id() {
            return Err(PluginAdminError::NotFound);
        }
        // 切换使用同样的锁顺序，避免把新生效包的观测绑定到旧修订。
        let selection = self.selection.lock().await;
        let status = self.status(selection.as_ref());
        let routes = self
            .resources
            .routes
            .lock()
            .map_err(|_| PluginAdminError::Unavailable)?;
        let selected = routes
            .get(plugin_id)
            .and_then(|route| route.active.as_ref())
            .filter(|active| {
                active.pin.as_ref().is_some_and(|pin| {
                    status.active_version.as_ref() == Some(&pin.version)
                        && status.active_package_sha256.as_ref() == Some(&pin.package_sha256)
                })
            });
        let health = selected.map_or_else(
            || WasiHealthView::without_instance(true, status.active_version.is_some()),
            |active| active.observe(true),
        );
        Ok(Some((status, health)))
    }

    async fn preview_plugin_admin(
        &self,
        command: &PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        self.check_writable()?;
        let selection = self.selection.lock().await;
        self.check_writable()?;
        let status = self.status(selection.as_ref());
        status.validate(command)?;
        let resources = Arc::clone(&self.resources);
        let target = want_pin(command);
        let baseline = self.current_pin(selection.as_ref()).clone();
        let disable = command.action == PluginAdminAction::Disable;
        spawn_blocking(move || resources.load(&baseline, &target, disable))
            .await
            .map_err(|_| PluginAdminError::Unavailable)??;
        self.check_writable()?;
        Ok(status)
    }

    async fn apply_plugin_admin(
        &self,
        command: PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        let runtime = self.clone();
        tokio::spawn(async move { runtime.apply(command).await })
            .await
            .map_err(|_| PluginAdminError::InDoubt)?
    }

    async fn prepare_plugin_admin_baseline(
        &self,
        command: &PluginAdminCommand,
        allow_initialize: bool,
    ) -> Result<(), PluginAdminError> {
        self.check_writable()?;
        let mut selection = self.selection.lock().await;
        self.check_writable()?;
        self.status(selection.as_ref()).validate(command)?;
        let resources = Arc::clone(&self.resources);
        let expected = selection.clone();
        let baseline = spawn_blocking(move || {
            let recorded = resources
                .inventory
                .with_verified_activation(&resources.id, |record| record.cloned())
                .map_err(classify)?;
            match (expected, recorded) {
                (Some(expected), Some(record)) if expected == record => Ok(record),
                (None, Some(record))
                    if record.revision == 0
                        && record.active.as_ref() == Some(&resources.bootstrap) =>
                {
                    Ok(record)
                }
                (None, None) if allow_initialize && resources.manager.is_available() => resources
                    .inventory
                    .initialize_wasi_activation(
                        &resources.id,
                        &resources.bootstrap,
                        &resources.manager,
                    )
                    .map_err(classify),
                _ => Err(PluginAdminError::Unavailable),
            }
        })
        .await
        .map_err(|_| PluginAdminError::Unavailable)??;
        *selection = Some(baseline);
        self.check_writable()
    }

    async fn acquire_plugin_admin_permit(&self) -> OwnedMutexGuard<()> {
        self.mutation.acquire().await
    }

    fn freeze_plugin_admin_automation(&self) {
        self.mutation.freeze();
    }
}

impl WasiAdminSetup {
    fn load(
        &self,
        baseline: &PluginPackagePin,
        pin: &PluginPackagePin,
        disable: bool,
    ) -> Result<VerifiedPluginPackage, PluginAdminError> {
        let package = self
            .inventory
            .load_pinned(&self.id, pin)
            .map_err(classify)?;
        self.manager
            .accept_verified(&package)
            .map_err(|error| match error {
                ManagedPluginError::Unavailable => PluginAdminError::Unavailable,
                _ => PluginAdminError::Denied,
            })?;
        let next = &package.plugin().manifest;
        if !replaceable(next) {
            return Err(PluginAdminError::Denied);
        }
        if baseline != pin {
            let manifest = match self.inventory.load_pinned(&self.id, baseline) {
                Ok(current) => current.plugin().manifest.clone(),
                Err(ActivationError::Installation(InstallationError::Revoked)) => {
                    let (_, manifest) = self
                        .inventory
                        .emergency_wasi_baseline(&self.id, &baseline.version)
                        .map_err(classify)?
                        .filter(|(pin, manifest)| pin == baseline && replaceable(manifest))
                        .ok_or(PluginAdminError::Denied)?;
                    manifest
                }
                Err(error) => return Err(classify(error)),
            };
            if !compatible_manifest(&manifest, next) {
                return Err(PluginAdminError::Denied);
            }
        }
        if !disable {
            self.inventory
                .check_runtime_package(&package)
                .map_err(classify)?;
        }
        Ok(package)
    }

    async fn prepare_candidate(
        self: &Arc<Self>,
        command: &PluginAdminCommand,
        baseline: PluginPackagePin,
    ) -> Result<Option<Arc<WasiSnapshot>>, PluginAdminError> {
        let resources = Arc::clone(self);
        let target = want_pin(command);
        let disable = command.action == PluginAdminAction::Disable;
        let candidate = spawn_blocking(move || {
            let package = resources.load(&baseline, &target, disable)?;
            if disable {
                return Ok(None);
            }
            resources
                .roles
                .compile(
                    &resources.host,
                    &package,
                    &resources.inventory,
                    &resources.policy,
                    &resources.manager,
                )
                .map(Some)
                .map_err(|_| PluginAdminError::Denied)
        })
        .await
        .map_err(|_| PluginAdminError::Unavailable)??;
        if let Some(candidate) = candidate {
            candidate.check_candidate_readiness().await?;
            return Ok(Some(Arc::new(candidate)));
        }
        Ok(None)
    }

    fn publish(
        &self,
        active: Option<Arc<WasiSnapshot>>,
        uncertain: bool,
    ) -> Result<(), PluginAdminError> {
        let mut routes = self.routes.lock().map_err(|_| PluginAdminError::InDoubt)?;
        let route = routes.get_mut(&self.id).ok_or(PluginAdminError::InDoubt)?;
        let previous = std::mem::replace(&mut route.active, active);
        // 停用只留持久回滚线索。已有作业继续拥有旧组件，新的恢复作业需明确重新上线。
        route.previous = if route.active.is_some() && !uncertain {
            previous.map(|snapshot| (snapshot, Instant::now() + ROLLBACK_WINDOW))
        } else {
            None
        };
        self.inventory.finish_runtime_selection(
            &self.id,
            route.active.as_ref().and_then(|active| active.pin.as_ref()),
        );
        Ok(())
    }
}

fn compatible_manifest(current: &PluginManifest, next: &PluginManifest) -> bool {
    current.runtime_kind == next.runtime_kind
        && current.publisher_id == next.publisher_id
        && current.protocol_version == next.protocol_version
        && current.capabilities == next.capabilities
        && current.permissions == next.permissions
        && current.required_services == next.required_services
        && current.optional_services == next.optional_services
        && current.state_schema == next.state_schema
        && current.config_schema == next.config_schema
}

fn want_pin(command: &PluginAdminCommand) -> PluginPackagePin {
    PluginPackagePin {
        version: command.target_version.clone(),
        package_sha256: command.package_sha256.clone(),
    }
}

fn classify(error: ActivationError) -> PluginAdminError {
    match error {
        ActivationError::Conflict | ActivationError::DigestMismatch => PluginAdminError::Conflict,
        ActivationError::NotReplaceable => PluginAdminError::Denied,
        ActivationError::Installation(InstallationError::Io(error))
            if error.kind() == io::ErrorKind::NotFound =>
        {
            PluginAdminError::NotFound
        }
        ActivationError::Installation(
            InstallationError::Package(_) | InstallationError::IncompatibleHost(_),
        ) => PluginAdminError::Denied,
        _ => PluginAdminError::Unavailable,
    }
}
