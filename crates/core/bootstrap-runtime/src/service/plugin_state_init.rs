//! 服务停止时由可信本机用户导入原生控制 Worker 的初始私有状态。

use super::{WorkerBinding, backup_catalog::require_regular, backup_recovery, lock_data_dir};
use crate::InstalledPluginInventory;
use codeagent_plugin_extension_management::{StateMigration, TrustedKeyRing, VerifiedStateSchema};
use codeagent_plugin_session_management::storage::{
    MAX_PLUGIN_STATE_BYTES, PluginStatePin, StorageError,
};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

/// 在实例锁内验签、验证 JSON Schema，并经受保护的主库路径导入不可变初始快照。
pub fn initialize_local_worker_state(
    data_dir: &Path,
    binding: &WorkerBinding,
    state_file: &Path,
    trust: TrustedKeyRing,
) -> io::Result<()> {
    let data_dir = std::path::absolute(data_dir)?;
    let _lock = lock_data_dir(&data_dir)
        .map_err(|error| io::Error::new(error.kind(), "data directory is in use or unavailable"))?;
    let inventory = InstalledPluginInventory::open(&data_dir, trust)?;
    let plugin = binding.plugin_id();
    let selection = binding.pin();
    let package = inventory.load_pinned(plugin, &selection).map_err(|_| {
        invalid("installed Worker signature or package digest could not be verified")
    })?;
    let manifest = &package.plugin().manifest;
    if !binding.is_control()
        || !binding.accepts(manifest)
        || manifest.state_migration == StateMigration::None
    {
        return Err(invalid(
            "initial state requires a signed stateful control Worker",
        ));
    }
    let schema = VerifiedStateSchema::from_package(&package).map_err(io::Error::other)?;
    let state = read_state(state_file)?;
    schema.validate(&state).map_err(io::Error::other)?;

    let db_dir = data_dir.join("db");
    fs::create_dir_all(&db_dir)?;
    let fence = backup_recovery::open_deletion_fence(&db_dir)?;
    // 与服务启动共用 SQLx 结构探测及迁移前备份，维护副本不允许导入。
    let store = backup_recovery::open_expected_primary(
        &db_dir.join("codeagent.sqlite"),
        1,
        &data_dir.join("backups"),
        &fence,
    )?;
    crate::persistence::validate_recovery_scan(&store)
        .and_then(|_| store.validate_turn_queue())
        .map_err(io::Error::other)?;
    inventory
        .with_verified_activation(plugin, |durable| {
            if durable.is_some_and(|record| {
                record.revision != 0 || record.active.as_ref() != Some(&selection)
            }) || store
                .has_pending_plugin_admin(plugin)
                .map_err(io::Error::other)?
                || store
                    .latest_committed_plugin_state_revision(plugin)
                    .map_err(io::Error::other)?
                    .is_some()
            {
                return Err(invalid(
                    "initial state import conflicts with recorded plugin administration",
                ));
            }
            let pin = PluginStatePin {
                plugin_id: plugin,
                plugin_version: &selection.version,
                package_sha256: &selection.package_sha256,
                schema_sha256: schema.digest(),
            };
            store
                .import_initial_plugin_state(pin, &state)
                .map(drop)
                .map_err(|error| match error {
                    StorageError::Conflict(_) => io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "a different plugin state already exists",
                    ),
                    _ => io::Error::other(error),
                })
        })
        .map_err(io::Error::other)?
}

fn read_state(path: &Path) -> io::Result<Vec<u8>> {
    let invalid_file = |_| invalid("initial state input must be an ordinary file");
    require_regular(&fs::symlink_metadata(path)?).map_err(invalid_file)?;
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    require_regular(&metadata).map_err(invalid_file)?;
    if metadata.len() > MAX_PLUGIN_STATE_BYTES as u64 {
        return Err(invalid("initial plugin state exceeds 64 KiB"));
    }
    let mut state = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_PLUGIN_STATE_BYTES as u64 + 1)
        .read_to_end(&mut state)?;
    if state.len() > MAX_PLUGIN_STATE_BYTES {
        return Err(invalid("initial plugin state exceeds 64 KiB"));
    }
    Ok(state)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
