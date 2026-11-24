//! 迁移意图绑定已确认的升级、不可变源状态和候选签名包。

use super::*;
use rusqlite::Transaction;
mod publication;
mod rollback;
mod source;
mod verification;
pub(crate) use publication::{complete_admin_migration, reject_admin_migration};
pub(super) use rollback::require_rollback_lineage;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PluginStateMigration<'a> {
    pub command_digest: &'a str,
    pub source: PluginStatePin<'a>,
    pub target: PluginStatePin<'a>,
    pub expected_revision: u64,
}

struct StoredMigration {
    plugin_id: String,
    source_version: String,
    source_package: String,
    source_schema: String,
    source_state: String,
    target_version: String,
    target_package: String,
    target_schema: String,
    expected_revision: String,
    phase: String,
    candidate_digest: Option<String>,
    candidate_json: Option<Vec<u8>>,
}

impl SqliteStore {
    /// 从明确存在的源快照创建迁移意图。普通读取仍只返回已提交的版本状态。
    pub fn begin_plugin_state_migration(
        &self,
        command: PluginStateMigration<'_>,
    ) -> StorageResult<PluginPrivateState> {
        command.validate()?;
        self.with_durable_transaction(|tx| {
            require_pending_upgrade(tx, command)?;
            let source = source::latest(tx, command.source)?;
            if load(tx, command.target)?.is_some() {
                return Err(conflict());
            }
            if let Some(stored) = retained(tx, command.command_digest)? {
                let captured = source::for_migration(tx, command.command_digest, command.source)?;
                if !stored.matches(command, &source.state)
                    || captured != source
                    || !matches!(stored.phase.as_str(), "Started" | "Verified")
                {
                    return Err(conflict());
                }
                return Ok(source.state);
            }
            tx.execute(
                "INSERT INTO plugin_state_migrations(command_digest,plugin_id,source_version,
                    source_package_sha256,source_schema_sha256,source_state_sha256,target_version,
                    target_package_sha256,target_schema_sha256,expected_revision,phase)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'Started')",
                params![
                    command.command_digest,
                    command.source.plugin_id,
                    command.source.plugin_version,
                    command.source.package_sha256,
                    command.source.schema_sha256,
                    source.state.state_sha256,
                    command.target.plugin_version,
                    command.target.package_sha256,
                    command.target.schema_sha256,
                    command.expected_revision.to_string()
                ],
            )?;
            source::capture(tx, command.command_digest, &source)?;
            Ok(source.state)
        })
    }

    /// 应用用候选签名包内的 Schema 核验输出；SQLite 重新计算正文摘要，拒绝换包和覆盖。
    pub fn stage_plugin_state_migration(
        &self,
        command: PluginStateMigration<'_>,
        json: &[u8],
        expected_sha256: &str,
    ) -> StorageResult<()> {
        command.validate()?;
        let state = PluginPrivateState::checked(json, expected_sha256)?;
        self.with_durable_transaction(|tx| {
            require_pending_upgrade(tx, command)?;
            let stored = retained(tx, command.command_digest)?.ok_or_else(conflict)?;
            let source = source::for_migration(tx, command.command_digest, command.source)?;
            if !stored.matches(command, &source.state)
                || source != source::latest(tx, command.source)?
                || load(tx, command.target)?.is_some()
            {
                return Err(conflict());
            }
            if stored.phase == "Verified"
                && stored.candidate_digest.as_deref() == Some(expected_sha256)
                && stored.candidate_json.as_deref() == Some(json)
            {
                return Ok(());
            }
            if tx.execute(
                "UPDATE plugin_state_migrations SET phase='Verified', candidate_state_sha256=?2,
                    candidate_state_json=?3 WHERE command_digest=?1 AND phase='Started'",
                params![command.command_digest, state.state_sha256, state.json],
            )? != 1
            {
                return Err(conflict());
            }
            Ok(())
        })
    }
}

impl PluginStateMigration<'_> {
    fn validate(self) -> StorageResult<()> {
        self.source.validate()?;
        self.target.validate()?;
        if self.source.plugin_id != self.target.plugin_id
            || self.source.plugin_version == self.target.plugin_version
            || self.source.package_sha256 == self.target.package_sha256
            || self.expected_revision == u64::MAX
            || !is_file_digest(self.command_digest)
        {
            return Err(conflict());
        }
        Ok(())
    }
}

fn require_pending_upgrade(
    tx: &Transaction<'_>,
    command: PluginStateMigration<'_>,
) -> StorageResult<()> {
    let expected = command.expected_revision.to_string();
    let eligible: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM plugin_admin_intents i JOIN audit_records a
            ON a.audit_id='plugin-admin:' || i.intent_key || ':confirmed'
           WHERE i.command_digest=?1 AND i.plugin_id=?2 AND i.target_version=?3
             AND i.package_sha256=?4 AND i.expected_revision=?5 AND i.action='upgrade'
             AND i.resulting_revision IS NULL AND i.rejection_code IS NULL
             AND a.details_digest=i.command_digest AND a.action='plugin.upgrade'
             AND a.decision='confirmed' AND a.subject_id=i.subject_id AND a.device_id IS i.device_id
             AND a.plugin_id=i.plugin_id AND a.plugin_version=i.target_version)",
        params![
            command.command_digest,
            command.target.plugin_id,
            command.target.plugin_version,
            command.target.package_sha256,
            expected
        ],
        |row| row.get(0),
    )?;
    if !eligible {
        return Err(conflict());
    }
    Ok(())
}

fn retained(tx: &Transaction<'_>, command_digest: &str) -> StorageResult<Option<StoredMigration>> {
    Ok(tx.query_row(
        "SELECT plugin_id,source_version,source_package_sha256,source_schema_sha256,source_state_sha256,
            target_version,target_package_sha256,target_schema_sha256,expected_revision,phase,
            candidate_state_sha256,candidate_state_json
         FROM plugin_state_migrations WHERE command_digest=?1",
        [command_digest],
        |row| Ok(StoredMigration {
            plugin_id: row.get(0)?, source_version: row.get(1)?, source_package: row.get(2)?,
            source_schema: row.get(3)?, source_state: row.get(4)?, target_version: row.get(5)?,
            target_package: row.get(6)?, target_schema: row.get(7)?, expected_revision: row.get(8)?,
            phase: row.get(9)?, candidate_digest: row.get(10)?, candidate_json: row.get(11)?,
        }),
    ).optional()?)
}

impl StoredMigration {
    fn source(&self) -> PluginStatePin<'_> {
        PluginStatePin {
            plugin_id: &self.plugin_id,
            plugin_version: &self.source_version,
            package_sha256: &self.source_package,
            schema_sha256: &self.source_schema,
        }
    }

    fn target(&self) -> PluginStatePin<'_> {
        PluginStatePin {
            plugin_id: &self.plugin_id,
            plugin_version: &self.target_version,
            package_sha256: &self.target_package,
            schema_sha256: &self.target_schema,
        }
    }

    fn matches(&self, command: PluginStateMigration<'_>, source: &PluginPrivateState) -> bool {
        self.source() == command.source
            && self.target() == command.target
            && self.source_state == source.state_sha256
            && self.expected_revision == command.expected_revision.to_string()
    }
}
