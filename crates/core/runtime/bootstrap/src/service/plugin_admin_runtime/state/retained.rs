//! 通过保留的同版本快照回滚或停用状态型 Worker，避免反向转换私有数据。

use super::{
    migration::{
        PendingMigration, state_pin, storage_error, verified_business_state, verified_state,
    },
    *,
};
use codeagent_plugin_extension_management::{PluginActivationMigration, VerifiedStateSchema};
use codeagent_plugin_sandbox_isolation::executor::WorkerStateSnapshot;

pub(super) struct RetainedStatePlan {
    pub(super) schema: VerifiedStateSchema,
}

impl RetainedStatePlan {
    pub(super) fn validate(
        &self,
        store: &SqliteStore,
        plugin: &str,
        target: &PluginPackagePin,
        current: &PluginPackagePin,
        current_schema: &VerifiedStateSchema,
    ) -> Result<(), PluginAdminError> {
        verified_business_state(store, plugin, target, &self.schema)?;
        if target != current {
            verified_state(store, plugin, current, current_schema)?;
            store
                .validate_plugin_state_rollback(
                    state_pin(plugin, current, current_schema),
                    state_pin(plugin, target, &self.schema),
                )
                .map_err(storage_error)?;
        }
        Ok(())
    }
}

impl RunningSelection {
    pub(super) async fn apply_retained_state(
        &mut self,
        pin: PluginPackagePin,
        command: &PluginAdminCommand,
        plan: RetainedStatePlan,
    ) -> Result<String, PluginAdminError> {
        let state_write = self.freeze_state().await?;
        let store = self.store.clone();
        let target = pin.clone();
        let plugin = command.plugin_id.clone();
        let revision = command
            .expected_revision
            .checked_add(1)
            .ok_or(PluginAdminError::Conflict)?;
        let (digest, snapshot) = tokio::task::spawn_blocking(move || {
            let state = verified_state(&store, &plugin, &target, &plan.schema)?;
            let business = verified_business_state(&store, &plugin, &target, &plan.schema)?;
            Ok::<_, PluginAdminError>((
                state.state_sha256,
                WorkerStateSnapshot {
                    revision,
                    state_digest: business.state_sha256,
                    state: business.json,
                },
            ))
        })
        .await
        .map_err(|_| PluginAdminError::Unavailable)??;
        let mut router = self.router.clone();
        let candidate = match command.action {
            PluginAdminAction::Rollback => {
                let context = self
                    .launcher
                    .stateful_tool_context(
                        &self.binding.with_pin(&pin),
                        &self.store,
                        self.state_gate.clone(),
                        revision,
                    )
                    .await
                    .map_err(|_| PluginAdminError::Unavailable)?;
                let (new_router, worker, name) = self
                    .launcher
                    .launch_with_state(router, self.binding.with_pin(&pin), Some(snapshot))
                    .await
                    .map_err(|_| PluginAdminError::Unavailable)?;
                router = new_router;
                if worker.candidate().promote(&mut router).is_err() {
                    stop_worker(worker).await;
                    return Err(PluginAdminError::Unavailable);
                }
                Some(
                    Instance::new(
                        pin.clone(),
                        worker,
                        &self.binding,
                        name,
                        context,
                        &self.launcher,
                    )
                    .await
                    .map_err(|_| PluginAdminError::Unavailable)?,
                )
            }
            PluginAdminAction::Disable => {
                let current = self.active.as_ref().ok_or(PluginAdminError::Conflict)?;
                current
                    .worker
                    .candidate()
                    .withdraw(&mut router)
                    .map_err(|_| PluginAdminError::Conflict)?;
                None
            }
            PluginAdminAction::Promote => return Err(PluginAdminError::Conflict),
        };
        if let Err(error) = self
            .publish_retained_state(
                candidate.as_ref().map(|_| &pin),
                &command.command_digest,
                &digest,
            )
            .await
        {
            self.fence_uncertain_publication(state_write, error).await;
            if let Some(candidate) = candidate {
                stop_worker(candidate.worker).await;
            }
            return Err(error);
        }
        // 保留旧实时连接，直至状态证据与命令回执已在同一 SQLite 事务落盘。
        self.pending_migration = Some(PendingMigration {
            command_digest: command.command_digest.clone(),
            router,
            instance: candidate,
            state_write,
        });
        Ok(digest)
    }

    async fn publish_retained_state(
        &mut self,
        target: Option<&PluginPackagePin>,
        command_digest: &str,
        state_sha256: &str,
    ) -> Result<(), PluginAdminError> {
        let inventory = self.launcher.inventory.clone();
        let manager = self.launcher.manager();
        let plugin = self.binding.plugin_id().to_owned();
        let expected = self.durable.clone().ok_or(PluginAdminError::Conflict)?;
        let target = target.cloned();
        let command_digest = command_digest.to_owned();
        let state_sha256 = state_sha256.to_owned();
        match tokio::task::spawn_blocking(move || {
            inventory.publish_activation_with_retained_state(
                &plugin,
                &expected,
                target.as_ref(),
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
}
