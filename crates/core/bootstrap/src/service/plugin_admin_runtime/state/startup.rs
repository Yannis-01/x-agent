//! 冷启动前核对签名包选版、已提交回执和该包的业务状态。

use super::{
    migration::{state_pin, verified_business_state, verified_state},
    *,
};
use crate::service::plugin_admin_recovery::selection as selected_packages;
use codeagent_plugin_extension_management::{
    InstallationError, StateMigration, VerifiedStateSchema,
};
use codeagent_plugin_sandbox_isolation::executor::WorkerStateSnapshot;
use codeagent_plugin_session_management::storage::{
    PluginAdminPublication, PluginPrivateState, PluginStateMigration, PluginStatePin, StorageError,
};

pub(super) struct ValidatedStartup {
    pub(super) snapshot: Option<WorkerStateSnapshot>,
    pub(super) emergency_revoked: bool,
}

pub(super) async fn validate_startup_state(
    launcher: &WorkerLauncher,
    binding: &WorkerBinding,
    store: &SqliteStore,
    selected: Option<&PluginPackagePin>,
    durable: Option<&PluginActivation>,
) -> io::Result<ValidatedStartup> {
    let selected = selected.cloned();
    let inventory = launcher.inventory.clone();
    let plugin_id = binding.plugin_id().to_owned();
    let binding = binding.clone();
    let supports_state = binding.is_control() || binding.is_stateful_text();
    let requires_hydration = binding.requires_hydration();
    let durable = durable.cloned();
    let store = store.clone();
    tokio::task::spawn_blocking(move || {
        let known_revision = store
            .latest_committed_plugin_state_revision(&plugin_id)
            .map_err(io::Error::other)?;
        if let Some(revision) = known_revision
            && durable
                .as_ref()
                .is_none_or(|selection| selection.revision != revision)
        {
            return Err(io::Error::other(
                "selected Worker is missing its latest committed activation record",
            ));
        }
        let Some(selected) = selected else {
            let previous = durable
                .as_ref()
                .and_then(|selection| selection.previous.as_ref());
            let previous_migration = previous
                .map(|pin| {
                    inventory
                        .historical_state_migration(&plugin_id, pin)
                        .map_err(io::Error::other)
                })
                .transpose()?;
            let previous_is_stateful =
                previous_migration.is_some_and(|migration| migration != StateMigration::None);
            if requires_hydration || known_revision.is_some() || previous_is_stateful {
                let invalid =
                    || io::Error::other("disabled Worker private state publication is unverified");
                let selection = durable.as_ref().ok_or_else(invalid)?;
                let previous = previous.ok_or_else(invalid)?;
                let proof = selection
                    .last_command
                    .as_ref()
                    .filter(|proof| {
                        proof.revision == selection.revision
                            && proof.active.is_none()
                            && proof.previous.as_ref() == Some(previous)
                    })
                    .ok_or_else(invalid)?;
                let digest = proof.state_sha256.as_deref().ok_or_else(invalid)?;
                let schema = inventory
                    .historical_state_schema(&plugin_id, previous)
                    .map_err(io::Error::other)?;
                let retained = store
                    .verify_committed_plugin_state_selection(
                        PluginAdminPublication {
                            command_digest: &proof.command_digest,
                            selection: selected_packages(selection.revision, None, Some(previous)),
                        },
                        state_pin(&plugin_id, previous, &schema),
                        digest,
                    )
                    .map_err(io::Error::other)?;
                schema.validate(&retained.json).map_err(|_| invalid())?;
            }
            return Ok(ValidatedStartup {
                snapshot: None,
                emergency_revoked: false,
            });
        };
        let (manifest, package) = match inventory.load_pinned(&plugin_id, &selected) {
            Ok(package) => (package.plugin().manifest.clone(), Some(package)),
            Err(ActivationError::Installation(InstallationError::Revoked)) => {
                let manifest = inventory
                    .emergency_worker_baseline(&plugin_id, &selected)
                    .map_err(io::Error::other)?
                    .filter(|manifest| binding.accepts(manifest))
                    .ok_or_else(|| io::Error::other(InstallationError::Revoked))?;
                (manifest, None)
            }
            Err(error) => return Err(io::Error::other(error)),
        };
        let emergency_revoked = package.is_none();
        if manifest.state_migration == StateMigration::None {
            if known_revision.is_some()
                || durable.as_ref().is_some_and(|selection| {
                    selection
                        .last_command
                        .as_ref()
                        .is_some_and(|proof| proof.state_sha256.is_some())
                })
            {
                return Err(io::Error::other(
                    "selected Worker has no private-state migration declaration",
                ));
            }
            return Ok(ValidatedStartup {
                snapshot: None,
                emergency_revoked,
            });
        }
        if !supports_state {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Worker binding does not support private state",
            ));
        }
        let schema = match &package {
            Some(package) => {
                VerifiedStateSchema::from_package(package).map_err(io::Error::other)?
            }
            None => inventory
                .historical_state_schema(&plugin_id, &selected)
                .map_err(io::Error::other)?,
        };
        let state = verified_state(&store, &plugin_id, &selected, &schema)
            .map_err(|_| io::Error::other("selected Worker private state is unavailable"))?;
        let revision = durable.as_ref().map_or(0, |selection| selection.revision);
        if let Some(selection) = durable.filter(|selection| selection.revision != 0) {
            let invalid = || {
                io::Error::other(
                    "selected Worker private state differs from the durable publication",
                )
            };
            let proof = selection
                .last_command
                .as_ref()
                .filter(|proof| {
                    proof.revision == selection.revision
                        && proof.active.as_ref() == Some(&selected)
                        && proof.previous == selection.previous
                        && proof.state_sha256.as_deref() == Some(state.state_sha256.as_str())
                })
                .ok_or_else(invalid)?;
            let retained = store.verify_committed_plugin_state_selection(
                PluginAdminPublication {
                    command_digest: &proof.command_digest,
                    selection: selected_packages(
                        selection.revision,
                        Some(&selected),
                        selection.previous.as_ref(),
                    ),
                },
                state_pin(&plugin_id, &selected, &schema),
                &state.state_sha256,
            );
            match retained {
                Ok(retained) if retained == state => {}
                Ok(_) => return Err(invalid()),
                Err(StorageError::Conflict(_)) => verify_startup_migration(
                    &inventory,
                    &store,
                    &selection,
                    &proof.command_digest,
                    state_pin(&plugin_id, &selected, &schema),
                    &state,
                )?,
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        // 选版证明绑定不变的迁移结果。启动时装载同一签名包最新的业务状态。
        let state = verified_business_state(&store, &plugin_id, &selected, &schema)
            .map_err(|_| io::Error::other("selected Worker business state is unavailable"))?;
        Ok(ValidatedStartup {
            snapshot: Some(WorkerStateSnapshot {
                revision,
                state_digest: state.state_sha256,
                state: state.json,
            }),
            emergency_revoked,
        })
    })
    .await
    .map_err(io::Error::other)?
}

fn verify_startup_migration(
    inventory: &crate::plugin_inventory::InstalledPluginInventory,
    store: &SqliteStore,
    selection: &PluginActivation,
    command_digest: &str,
    target: PluginStatePin<'_>,
    state: &PluginPrivateState,
) -> io::Result<()> {
    let invalid = || io::Error::other("selected Worker has no verified migration lineage");
    let previous = selection.previous.as_ref().ok_or_else(invalid)?;
    let plugin_id = target.plugin_id;
    let schema = inventory
        .historical_state_schema(plugin_id, previous)
        .map_err(io::Error::other)?;
    verified_state(store, plugin_id, previous, &schema).map_err(|_| invalid())?;
    let committed = store
        .verify_committed_plugin_state_migration(
            PluginStateMigration {
                command_digest,
                source: state_pin(plugin_id, previous, &schema),
                target,
                expected_revision: selection.revision - 1,
            },
            selection.revision,
            &state.state_sha256,
        )
        .map_err(io::Error::other)?;
    if committed != *state {
        return Err(invalid());
    }
    Ok(())
}
