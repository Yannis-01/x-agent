//! 管理命令的终态与私有状态发布使用同一个 SQLite 事务。

use super::*;
use crate::storage::PluginAdminIntent;

pub(crate) fn complete_admin_migration(
    tx: &Transaction<'_>,
    input: PluginAdminIntent<'_>,
    command_digest: &str,
    source_pin: Option<(&str, &str)>,
    published_state: Option<&str>,
    verifier: Option<PluginStateMigrationVerifier<'_>>,
) -> StorageResult<()> {
    let Some(migration) = retained(tx, command_digest)? else {
        return super::super::selections::complete_retained_selection(
            tx,
            input,
            command_digest,
            source_pin,
            published_state,
            verifier,
        );
    };
    let published_state = published_state.ok_or_else(conflict)?;
    let source = source::for_migration(tx, command_digest, migration.source())?;
    if input.action != "upgrade"
        || migration.plugin_id != input.plugin_id
        || migration.target_version != input.target_version
        || migration.target_package != input.package_sha256
        || migration.expected_revision != input.expected_revision.to_string()
        || source_pin
            != Some((
                migration.source_version.as_str(),
                migration.source_package.as_str(),
            ))
        || migration.candidate_digest.as_deref() != Some(published_state)
        || source.state.state_sha256 != migration.source_state
    {
        return Err(conflict());
    }
    let matches_schemas = |target: &PluginPrivateState| {
        verifier.is_none_or(|verify| {
            verify(
                &migration.source_schema,
                &source.state.json,
                &migration.target_schema,
                &target.json,
            )
        })
    };
    if migration.phase == "Committed" {
        return match load(tx, migration.target())? {
            Some(target) if target.state_sha256 == published_state && matches_schemas(&target) => {
                Ok(())
            }
            _ => Err(conflict()),
        };
    }
    if migration.phase != "Verified"
        || source != source::latest(tx, migration.source())?
        || load(tx, migration.target())?.is_some()
    {
        return Err(conflict());
    }
    let result = PluginPrivateState::checked(
        migration.candidate_json.as_deref().ok_or_else(conflict)?,
        published_state,
    )?;
    if !matches_schemas(&result) {
        return Err(conflict());
    }
    insert(tx, migration.target(), &result)?;
    if tx.execute(
        "UPDATE plugin_state_migrations SET phase='Committed', candidate_state_json=NULL
         WHERE command_digest=?1 AND phase='Verified'",
        [command_digest],
    )? != 1
    {
        return Err(conflict());
    }
    Ok(())
}

/// 只从可信应用已经确认没有发布的拒绝路径进入，绝不清理已提交的版本快照。
pub(crate) fn reject_admin_migration(
    tx: &Transaction<'_>,
    command_digest: &str,
) -> StorageResult<()> {
    let Some(migration) = retained(tx, command_digest)? else {
        return Ok(());
    };
    if !matches!(migration.phase.as_str(), "Started" | "Verified")
        || tx.execute(
            "UPDATE plugin_state_migrations SET phase='Aborted', candidate_state_sha256=NULL,
                candidate_state_json=NULL WHERE command_digest=?1 AND phase IN ('Started','Verified')",
            [command_digest],
        )? != 1
    {
        return Err(conflict());
    }
    tx.execute(
        "DELETE FROM plugin_state_migration_sources WHERE command_digest=?1",
        [command_digest],
    )?;
    Ok(())
}
