//! Worker 只转换字节。签名 Schema、暂存和原子选版由可信应用层控制。

use super::*;
use codeagent_plugin_extension_management::{PluginActivationMigration, VerifiedStateSchema};
use codeagent_plugin_sandbox_isolation::executor::{WorkerStateMigration, WorkerStateSnapshot};
use codeagent_plugin_session_management::storage::{
    PluginPrivateState, PluginStateMigration, PluginStatePin, StorageError,
};

pub(super) struct MigrationPlan {
    pub(super) source: PluginPackagePin,
    pub(super) source_schema: VerifiedStateSchema,
    pub(super) target_schema: VerifiedStateSchema,
    pub(super) source_emergency_revoked: bool,
}

impl MigrationPlan {
    pub(super) fn verified_source(
        &self,
        store: &SqliteStore,
        plugin_id: &str,
    ) -> Result<PluginPrivateState, PluginAdminError> {
        verified_business_state(store, plugin_id, &self.source, &self.source_schema)
    }

    fn identity<'a>(
        &'a self,
        command: &'a PluginAdminCommand,
        target: &'a PluginPackagePin,
    ) -> PluginStateMigration<'a> {
        PluginStateMigration {
            command_digest: &command.command_digest,
            source: state_pin(&command.plugin_id, &self.source, &self.source_schema),
            target: state_pin(&command.plugin_id, target, &self.target_schema),
            expected_revision: command.expected_revision,
        }
    }
}

pub(super) struct PendingMigration {
    pub(super) command_digest: String,
    pub(super) router: PluginRouter,
    pub(super) instance: Option<Instance>,
    pub(super) state_write: StateWriteGuard,
}

impl PendingMigration {
    pub(super) async fn stop(self) -> io::Result<()> {
        match self.instance {
            Some(instance) => instance.worker.stop().await,
            None => Ok(()),
        }
    }
}

impl RunningSelection {
    pub(super) async fn migrate(
        &mut self,
        target: PluginPackagePin,
        command: &PluginAdminCommand,
        plan: MigrationPlan,
    ) -> Result<String, PluginAdminError> {
        let source_is_selected = if plan.source_emergency_revoked {
            // 撤销包没有运行实例，迁移输入来自宿主已经提交且验过 Schema 的状态。
            self.durable
                .as_ref()
                .is_some_and(|selection| selection.active.as_ref() == Some(&plan.source))
        } else {
            self.active
                .as_ref()
                .is_some_and(|instance| instance.pin == plan.source)
        };
        if !self.stateful
            || !(self.binding.is_control() || self.binding.is_stateful_text())
            || !source_is_selected
        {
            return Err(PluginAdminError::Denied);
        }
        let state_write = self.freeze_state().await?;
        let revision = command
            .expected_revision
            .checked_add(1)
            .ok_or(PluginAdminError::Conflict)?;
        let context = self
            .launcher
            .stateful_tool_context(
                &self.binding.with_pin(&target),
                &self.store,
                self.state_gate.clone(),
                revision,
            )
            .await
            .map_err(|_| PluginAdminError::Unavailable)?;
        let (mut router, mut worker, name) = self
            .launcher
            .launch(self.router.clone(), self.binding.with_pin(&target))
            .await
            .map_err(|_| PluginAdminError::Unavailable)?;
        let result = self
            .prepare_migrated_candidate(&target, &worker, command, plan)
            .await;
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                stop_worker(worker).await;
                return Err(error);
            }
        };
        if self.binding.requires_hydration()
            && worker
                .restore_state(&snapshot, Instant::now() + Duration::from_secs(10))
                .await
                .is_err()
        {
            stop_worker(worker).await;
            return Err(PluginAdminError::Unavailable);
        }
        let state_sha256 = snapshot.state_digest;
        let candidate = Instance::new(target, worker, &self.binding, name, context, &self.launcher)
            .await
            .map_err(|_| PluginAdminError::Unavailable)?;
        if candidate.worker.candidate().promote(&mut router).is_err() {
            stop_worker(candidate.worker).await;
            return Err(PluginAdminError::Unavailable);
        }
        if let Err(error) = self
            .publish_migration(&candidate.pin, &command.command_digest, &state_sha256)
            .await
        {
            self.fence_uncertain_publication(state_write, error).await;
            stop_worker(candidate.worker).await;
            return Err(error);
        }
        // 文件 CAS 先留下可恢复证据，SQLite 与 HTTP 审计事务同提交后再启用候选。
        self.pending_migration = Some(PendingMigration {
            command_digest: command.command_digest.clone(),
            router,
            instance: Some(candidate),
            state_write,
        });
        Ok(state_sha256)
    }

    async fn prepare_migrated_candidate(
        &self,
        target: &PluginPackagePin,
        worker: &RunningWorker,
        command: &PluginAdminCommand,
        plan: MigrationPlan,
    ) -> Result<WorkerStateSnapshot, PluginAdminError> {
        let store = self.store.clone();
        let command_copy = command.clone();
        let candidate_pin = target.clone();
        let (source, plan) = tokio::task::spawn_blocking(move || {
            let source = store
                .begin_plugin_state_migration(plan.identity(&command_copy, &candidate_pin))
                .map_err(storage_error)?;
            plan.source_schema
                .validate(&source.json)
                .map_err(|_| PluginAdminError::Denied)?;
            Ok::<_, PluginAdminError>((source, plan))
        })
        .await
        .map_err(|_| PluginAdminError::Unavailable)??;
        let output = worker
            .migrate_state(
                WorkerStateMigration {
                    request_id: &command.command_digest,
                    from_version: &plan.source.version,
                    source_package_digest: &plan.source.package_sha256,
                    source_schema_digest: plan.source_schema.digest(),
                    state_digest: &source.state_sha256,
                    state: &source.json,
                },
                Instant::now() + Duration::from_secs(10),
            )
            .await
            .map_err(|_| PluginAdminError::Unavailable)?;
        let store = self.store.clone();
        let command = command.clone();
        let target = target.clone();
        tokio::task::spawn_blocking(move || {
            plan.target_schema
                .validate(&output.state)
                .map_err(|_| PluginAdminError::Denied)?;
            store
                .stage_plugin_state_migration(
                    plan.identity(&command, &target),
                    &output.state,
                    &output.state_digest,
                )
                .map_err(storage_error)?;
            Ok(WorkerStateSnapshot {
                revision: command
                    .expected_revision
                    .checked_add(1)
                    .ok_or(PluginAdminError::Conflict)?,
                state_digest: output.state_digest,
                state: output.state,
            })
        })
        .await
        .map_err(|_| PluginAdminError::Unavailable)?
    }

    async fn publish_migration(
        &mut self,
        target: &PluginPackagePin,
        command_digest: &str,
        state_sha256: &str,
    ) -> Result<(), PluginAdminError> {
        let inventory = self.launcher.inventory.clone();
        let manager = self.launcher.manager();
        let binding = self.binding.clone();
        let expected = self.durable.clone();
        let target = target.clone();
        let command_digest = command_digest.to_owned();
        let state_sha256 = state_sha256.to_owned();
        match tokio::task::spawn_blocking(move || {
            inventory.publish_activation_with_migration(
                binding.plugin_id(),
                expected.as_ref(),
                Some(&binding.pin()),
                &target,
                PluginActivationMigration {
                    command_digest: &command_digest,
                    state_sha256: &state_sha256,
                },
                &manager,
            )
        })
        .await
        {
            Ok(Ok(activation)) => self.durable = Some(activation),
            Ok(Err(ActivationError::PublicationUncertain(_))) | Err(_) => {
                return Err(PluginAdminError::InDoubt);
            }
            Ok(Err(ActivationError::Conflict)) if !self.launcher.manager_available() => {
                return Err(PluginAdminError::Unavailable);
            }
            Ok(Err(error)) => return Err(classify(error)),
        }
        Ok(())
    }

    pub(in crate::service::plugin_admin_runtime) async fn settle_migration(
        &mut self,
        command_digest: &str,
        committed: bool,
    ) -> Result<(), PluginAdminError> {
        let Some(mut pending) = self.pending_migration.take() else {
            return Err(PluginAdminError::InDoubt);
        };
        if pending.command_digest != command_digest {
            self.pending_migration = Some(pending);
            return Err(PluginAdminError::InDoubt);
        }
        if !committed {
            *pending.state_write = None;
            let _ = pending.stop().await;
            let _ = self.stop().await;
            return Ok(());
        }
        if pending
            .instance
            .as_ref()
            .is_some_and(|instance| !instance.worker.is_ready())
        {
            // 回执已提交仍可重放。此刻失联的实例不能变成新的实时路由，重启按原包和状态恢复。
            *pending.state_write = None;
            let _ = pending.stop().await;
            let _ = self.stop().await;
            return Err(PluginAdminError::Unavailable);
        }
        self.router = pending.router;
        let retired = std::mem::replace(&mut self.active, pending.instance);
        let revision = self
            .durable
            .as_ref()
            .expect("pending migration has a published selection")
            .revision;
        *pending.state_write = self
            .active
            .as_ref()
            .map(|instance| (instance.pin.clone(), revision));
        self.publish_routes();
        drop(pending.state_write);
        if let Some(retired) = retired {
            self.retire(retired, Instant::now()).await;
        }
        Ok(())
    }
}

pub(super) fn verified_business_state(
    store: &SqliteStore,
    plugin_id: &str,
    pin: &PluginPackagePin,
    schema: &VerifiedStateSchema,
) -> Result<PluginPrivateState, PluginAdminError> {
    let state = store
        .load_plugin_business_state(state_pin(plugin_id, pin, schema))
        .map_err(storage_error)?
        .ok_or(PluginAdminError::Conflict)?
        .state;
    schema
        .validate(&state.json)
        .map_err(|_| PluginAdminError::Denied)?;
    Ok(state)
}

pub(super) fn state_pin<'a>(
    plugin_id: &'a str,
    pin: &'a PluginPackagePin,
    schema: &'a VerifiedStateSchema,
) -> PluginStatePin<'a> {
    PluginStatePin {
        plugin_id,
        plugin_version: &pin.version,
        package_sha256: &pin.package_sha256,
        schema_sha256: schema.digest(),
    }
}

pub(super) fn verified_state(
    store: &SqliteStore,
    plugin_id: &str,
    pin: &PluginPackagePin,
    schema: &VerifiedStateSchema,
) -> Result<PluginPrivateState, PluginAdminError> {
    let state = store
        .load_plugin_state(state_pin(plugin_id, pin, schema))
        .map_err(storage_error)?
        .ok_or(PluginAdminError::Conflict)?;
    schema
        .validate(&state.json)
        .map_err(|_| PluginAdminError::Denied)?;
    Ok(state)
}

pub(super) fn storage_error(error: StorageError) -> PluginAdminError {
    match error {
        StorageError::Conflict(_) | StorageError::DuplicateIdempotency => {
            PluginAdminError::Conflict
        }
        _ => PluginAdminError::Unavailable,
    }
}
