//! 历史迁移关系证明版本可以切回。后来写入旧版本的业务状态不改变这条关系。

use super::*;
use crate::storage::plugin_admin_audit::require_migration_receipt;

impl SqliteStore {
    /// 调用方另需核对活动和上一版本的已验签包以及持久选版。
    pub fn validate_plugin_state_rollback(
        &self,
        current: PluginStatePin<'_>,
        previous: PluginStatePin<'_>,
    ) -> StorageResult<()> {
        self.with_read_transaction(|tx| require_rollback_lineage(tx, current, previous))
    }
}

pub(crate) fn require_rollback_lineage(
    tx: &Transaction<'_>,
    current: PluginStatePin<'_>,
    previous: PluginStatePin<'_>,
) -> StorageResult<()> {
    current.validate()?;
    previous.validate()?;
    if current.plugin_id != previous.plugin_id || current.plugin_version == previous.plugin_version
    {
        return Err(conflict());
    }
    let current_base = load(tx, current)?.ok_or_else(conflict)?;
    let previous_base = load(tx, previous)?.ok_or_else(conflict)?;
    if !linked(tx, current, previous, &previous_base.state_sha256)?
        && !linked(tx, previous, current, &current_base.state_sha256)?
    {
        return Err(conflict());
    }
    Ok(())
}

fn linked(
    tx: &Transaction<'_>,
    from: PluginStatePin<'_>,
    to: PluginStatePin<'_>,
    result_digest: &str,
) -> StorageResult<bool> {
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT command_digest,expected_revision,source_state_sha256
             FROM plugin_state_migrations WHERE phase='Committed' AND plugin_id=?1
               AND source_version=?2 AND source_package_sha256=?3 AND source_schema_sha256=?4
               AND target_version=?5 AND target_package_sha256=?6 AND target_schema_sha256=?7
               AND candidate_state_sha256=?8",
            params![
                from.plugin_id,
                from.plugin_version,
                from.package_sha256,
                from.schema_sha256,
                to.plugin_version,
                to.package_sha256,
                to.schema_sha256,
                result_digest
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((command_digest, expected, source_digest)) = row else {
        return Ok(false);
    };
    let expected_revision = expected.parse::<u64>().map_err(|_| conflict())?;
    let revision = expected_revision.checked_add(1).ok_or_else(conflict)?;
    if source::for_migration(tx, &command_digest, from)?
        .state
        .state_sha256
        != source_digest
    {
        return Err(conflict());
    }
    require_migration_receipt(
        tx,
        PluginStateMigration {
            command_digest: &command_digest,
            source: from,
            target: to,
            expected_revision,
        },
        revision,
    )?;
    Ok(true)
}
