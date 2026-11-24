//! 只凭复验的持久选版补写回执，避免崩溃后重复执行管理命令。

use super::{
    Identity, PluginAdminIntent, PluginStateMigrationVerifier, SqliteStore, StorageResult, conflict,
};
use rusqlite::params;

const PAGE_SIZE: usize = 32;

pub struct PendingPluginAdmin {
    key: String,
    command_digest: String,
    confirmation_digest: String,
    action: String,
    plugin_id: String,
    target_version: String,
    package_sha256: String,
    expected_revision: String,
    request_id: String,
    subject_id: String,
    device_id: Option<String>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct PluginAdminSelection<'a> {
    pub revision: u64,
    pub active: Option<(&'a str, &'a str)>,
    pub previous: Option<(&'a str, &'a str)>,
}

#[derive(Clone, Copy)]
pub struct PluginAdminPublication<'a> {
    pub command_digest: &'a str,
    pub selection: PluginAdminSelection<'a>,
}

pub struct PluginAdminMigrationEvidence<'a> {
    pub state_sha256: &'a str,
    pub verifier: PluginStateMigrationVerifier<'a>,
}

impl PendingPluginAdmin {
    pub fn key_digest(&self) -> &str {
        &self.key
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn command_digest(&self) -> &str {
        &self.command_digest
    }

    fn identity(&self) -> StorageResult<Identity<'_>> {
        // 从 SQLite 保留的最小命令字段重新计算原始授权摘要。
        let input = PluginAdminIntent {
            action: &self.action,
            plugin_id: &self.plugin_id,
            target_version: &self.target_version,
            package_sha256: &self.package_sha256,
            expected_revision: self.expected_revision.parse().map_err(|_| conflict())?,
            request_id: &self.request_id,
            idempotency_key: "",
            confirmation_digest: &self.confirmation_digest,
            subject_id: &self.subject_id,
            device_id: self.device_id.as_deref(),
        };
        let identity = Identity::with_key(input, self.key.clone())?;
        if identity.command != self.command_digest {
            return Err(conflict());
        }
        Ok(identity)
    }
}

impl SqliteStore {
    /// 分批读取未完成意图。缺少已确认审计的意图不能用于恢复。
    pub fn pending_plugin_admins(&self, after: &str) -> StorageResult<Vec<PendingPluginAdmin>> {
        self.with_read_connection(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT i.intent_key, i.command_digest, i.confirmation_digest, i.action, i.plugin_id,
                    i.target_version, i.package_sha256, i.expected_revision, a.request_id,
                    i.subject_id, i.device_id
                 FROM plugin_admin_intents i JOIN audit_records a
                    ON a.audit_id='plugin-admin:' || i.intent_key || ':confirmed'
                    AND a.details_digest=i.command_digest AND a.decision='confirmed'
                    AND a.subject_id=i.subject_id AND a.device_id IS i.device_id
                 WHERE i.resulting_revision IS NULL AND i.rejection_code IS NULL AND i.intent_key>?1
                 ORDER BY i.intent_key LIMIT ?2",
            )?;
            let rows = statement.query_map(params![after, PAGE_SIZE], |row| {
                Ok(PendingPluginAdmin {
                    key: row.get(0)?,
                    command_digest: row.get(1)?,
                    confirmation_digest: row.get(2)?,
                    action: row.get(3)?,
                    plugin_id: row.get(4)?,
                    target_version: row.get(5)?,
                    package_sha256: row.get(6)?,
                    expected_revision: row.get(7)?,
                    request_id: row.get(8)?,
                    subject_id: row.get(9)?,
                    device_id: row.get(10)?,
                })
            })?;
            rows.collect::<Result<_, _>>().map_err(Into::into)
        })
    }

    /// 调用方在安装库发布锁内传入已复验签名与摘要的选版。
    pub fn reconcile_plugin_admin(
        &self,
        pending: &PendingPluginAdmin,
        current: PluginAdminSelection<'_>,
        published: Option<PluginAdminPublication<'_>>,
    ) -> StorageResult<bool> {
        self.reconcile_plugin_admin_with_migration(pending, current, published, None)
    }

    /// 同一选版记录携带迁移状态摘要时，状态和回执在同一 SQLite 事务发布。
    pub fn reconcile_plugin_admin_with_migration(
        &self,
        pending: &PendingPluginAdmin,
        current: PluginAdminSelection<'_>,
        published: Option<PluginAdminPublication<'_>>,
        migration: Option<PluginAdminMigrationEvidence<'_>>,
    ) -> StorageResult<bool> {
        let identity = pending.identity()?;
        let input = identity.input;
        let target = Some((input.target_version, input.package_sha256));
        if let Some(proof) = published.filter(|proof| proof.command_digest == identity.command) {
            let selection = proof.selection;
            if Some(selection.revision) != input.expected_revision.checked_add(1)
                || selection.revision > current.revision
                || (selection.revision == current.revision && selection != current)
                || match input.action {
                    "disable" => selection.active.is_some() || selection.previous != target,
                    _ => selection.active != target,
                }
            {
                return Ok(false);
            }
            let encoded = serde_json::json!({
                "state": "applied",
                "action": input.action,
                "target_version": input.target_version,
                "package_sha256": input.package_sha256,
                "plugin_id": input.plugin_id,
                "revision": selection.revision,
                "active_version": selection.active.map(|pin| pin.0),
                "active_package_sha256": selection.active.map(|pin| pin.1),
                "previous_version": selection.previous.map(|pin| pin.0),
                "previous_package_sha256": selection.previous.map(|pin| pin.1),
            })
            .to_string();
            self.complete_plugin_admin_with_migration(
                identity,
                &encoded,
                selection.revision,
                migration.as_ref().map(|evidence| evidence.state_sha256),
                migration.as_ref().map(|evidence| evidence.verifier),
            )?;
            return Ok(true);
        }
        if current.revision == input.expected_revision
            && match input.action {
                "disable" => current.active == target,
                "rollback" => current.previous == target,
                _ => current.active != target,
            }
        {
            self.reject_plugin_admin_identity(identity, "unavailable")?;
            return Ok(true);
        }
        // 更高 revision、无命令绑定的目标版本或缺失初始记录仍需人工核验。
        Ok(false)
    }
}
