//! 迁移读取最新业务 head，后续恢复读取当次固定的不可变源副本。

use super::*;
use crate::storage::plugin_state::{PluginBusinessState, business::load_business};

pub(super) fn latest(
    tx: &Transaction<'_>,
    pin: PluginStatePin<'_>,
) -> StorageResult<PluginBusinessState> {
    load_business(tx, pin)?.ok_or_else(conflict)
}

pub(super) fn capture(
    tx: &Transaction<'_>,
    command_digest: &str,
    source: &PluginBusinessState,
) -> StorageResult<()> {
    tx.execute(
        "INSERT INTO plugin_state_migration_sources(command_digest,business_revision,state_sha256,state_json)
         VALUES (?1,?2,?3,?4)",
        params![command_digest, source.revision, source.state.state_sha256, source.state.json],
    )?;
    Ok(())
}

pub(super) fn for_migration(
    tx: &Transaction<'_>,
    command_digest: &str,
    pin: PluginStatePin<'_>,
) -> StorageResult<PluginBusinessState> {
    let base = load(tx, pin)?.ok_or_else(conflict)?;
    let saved: Option<(i64, String, Vec<u8>)> = tx
        .query_row(
            "SELECT business_revision,state_sha256,state_json FROM plugin_state_migration_sources
             WHERE command_digest=?1",
            [command_digest],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (revision, digest, bytes) = saved.ok_or_else(conflict)?;
    let state = PluginPrivateState::checked(&bytes, &digest)?;
    if revision == 0 && state != base {
        return Err(conflict());
    }
    Ok(PluginBusinessState { revision, state })
}
