//! 启动时交叉核对落盘选版证明、原管理回执和实际版本状态。

use super::*;
use crate::storage::plugin_admin_audit::require_migration_receipt;

impl SqliteStore {
    /// 活动指针即使缺失，也不能使服务回到早于已提交状态变更的版本。
    pub fn latest_committed_plugin_state_migration_revision(
        &self,
        plugin_id: &str,
    ) -> StorageResult<Option<u64>> {
        self.with_read_connection(|db| latest_migration_revision(db, plugin_id))
    }

    /// 已知的最新持久选版也包含从保留版本回滚和停用，不能退回较旧活动指针。
    pub fn latest_committed_plugin_state_revision(
        &self,
        plugin_id: &str,
    ) -> StorageResult<Option<u64>> {
        self.with_read_transaction(|tx| {
            let migration = latest_migration_revision(tx, plugin_id)?;
            let retained =
                crate::storage::plugin_state::selections::latest_revision(tx, plugin_id)?;
            Ok(migration.max(retained))
        })
    }

    /// 回滚许可只说明存在历史关系。恢复一次具体发布还需校验命令、方向和发布版本。
    pub fn verify_committed_plugin_state_migration(
        &self,
        command: PluginStateMigration<'_>,
        published_revision: u64,
        state_sha256: &str,
    ) -> StorageResult<PluginPrivateState> {
        command.validate()?;
        if command.expected_revision.checked_add(1) != Some(published_revision)
            || !is_file_digest(state_sha256)
        {
            return Err(conflict());
        }
        self.with_read_transaction(|tx| {
            let migration = retained(tx, command.command_digest)?.ok_or_else(conflict)?;
            let source = source::for_migration(tx, command.command_digest, command.source)?;
            if migration.phase != "Committed"
                || !migration.matches(command, &source.state)
                || migration.candidate_digest.as_deref() != Some(state_sha256)
            {
                return Err(conflict());
            }
            require_migration_receipt(tx, command, published_revision)?;
            let target = load(tx, command.target)?.ok_or_else(conflict)?;
            if target.state_sha256 != state_sha256 {
                return Err(conflict());
            }
            Ok(target)
        })
    }
}

fn latest_migration_revision(db: &Connection, plugin_id: &str) -> StorageResult<Option<u64>> {
    // 大于 i64 的 revision 也以规范十进制文本保存，先按长度再按字典顺序排序。
    let latest: Option<(String, Option<String>)> = db.query_row(
                "SELECT m.expected_revision, i.resulting_revision
                 FROM plugin_state_migrations m LEFT JOIN plugin_admin_intents i
                   ON i.command_digest=m.command_digest AND i.plugin_id=m.plugin_id
                   AND i.action='upgrade' AND i.expected_revision=m.expected_revision
                   AND i.target_version=m.target_version AND i.package_sha256=m.target_package_sha256
                   AND i.receipt_json IS NOT NULL AND i.rejection_code IS NULL
                 WHERE m.phase='Committed' AND m.plugin_id=?1
                 ORDER BY length(m.expected_revision) DESC, m.expected_revision DESC LIMIT 1",
                [plugin_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?;
    let Some((prior, committed)) = latest else {
        return Ok(None);
    };
    let revision = prior
        .parse::<u64>()
        .ok()
        .filter(|revision| revision.to_string() == prior)
        .and_then(|revision| revision.checked_add(1))
        .ok_or_else(conflict)?;
    if committed.as_deref() != Some(revision.to_string().as_str()) {
        return Err(conflict());
    }
    Ok(Some(revision))
}
