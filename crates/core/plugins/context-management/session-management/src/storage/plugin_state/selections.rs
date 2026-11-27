//! 回滚和停用保留已存在版本的状态。管理回执与启动时使用的选版证明同事务提交。

use super::*;
use crate::storage::{
    PluginAdminIntent, PluginAdminPublication, PluginAdminSelection,
    plugin_admin_audit::require_retained_receipt,
};
use rusqlite::Transaction;

struct RetainedSelection {
    command_digest: String,
    plugin_id: String,
    version: String,
    package: String,
    schema: String,
    state_digest: String,
    revision: String,
    active: bool,
}

const PROJECTION: &str = "command_digest,plugin_id,plugin_version,package_sha256,schema_sha256,
    state_sha256,revision,active";

impl SqliteStore {
    /// 核对同一管理命令、revision 及活动和上一版本。不可变证明与业务 head 分开加载。
    pub fn verify_committed_plugin_state_selection(
        &self,
        proof: PluginAdminPublication<'_>,
        pin: PluginStatePin<'_>,
        state_sha256: &str,
    ) -> StorageResult<PluginPrivateState> {
        pin.validate()?;
        let target = (pin.plugin_version, pin.package_sha256);
        let published = proof.selection;
        let active = match published.active {
            Some(pin) if pin == target => true,
            None if published.previous == Some(target) => false,
            _ => return Err(conflict()),
        };
        if !is_file_digest(proof.command_digest) || !is_file_digest(state_sha256) {
            return Err(conflict());
        }
        self.with_read_transaction(|tx| {
            let selection = by_command(tx, proof.command_digest)?.ok_or_else(conflict)?;
            if !selection.matches(pin, published.revision, active, state_sha256) {
                return Err(conflict());
            }
            selection
                .verify(tx, Some(published))
                .map(|(_, state)| state)
        })
    }
}

pub(super) fn complete_retained_selection(
    tx: &Transaction<'_>,
    input: PluginAdminIntent<'_>,
    command_digest: &str,
    previous: Option<(&str, &str)>,
    published_state: Option<&str>,
    verifier: Option<PluginStateMigrationVerifier<'_>>,
) -> StorageResult<()> {
    let schema = schema_for(
        tx,
        input.plugin_id,
        input.target_version,
        input.package_sha256,
    )?;
    let (schema, published_state) = match (schema, published_state) {
        (None, None) => {
            if let Some((version, package)) = previous
                && schema_for(tx, input.plugin_id, version, package)?.is_some()
            {
                return Err(conflict());
            }
            return Ok(());
        }
        (Some(schema), Some(state)) => (schema, state),
        _ => return Err(conflict()),
    };
    let active = match input.action {
        "rollback" => true,
        "disable" => false,
        _ => return Err(conflict()),
    };
    let pin = PluginStatePin {
        plugin_id: input.plugin_id,
        plugin_version: input.target_version,
        package_sha256: input.package_sha256,
        schema_sha256: &schema,
    };
    pin.validate()?;
    let base = load(tx, pin)?.ok_or_else(conflict)?;
    if base.state_sha256 != published_state {
        return Err(conflict());
    }
    if let Some(previous) = previous.filter(|_| active) {
        let from_schema =
            schema_for(tx, pin.plugin_id, previous.0, previous.1)?.ok_or_else(conflict)?;
        let from = PluginStatePin {
            plugin_id: pin.plugin_id,
            plugin_version: previous.0,
            package_sha256: previous.1,
            schema_sha256: &from_schema,
        };
        migration::require_rollback_lineage(tx, from, pin)?;
        let old_base = load(tx, from)?.ok_or_else(conflict)?;
        if verifier.is_some_and(|verify| !verify(&from_schema, &old_base.json, &schema, &base.json))
        {
            return Err(conflict());
        }
    } else {
        // 从停用状态重新上线时，原操作必须已经提交同一个保留版本，不能补造历史。
        if active {
            let prior = by_plugin_revision(tx, pin.plugin_id, input.expected_revision)?
                .ok_or_else(conflict)?;
            if !prior.matches(pin, input.expected_revision, false, published_state) {
                return Err(conflict());
            }
            prior.verify(tx, None)?;
        }
        if verifier.is_some_and(|verify| !verify(&schema, &base.json, &schema, &base.json)) {
            return Err(conflict());
        }
    }
    let revision = input
        .expected_revision
        .checked_add(1)
        .ok_or_else(conflict)?;
    if let Some(existing) = by_command(tx, command_digest)? {
        return if existing.matches(pin, revision, active, published_state) {
            Ok(())
        } else {
            Err(conflict())
        };
    }
    tx.execute(
        "INSERT INTO plugin_state_selection_receipts(command_digest,plugin_id,plugin_version,
           package_sha256,schema_sha256,state_sha256,revision,active)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            command_digest,
            pin.plugin_id,
            pin.plugin_version,
            pin.package_sha256,
            pin.schema_sha256,
            published_state,
            revision.to_string(),
            active
        ],
    )?;
    Ok(())
}

pub(super) fn latest_revision(tx: &Transaction<'_>, plugin_id: &str) -> StorageResult<Option<u64>> {
    let query = format!(
        "SELECT {PROJECTION} FROM plugin_state_selection_receipts WHERE plugin_id=?1
         ORDER BY length(revision) DESC, revision DESC LIMIT 1"
    );
    tx.query_row(&query, [plugin_id], RetainedSelection::row)
        .optional()?
        .map(|selection| selection.verify(tx, None).map(|(revision, _)| revision))
        .transpose()
}

fn schema_for(
    db: &Connection,
    plugin: &str,
    version: &str,
    package: &str,
) -> StorageResult<Option<String>> {
    Ok(db
        .query_row(
            "SELECT schema_sha256 FROM plugin_private_states
         WHERE plugin_id=?1 AND plugin_version=?2 AND package_sha256=?3",
            params![plugin, version, package],
            |row| row.get(0),
        )
        .optional()?)
}

fn by_command(db: &Connection, command_digest: &str) -> StorageResult<Option<RetainedSelection>> {
    let query =
        format!("SELECT {PROJECTION} FROM plugin_state_selection_receipts WHERE command_digest=?1");
    Ok(db
        .query_row(&query, [command_digest], RetainedSelection::row)
        .optional()?)
}

fn by_plugin_revision(
    db: &Connection,
    plugin: &str,
    revision: u64,
) -> StorageResult<Option<RetainedSelection>> {
    let query = format!(
        "SELECT {PROJECTION} FROM plugin_state_selection_receipts WHERE plugin_id=?1 AND revision=?2"
    );
    Ok(db
        .query_row(
            &query,
            params![plugin, revision.to_string()],
            RetainedSelection::row,
        )
        .optional()?)
}

impl RetainedSelection {
    fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            command_digest: row.get(0)?,
            plugin_id: row.get(1)?,
            version: row.get(2)?,
            package: row.get(3)?,
            schema: row.get(4)?,
            state_digest: row.get(5)?,
            revision: row.get(6)?,
            active: row.get(7)?,
        })
    }

    fn pin(&self) -> PluginStatePin<'_> {
        PluginStatePin {
            plugin_id: &self.plugin_id,
            plugin_version: &self.version,
            package_sha256: &self.package,
            schema_sha256: &self.schema,
        }
    }

    fn matches(&self, pin: PluginStatePin<'_>, revision: u64, active: bool, digest: &str) -> bool {
        self.pin() == pin
            && self.revision == revision.to_string()
            && self.active == active
            && self.state_digest == digest
    }

    fn verify(
        &self,
        tx: &Transaction<'_>,
        published: Option<PluginAdminSelection<'_>>,
    ) -> StorageResult<(u64, PluginPrivateState)> {
        let pin = self.pin();
        pin.validate()?;
        let revision: u64 = self.revision.parse().map_err(|_| conflict())?;
        if revision.to_string() != self.revision || !is_file_digest(&self.command_digest) {
            return Err(conflict());
        }
        require_retained_receipt(
            tx,
            &self.command_digest,
            pin,
            revision,
            self.active,
            published,
        )?;
        let base = load(tx, pin)?.ok_or_else(conflict)?;
        if base.state_sha256 != self.state_digest {
            return Err(conflict());
        }
        Ok((revision, base))
    }
}
