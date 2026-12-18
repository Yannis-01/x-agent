//! 在线切换前只读校验当前版本与候选包的信任和能力边界。

use super::*;
use codeagent_plugin_extension_management::{
    InstallationError, ReplacePolicy, StateMigration, VerifiedStateSchema,
};

pub(super) struct ValidatedCommand {
    pub(super) status: PluginAdminStatus,
    pub(super) migration: Option<migration::MigrationPlan>,
    pub(super) retained: Option<retained::RetainedStatePlan>,
}

impl RunningSelection {
    pub(in crate::service::plugin_admin_runtime) async fn prepare_baseline(
        &mut self,
        command: &PluginAdminCommand,
        allow_initialize: bool,
    ) -> Result<(), PluginAdminError> {
        if !self.launcher.manager_available() {
            return Err(PluginAdminError::Unavailable);
        }
        self.status(&command.plugin_id)?.validate(command)?;
        let inventory = self.launcher.inventory.clone();
        let manager = self.launcher.manager();
        let plugin = self.binding.plugin_id().to_owned();
        let expected = self.durable.clone();
        let bootstrap = self.binding.pin();
        let allow_revoked_bootstrap =
            allow_initialize && command.action == PluginAdminAction::Promote && expected.is_none();
        let pin = self
            .active
            .as_ref()
            .map(|instance| &instance.pin)
            .or_else(|| self.restart.pending_pin())
            .cloned();
        let selection = tokio::task::spawn_blocking(move || {
            let recorded = inventory
                .with_verified_activation(&plugin, |record| record.cloned())
                .map_err(classify)?;
            let pin = if pin.is_none() && allow_revoked_bootstrap {
                // 首次选版还未落盘，撤销已收束旧进程。仅确证的 P0 历史可重建初始基准。
                inventory
                    .emergency_worker_baseline(&plugin, &bootstrap)
                    .map_err(classify)?
                    .map(|_| bootstrap)
            } else {
                pin
            };
            match (expected, recorded) {
                (Some(expected), Some(recorded)) if expected == recorded => Ok(recorded),
                (None, Some(recorded)) if recorded.revision == 0 && recorded.active == pin => {
                    Ok(recorded)
                }
                (None, None) if allow_initialize && manager.is_available() => {
                    let pin = pin.ok_or(PluginAdminError::Unavailable)?;
                    inventory
                        .initialize_worker_activation(&plugin, &pin, &manager)
                        .map_err(classify)
                }
                _ => Err(PluginAdminError::Unavailable),
            }
        })
        .await
        .map_err(|_| PluginAdminError::Unavailable)??;
        self.durable = Some(selection);
        self.launcher
            .manager_available()
            .then_some(())
            .ok_or(PluginAdminError::Unavailable)
    }

    pub(in crate::service::plugin_admin_runtime) async fn preview(
        &self,
        command: &PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError> {
        let plan = self.validate_command(command).await?;
        self.launcher
            .manager_available()
            .then_some(plan.status)
            .ok_or(PluginAdminError::Unavailable)
    }

    pub(super) async fn validate_command(
        &self,
        command: &PluginAdminCommand,
    ) -> Result<ValidatedCommand, PluginAdminError> {
        if !self.launcher.manager_available() {
            return Err(PluginAdminError::Unavailable);
        }
        let mut status = self.status(&command.plugin_id)?;
        status.validate(command)?;
        if self.pending_migration.is_some() {
            return Err(PluginAdminError::InDoubt);
        }
        let binding = self.binding.clone();
        let inventory = self.launcher.inventory.clone();
        let store = self.store.clone();
        let action = command.action;
        let active = self.active.is_some();
        let target = PluginPackagePin {
            version: command.target_version.clone(),
            package_sha256: command.package_sha256.clone(),
        };
        // 停用后的兼容性基准来自最后选中的版本。初始启动参数只用于没有选版记录的实例。
        let before = self
            .durable
            .as_ref()
            .and_then(|selection| selection.active.as_ref().or(selection.previous.as_ref()))
            .cloned()
            .unwrap_or_else(|| binding.pin());
        tokio::task::spawn_blocking(move || {
            let validate_manifest =
                |manifest: &codeagent_plugin_extension_management::PluginManifest| {
                    if !binding.accepts(manifest)
                        || manifest.replace_policy != ReplacePolicy::Allowlisted
                    {
                        return Err(PluginAdminError::Denied);
                    }
                    Ok(())
                };
            let load = |pin: &PluginPackagePin| {
                let package = inventory
                    .load_pinned(binding.plugin_id(), pin)
                    .map_err(classify)?;
                validate_manifest(&package.plugin().manifest)?;
                Ok(package)
            };
            let (current, current_manifest) =
                match inventory.load_pinned(binding.plugin_id(), &before) {
                    Ok(package) => {
                        let manifest = package.plugin().manifest.clone();
                        (Some(package), manifest)
                    }
                    Err(ActivationError::Installation(InstallationError::Revoked))
                        if action == PluginAdminAction::Promote && target != before =>
                    {
                        // 旧包是兼容性和状态来源的签名证据，只有新包参加实际装配。
                        let manifest = inventory
                            .emergency_worker_baseline(binding.plugin_id(), &before)
                            .map_err(classify)?
                            .ok_or(PluginAdminError::Denied)?;
                        (None, manifest)
                    }
                    Err(error) => return Err(classify(error)),
                };
            validate_manifest(&current_manifest)?;
            let candidate = if target == before {
                None
            } else {
                Some(load(&target)?)
            };
            let next_manifest = candidate
                .as_ref()
                .map_or(&current_manifest, |package| &package.plugin().manifest);
            let executable = || {
                candidate
                    .as_ref()
                    .or(current.as_ref())
                    .ok_or(PluginAdminError::Denied)
            };
            if action != PluginAdminAction::Disable {
                inventory
                    .check_runtime_package(executable()?)
                    .map_err(classify)?;
            }
            if current_manifest.capabilities != next_manifest.capabilities
                || current_manifest.permissions != next_manifest.permissions
            {
                return Err(PluginAdminError::Denied);
            }
            let stateful = current_manifest.state_migration != StateMigration::None
                || next_manifest.state_migration != StateMigration::None;
            let mut retained = None;
            let migration = if stateful {
                if !(binding.is_control() || binding.is_stateful_text())
                    || current_manifest.state_migration == StateMigration::None
                    || next_manifest.state_migration == StateMigration::None
                {
                    return Err(PluginAdminError::Denied);
                }
                let current_schema = match &current {
                    Some(package) => VerifiedStateSchema::from_package(package)
                        .map_err(|_| PluginAdminError::Denied)?,
                    None => inventory
                        .historical_state_schema(binding.plugin_id(), &before)
                        .map_err(classify)?,
                };
                let target_schema = VerifiedStateSchema::from_package(executable()?)
                    .map_err(|_| PluginAdminError::Denied)?;
                if action == PluginAdminAction::Promote {
                    if (!active && current.is_some()) || candidate.is_none() {
                        return Err(PluginAdminError::Denied);
                    }
                    let migration = migration::MigrationPlan {
                        source: before,
                        source_schema: current_schema,
                        target_schema,
                        source_emergency_revoked: current.is_none(),
                    };
                    migration.verified_source(&store, binding.plugin_id())?;
                    Some(migration)
                } else {
                    if !binding.requires_hydration() {
                        return Err(PluginAdminError::Denied);
                    }
                    let selected = retained::RetainedStatePlan {
                        schema: target_schema,
                    };
                    selected.validate(
                        &store,
                        binding.plugin_id(),
                        &target,
                        &before,
                        &current_schema,
                    )?;
                    retained = Some(selected);
                    None
                }
            } else {
                if current_manifest.state_schema != next_manifest.state_schema {
                    return Err(PluginAdminError::Denied);
                }
                None
            };
            status.requires_state_migration = migration.is_some();
            Ok(ValidatedCommand {
                status,
                migration,
                retained,
            })
        })
        .await
        .map_err(|_| PluginAdminError::Unavailable)?
    }
}
