//! 启动时对账已确认的切流命令，仅使用持久选版证据。

use crate::InstalledPluginInventory;
use codeagent_plugin_extension_management::{PluginActivation, PluginPackagePin};
use codeagent_plugin_session_management::storage::{
    PendingPluginAdmin, PluginAdminMigrationEvidence, PluginAdminPublication, PluginAdminSelection,
    SqliteStore, StorageError, StorageResult,
};

pub(super) fn run(store: &SqliteStore, inventory: &InstalledPluginInventory) -> StorageResult<()> {
    let mut cursor = String::new();
    loop {
        let pending = store.pending_plugin_admins(&cursor)?;
        let Some(last) = pending.last() else {
            return Ok(());
        };
        for command in &pending {
            let plugin = command.plugin_id();
            let settled = inventory.with_verified_activation(plugin, |record| {
                let Some(record) = record else {
                    return Ok(false);
                };
                // 安装库锁覆盖 SQLite 回执提交，防止外部 CAS 改写用于判定的前置证据。
                reconcile(store, inventory, command, record)
            });
            if !matches!(settled, Ok(Ok(true))) {
                tracing::warn!(
                    plugin_id = plugin,
                    "plugin management outcome remains unresolved"
                );
            }
        }
        cursor = last.key_digest().to_owned();
    }
}

fn reconcile(
    store: &SqliteStore,
    inventory: &InstalledPluginInventory,
    command: &PendingPluginAdmin,
    record: &PluginActivation,
) -> StorageResult<bool> {
    let current = selection(
        record.revision,
        record.active.as_ref(),
        record.previous.as_ref(),
    );
    let proof = record
        .last_command
        .as_ref()
        .filter(|proof| proof.command_digest == command.command_digest());
    let published = proof.map(|proof| PluginAdminPublication {
        command_digest: &proof.command_digest,
        selection: selection(
            proof.revision,
            proof.active.as_ref(),
            proof.previous.as_ref(),
        ),
    });
    let Some((proof, state_sha256)) =
        proof.and_then(|proof| proof.state_sha256.as_deref().map(|digest| (proof, digest)))
    else {
        return store.reconcile_plugin_admin(command, current, published);
    };
    let schema = |pin: Option<&PluginPackagePin>| {
        let pin = pin.ok_or_else(invalid_migration)?;
        inventory
            .historical_state_schema(command.plugin_id(), pin)
            .map_err(|_| invalid_migration())
    };
    // 停用或从停用回滚时，证据只有一份状态，其余字段必须由 SQLite 核对原命令。
    let source = schema(proof.previous.as_ref().or(proof.active.as_ref()))?;
    let target = schema(proof.active.as_ref().or(proof.previous.as_ref()))?;
    // 在提交状态的 SQLite 事务里复验同一份源和候选字节，防止恢复途中替换暂存数据。
    let verifier =
        |source_hash: &str, source_bytes: &[u8], target_hash: &str, target_bytes: &[u8]| {
            source.digest() == source_hash
                && target.digest() == target_hash
                && source.validate(source_bytes).is_ok()
                && target.validate(target_bytes).is_ok()
        };
    store.reconcile_plugin_admin_with_migration(
        command,
        current,
        published,
        Some(PluginAdminMigrationEvidence {
            state_sha256,
            verifier: &verifier,
        }),
    )
}

fn invalid_migration() -> StorageError {
    StorageError::Conflict("plugin recovery migration schema evidence conflicts".into())
}

pub(super) fn selection<'a>(
    revision: u64,
    active: Option<&'a PluginPackagePin>,
    previous: Option<&'a PluginPackagePin>,
) -> PluginAdminSelection<'a> {
    PluginAdminSelection {
        revision,
        active: active.map(pin),
        previous: previous.map(pin),
    }
}

fn pin(pin: &PluginPackagePin) -> (&str, &str) {
    (&pin.version, &pin.package_sha256)
}
