//! 维护活动进程、回滚候选和磁盘选版的单写入者。

use super::*;
use crate::worker_stateful::{PluginStateGate, StatefulToolContext};
use tokio::{sync::OwnedRwLockWriteGuard, time::timeout};
mod migration;
mod observation;
mod restart;
mod retained;
mod startup;
mod supervision;
mod validation;

const ROLLBACK_WINDOW: Duration = Duration::from_secs(60);
const STATE_QUIESCE_TIMEOUT: Duration = Duration::from_secs(60);

type StateWriteGuard = OwnedRwLockWriteGuard<Option<(PluginPackagePin, u64)>>;

struct Instance {
    pin: PluginPackagePin,
    worker: RunningWorker,
    capability: Option<OnlineWorkerCapability>,
}

impl Instance {
    async fn new(
        pin: PluginPackagePin,
        worker: RunningWorker,
        binding: &WorkerBinding,
        capability_name: Option<String>,
        stateful_context: Option<StatefulToolContext>,
        launcher: &WorkerLauncher,
    ) -> io::Result<Self> {
        match binding.with_pin(&pin).online_capability(
            &worker,
            capability_name,
            stateful_context,
            launcher,
        ) {
            Ok(capability) => Ok(Self {
                pin,
                worker,
                capability,
            }),
            Err(error) => {
                stop_worker(worker).await;
                Err(error)
            }
        }
    }
}

pub(super) struct RunningSelection {
    launcher: WorkerLauncher,
    binding: WorkerBinding,
    router: PluginRouter,
    durable: Option<PluginActivation>,
    active: Option<Instance>,
    unavailable_fault: Option<(
        PluginPackagePin,
        core_runtime_services::worker_host::WorkerFault,
    )>,
    restart: restart::RestartState,
    previous: Option<(Instance, Instant)>,
    draining: Vec<(Instance, Instant)>,
    routes: Arc<SyncMutex<PublishedWorkerRoutes>>,
    blocked: bool,
    store: SqliteStore,
    stateful: bool,
    state_gate: PluginStateGate,
    pending_migration: Option<migration::PendingMigration>,
}

impl RunningSelection {
    pub(super) async fn start(
        launcher: WorkerLauncher,
        binding: WorkerBinding,
        routes: Arc<SyncMutex<PublishedWorkerRoutes>>,
        store: SqliteStore,
    ) -> io::Result<Self> {
        let inventory = launcher.inventory.clone();
        let plugin = binding.plugin_id().to_owned();
        let mut durable = tokio::task::spawn_blocking(move || inventory.activation(&plugin))
            .await
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
        let selected = durable
            .as_ref()
            .map_or_else(|| Some(binding.pin()), |record| record.active.clone());
        let startup = startup::validate_startup_state(
            &launcher,
            &binding,
            &store,
            selected.as_ref(),
            durable.as_ref(),
        )
        .await?;
        if startup.emergency_revoked && durable.is_none() {
            let inventory = launcher.inventory.clone();
            let manager = launcher.manager();
            let id = binding.plugin_id().to_owned();
            let pin = binding.pin();
            durable = Some(
                tokio::task::spawn_blocking(move || {
                    inventory.initialize_worker_activation(&id, &pin, &manager)
                })
                .await
                .map_err(io::Error::other)?
                .map_err(io::Error::other)?,
            );
        }
        // 撤销包保留管理选版与 SQLite 证据，启动只装配仍有授权的实例。
        let selected = selected.filter(|_| !startup.emergency_revoked);
        let stateful = startup.snapshot.is_some() || binding.requires_hydration();
        let revision = durable.as_ref().map_or(0, |record| record.revision);
        let state_gate = PluginStateGate::new(selected.clone().map(|pin| (pin, revision)));
        let startup_state = if binding.requires_hydration() && selected.is_some() {
            Some(
                startup
                    .snapshot
                    .ok_or_else(|| io::Error::other("stateful Worker snapshot is unavailable"))?,
            )
        } else {
            None
        };
        let (router, active) = if let Some(pin) = selected {
            let registration = launcher.register_startup(binding.plugin_id(), &pin).await?;
            let context = launcher
                .stateful_tool_context(
                    &binding.with_pin(&pin),
                    &store,
                    state_gate.clone(),
                    revision,
                )
                .await?;
            let (mut router, worker, capability_name) = launcher
                .launch_with_state(
                    launcher.new_router()?,
                    binding.with_pin(&pin),
                    startup_state,
                )
                .await?;
            if let Err(error) = worker.candidate().promote(&mut router) {
                let _ = worker.stop().await;
                return Err(io::Error::other(error));
            }
            let instance =
                Instance::new(pin, worker, &binding, capability_name, context, &launcher).await?;
            registration.keep();
            (router, Some(instance))
        } else {
            (launcher.new_router()?, None)
        };
        let state = Self {
            launcher,
            binding,
            router,
            durable,
            active,
            unavailable_fault: None,
            restart: restart::RestartState::Available,
            previous: None,
            draining: Vec::new(),
            routes,
            blocked: false,
            store,
            stateful,
            state_gate,
            pending_migration: None,
        };
        state.publish_routes();
        Ok(state)
    }

    async fn freeze_state(&self) -> Result<StateWriteGuard, PluginAdminError> {
        timeout(STATE_QUIESCE_TIMEOUT, self.state_gate.freeze())
            .await
            .map_err(|_| PluginAdminError::Conflict)
    }

    async fn fence_uncertain_publication(
        &mut self,
        mut guard: StateWriteGuard,
        error: PluginAdminError,
    ) {
        if error == PluginAdminError::InDoubt {
            // CAS 可能已经生效。释放锁前撤销旧代写入权，等待重启核对文件与账本。
            *guard = None;
            drop(guard);
            let _ = self.stop().await;
        }
    }

    fn publish_routes(&self) {
        let active = self
            .active
            .as_ref()
            .and_then(|instance| instance.capability.clone());
        let previous = self.previous.as_ref().and_then(|(instance, expires)| {
            instance.capability.clone().map(|tool| (tool, *expires))
        });
        if let Ok(mut routes) = self.routes.lock() {
            *routes = PublishedWorkerRoutes { active, previous };
            self.launcher.inventory.finish_runtime_selection(
                self.binding.plugin_id(),
                self.active.as_ref().map(|instance| &instance.pin),
            );
        }
    }

    pub(super) fn validate_ready(&self) -> io::Result<()> {
        if self
            .active
            .as_ref()
            .is_some_and(|instance| !instance.worker.is_ready())
        {
            Err(io::Error::other(
                "isolated Worker disconnected during service startup",
            ))
        } else {
            Ok(())
        }
    }

    pub(super) fn status(&self, plugin_id: &str) -> Result<PluginAdminStatus, PluginAdminError> {
        if plugin_id != self.binding.plugin_id() {
            return Err(PluginAdminError::NotFound);
        }
        if self.blocked {
            return Err(PluginAdminError::Unavailable);
        }
        // 管理回执反映提交的选版。Tool 快照单独检查实际连接是否可用。
        let active = self.durable.as_ref().map_or_else(
            || {
                self.active
                    .as_ref()
                    .map(|instance| &instance.pin)
                    .or_else(|| self.restart.pending_pin())
            },
            |selection| selection.active.as_ref(),
        );
        let previous = self
            .durable
            .as_ref()
            .and_then(|selection| selection.previous.as_ref());
        Ok(PluginAdminStatus {
            plugin_id: plugin_id.to_owned(),
            revision: self
                .durable
                .as_ref()
                .map_or(0, |selection| selection.revision),
            active_version: active.map(|pin| pin.version.clone()),
            active_package_sha256: active.map(|pin| pin.package_sha256.clone()),
            previous_version: previous.map(|pin| pin.version.clone()),
            previous_package_sha256: previous.map(|pin| pin.package_sha256.clone()),
            state_sha256: None,
            requires_state_migration: false,
        })
    }

    pub(super) fn visible_status(
        &self,
        plugin_id: &str,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        let status = self.status(plugin_id)?;
        if self.pending_migration.is_some() {
            return Err(PluginAdminError::Unavailable);
        }
        Ok(status)
    }

    pub(super) async fn apply(
        &mut self,
        command: PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        let plan = self.validate_command(&command).await?;
        let pin = PluginPackagePin {
            version: command.target_version.clone(),
            package_sha256: command.package_sha256.clone(),
        };
        let mut state_sha256 = None;
        if let Some(retained) = plan.retained {
            state_sha256 = Some(self.apply_retained_state(pin, &command, retained).await?);
        } else {
            match command.action {
                PluginAdminAction::Promote => {
                    if let Some(plan) = plan.migration {
                        state_sha256 = Some(self.migrate(pin, &command, plan).await?);
                    } else {
                        self.promote(pin, &command.command_digest).await?;
                    }
                }
                PluginAdminAction::Rollback => self.rollback(&pin, &command.command_digest).await?,
                PluginAdminAction::Disable => self.disable(&command.command_digest).await?,
            }
        }
        // 已成功提交的新选版取消旧计划，并按新管理代次重新分配一次机会。
        self.restart = restart::RestartState::Available;
        let mut status = self.status(&command.plugin_id)?;
        status.state_sha256 = state_sha256;
        Ok(status)
    }

    async fn promote(
        &mut self,
        pin: PluginPackagePin,
        command_digest: &str,
    ) -> Result<(), PluginAdminError> {
        // 最多保留一个仍被活动 Turn 使用的额外版本，避免连续切流堆积隔离进程。
        if !self.draining.is_empty()
            || self
                .previous
                .as_ref()
                .is_some_and(|(instance, _)| instance.pin.version == pin.version)
        {
            return Err(PluginAdminError::Conflict);
        }
        // 在独立路由副本中完成候选装配。失败时无需还原已发布的路由。
        let (mut router, worker, capability_name) = self
            .launcher
            .launch(self.router.clone(), self.binding.with_pin(&pin))
            .await
            .map_err(|_| PluginAdminError::Unavailable)?;
        if worker.candidate().promote(&mut router).is_err() {
            stop_worker(worker).await;
            return Err(PluginAdminError::Unavailable);
        }
        let candidate = Instance::new(
            pin,
            worker,
            &self.binding,
            capability_name,
            None,
            &self.launcher,
        )
        .await
        .map_err(|_| PluginAdminError::Unavailable)?;
        if let Err(error) = self.publish(Some(&candidate.pin), command_digest).await {
            stop_worker(candidate.worker).await;
            return Err(error);
        }
        self.router = router;
        let previous = self.previous.take();
        self.previous = self
            .active
            .replace(candidate)
            .map(|instance| (instance, Instant::now() + ROLLBACK_WINDOW));
        self.publish_routes();
        if let Some((instance, expires)) = previous {
            self.retire(instance, expires).await;
        }
        Ok(())
    }

    async fn rollback(
        &mut self,
        pin: &PluginPackagePin,
        command_digest: &str,
    ) -> Result<(), PluginAdminError> {
        let previous_is_live = self.previous.as_ref().is_some_and(|(instance, expires)| {
            &instance.pin == pin && *expires > Instant::now() && instance.worker.is_ready()
        });
        // 排空完成或重启后，按持久摘要验签并健康启动上一版本；不复用过期进程。
        if !previous_is_live || self.active.is_none() {
            if let Some((instance, expires)) = self.previous.take() {
                self.publish_routes();
                self.retire(instance, expires).await;
            }
            return self.promote(pin.clone(), command_digest).await;
        }
        let active = self.active.as_ref().ok_or(PluginAdminError::Conflict)?;
        let mut router = self.router.clone();
        router
            .rollback(self.binding.plugin_id(), &active.pin.version)
            .map_err(|_| PluginAdminError::Conflict)?;
        self.publish(Some(pin), command_digest).await?;
        self.router = router;
        let (restored, _) = self
            .previous
            .take()
            .expect("validated live previous instance");
        let retired = self.active.replace(restored);
        self.publish_routes();
        if let Some(retired) = retired {
            self.retire(retired, Instant::now() + ROLLBACK_WINDOW).await;
        }
        Ok(())
    }

    async fn disable(&mut self, command_digest: &str) -> Result<(), PluginAdminError> {
        let mut router = self.router.clone();
        if let Some(active) = &self.active {
            active
                .worker
                .candidate()
                .withdraw(&mut router)
                .map_err(|_| PluginAdminError::Conflict)?;
        } else if self.restart.pending_pin().is_none() {
            return Err(PluginAdminError::Conflict);
        }
        self.publish(None, command_digest).await?;
        self.router = router;
        self.retire_selected().await;
        Ok(())
    }

    async fn publish(
        &mut self,
        pin: Option<&PluginPackagePin>,
        command_digest: &str,
    ) -> Result<(), PluginAdminError> {
        let inventory = self.launcher.inventory.clone();
        let manager = self.launcher.manager();
        let binding = self.binding.clone();
        let expected = self.durable.clone();
        let pin = pin.cloned();
        let command_digest = command_digest.to_owned();
        let result = tokio::task::spawn_blocking(move || {
            inventory.publish_activation_with_command_if(
                binding.plugin_id(),
                expected.as_ref(),
                &binding.pin(),
                pin.as_ref(),
                &command_digest,
                || manager.is_available().then_some(()),
            )
        })
        .await;
        self.finish_publication(result).await
    }

    async fn publish_recovery(
        &mut self,
        pin: Option<&PluginPackagePin>,
        gate: &WorkerRecoveryGate,
        ready: impl FnOnce() -> bool + Send + 'static,
    ) -> Result<(), PluginAdminError> {
        let inventory = self.launcher.inventory.clone();
        let manager = self.launcher.manager();
        let binding = self.binding.clone();
        let expected = self.durable.clone();
        let pin = pin.cloned();
        let gate = gate.clone();
        let result = tokio::task::spawn_blocking(move || {
            inventory.publish_recovered_activation(
                binding.plugin_id(),
                expected.as_ref(),
                &binding.pin(),
                pin.as_ref(),
                || gate.permit().filter(|_| ready() && manager.is_available()),
            )
        })
        .await;
        self.finish_publication(result).await
    }

    async fn finish_publication(
        &mut self,
        result: Result<Result<PluginActivation, ActivationError>, tokio::task::JoinError>,
    ) -> Result<(), PluginAdminError> {
        match result {
            Ok(Ok(selection)) => self.durable = Some(selection),
            Ok(Err(ActivationError::PublicationUncertain(_))) | Err(_) => {
                // 指针可能已发布，封闭进程及管理请求，等服务重启读取单一事实源。
                let _ = self.stop().await;
                return Err(PluginAdminError::InDoubt);
            }
            Ok(Err(ActivationError::Conflict)) if !self.launcher.manager_available() => {
                return Err(PluginAdminError::Unavailable);
            }
            Ok(Err(error)) => return Err(classify(error)),
        }
        Ok(())
    }
}

async fn stop_worker(worker: RunningWorker) {
    if let Err(error) = worker.stop().await {
        tracing::warn!(kind = ?error.kind(), "failed to release isolated Worker");
    }
}

fn classify(error: ActivationError) -> PluginAdminError {
    match error {
        ActivationError::NotReplaceable => PluginAdminError::Denied,
        ActivationError::DigestMismatch | ActivationError::Conflict => PluginAdminError::Conflict,
        ActivationError::Installation(
            codeagent_plugin_extension_management::InstallationError::Io(error),
        ) if error.kind() == io::ErrorKind::NotFound => PluginAdminError::NotFound,
        _ => PluginAdminError::Unavailable,
    }
}
