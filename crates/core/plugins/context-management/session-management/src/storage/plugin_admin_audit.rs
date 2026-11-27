//! 在线插件管理的持久确认和发布回执。

use crate::storage::{
    SqliteStore, StorageError, StorageResult, attachment_gc::is_file_digest,
    plugin_state::PluginStateMigrationVerifier,
};
use rusqlite::{Transaction, params};
use sha2::{Digest, Sha256};

mod receipt;
mod reconcile;
use receipt::Stored;
pub(crate) use receipt::{require_migration_receipt, require_retained_receipt};
pub use reconcile::{
    PendingPluginAdmin, PluginAdminMigrationEvidence, PluginAdminPublication, PluginAdminSelection,
};

#[derive(Clone, Copy)]
pub struct PluginAdminIntent<'a> {
    pub action: &'a str,
    pub plugin_id: &'a str,
    pub target_version: &'a str,
    pub package_sha256: &'a str,
    pub expected_revision: u64,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub confirmation_digest: &'a str,
    pub subject_id: &'a str,
    pub device_id: Option<&'a str>,
}

impl PluginAdminIntent<'_> {
    /// 与 SQLite 意图相同的完整命令摘要，供选版 CAS 原子绑定。
    pub fn command_digest(self) -> StorageResult<String> {
        Ok(Identity::new(self)?.command)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum PluginAdminAdmission {
    New,
    Replay(String),
    Rejected(String),
    InDoubt,
    ConfirmationRequired,
}

impl SqliteStore {
    /// 缺少确认审计的未终结意图仍需冻结自动切流，直到可核验地完成对账。
    pub fn has_pending_plugin_admin(&self, plugin_id: &str) -> StorageResult<bool> {
        if !valid_text(plugin_id, 128) {
            return Err(conflict());
        }
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM plugin_admin_intents WHERE plugin_id=?1
                 AND resulting_revision IS NULL AND rejection_code IS NULL)",
                [plugin_id],
                |row| row.get(0),
            )?)
        })
    }

    /// 有历史的插件缺失选版时，禁止用当前启动配置补造 revision=0 证据。
    pub fn has_plugin_admin_history(&self, plugin_id: &str) -> StorageResult<bool> {
        if !valid_text(plugin_id, 128) {
            return Err(conflict());
        }
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM plugin_admin_intents WHERE plugin_id=?1)",
                [plugin_id],
                |row| row.get(0),
            )?)
        })
    }

    pub fn has_plugin_admin_intent(&self, idempotency_key: &str) -> StorageResult<bool> {
        let key = intent_key(idempotency_key)?;
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM plugin_admin_intents WHERE intent_key=?1)",
                [key],
                |row| row.get(0),
            )?)
        })
    }

    /// 确认意图和审计一起持久提交后，才返回允许切换路由的 New。
    pub fn begin_plugin_admin(
        &self,
        input: PluginAdminIntent<'_>,
        allow_new: impl FnOnce() -> bool,
    ) -> StorageResult<PluginAdminAdmission> {
        let identity = Identity::new(input)?;
        self.with_durable_transaction(|tx| {
            if let Some(found) = receipt::stored(tx, &identity)? {
                return match found {
                    Stored::Completed(response) => Ok(PluginAdminAdmission::Replay(response)),
                    Stored::Rejected(code) => Ok(PluginAdminAdmission::Rejected(code)),
                    Stored::Pending => Ok(PluginAdminAdmission::InDoubt),
                };
            }
            // 拿到写连接后才检查短期授权，避免请求排队时早先验证的挑战已过期。
            if !allow_new() {
                return Ok(PluginAdminAdmission::ConfirmationRequired);
            }
            if tx.execute(
                "INSERT INTO plugin_admin_intents(intent_key, command_digest, confirmation_digest,
                    action, plugin_id, target_version, package_sha256, expected_revision, subject_id, device_id, created_at)
                 SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE NOT EXISTS(SELECT 1 FROM plugin_admin_intents
                    WHERE plugin_id=?5 AND resulting_revision IS NULL AND rejection_code IS NULL)",
                params![identity.key, identity.command, input.confirmation_digest, input.action,
                    input.plugin_id, input.target_version, input.package_sha256,
                    input.expected_revision.to_string(), input.subject_id, input.device_id],
            )? == 0 {
                // 有未对账的发布时冻结同一插件，避免另一把幂等键覆盖选择证据。
                return Ok(PluginAdminAdmission::InDoubt);
            }
            identity.audit(tx, "confirmed", &identity.command)?;
            Ok(PluginAdminAdmission::New)
        })
    }

    /// 只在应用层核验已持久发布的选择后，保存不可变的成功回执。
    pub fn commit_plugin_admin(
        &self,
        input: PluginAdminIntent<'_>,
        response: &str,
        final_revision: u64,
    ) -> StorageResult<()> {
        self.commit_plugin_admin_with_migration(input, response, final_revision, None)
    }

    /// 由同一次落盘选版提供迁移证明。私有状态和审计回执一起转正。
    pub fn commit_plugin_admin_with_migration(
        &self,
        input: PluginAdminIntent<'_>,
        response: &str,
        final_revision: u64,
        published_state_sha256: Option<&str>,
    ) -> StorageResult<()> {
        let identity = Identity::new(input)?;
        self.complete_plugin_admin_with_migration(
            identity,
            response,
            final_revision,
            published_state_sha256,
            None,
        )
    }

    fn complete_plugin_admin_with_migration(
        &self,
        identity: Identity<'_>,
        response: &str,
        final_revision: u64,
        published_state_sha256: Option<&str>,
        verifier: Option<PluginStateMigrationVerifier<'_>>,
    ) -> StorageResult<()> {
        let report = receipt::validate(identity.input, response, final_revision)?;
        self.with_durable_transaction(|tx| {
            let complete_state = || {
                crate::storage::plugin_state::complete_admin_migration(
                    tx,
                    identity.input,
                    &identity.command,
                    report.previous(),
                    published_state_sha256,
                    verifier,
                )
            };
            match receipt::stored(tx, &identity)? {
                Some(Stored::Completed(existing)) if existing == response => {
                    return complete_state();
                }
                Some(Stored::Pending) => {}
                _ => return Err(conflict()),
            }
            if !identity.has_confirmation(tx)? {
                return Err(conflict());
            }
            complete_state()?;
            if tx.execute(
                "UPDATE plugin_admin_intents SET resulting_revision=?2, receipt_json=?3
                 WHERE intent_key=?1 AND resulting_revision IS NULL AND rejection_code IS NULL",
                params![identity.key, final_revision.to_string(), response],
            )? != 1
            {
                return Err(conflict());
            }
            // 状态迁移审计还绑定同一次选版发布的私有状态摘要，不记录正文。
            let details = match published_state_sha256 {
                Some(digest) => fingerprint(&[&identity.command, response, digest]),
                None => fingerprint(&[&identity.command, response]),
            };
            identity.audit(tx, "completed", &details)?;
            if let Ok(version) = i64::try_from(final_revision) {
                let category = match identity.input.action {
                    "upgrade" => "plugin_upgrade",
                    "rollback" => "plugin_rollback",
                    _ => "plugin_disable",
                };
                identity.notice(tx, "completed", category, version)?;
            }
            Ok(())
        })
    }

    /// 应用层明确证明未发布时终结命令。发布结果不确定时保留原意图，等待对账。
    pub fn reject_plugin_admin(
        &self,
        input: PluginAdminIntent<'_>,
        code: &str,
    ) -> StorageResult<()> {
        let identity = Identity::new(input)?;
        self.reject_plugin_admin_identity(identity, code)
    }

    fn reject_plugin_admin_identity(
        &self,
        identity: Identity<'_>,
        code: &str,
    ) -> StorageResult<()> {
        if !receipt::valid_rejection(code) {
            return Err(conflict());
        }
        self.with_durable_transaction(|tx| {
            match receipt::stored(tx, &identity)? {
                Some(Stored::Rejected(existing)) if existing == code => return Ok(()),
                Some(Stored::Pending) => {}
                _ => return Err(conflict()),
            }
            if !identity.has_confirmation(tx)?
                || tx.execute(
                    "UPDATE plugin_admin_intents SET rejection_code=?2 WHERE intent_key=?1
                     AND resulting_revision IS NULL AND rejection_code IS NULL",
                    params![identity.key, code],
                )? != 1
            {
                return Err(conflict());
            }
            crate::storage::plugin_state::reject_admin_migration(tx, &identity.command)?;
            identity.audit(tx, "rejected", &fingerprint(&[&identity.command, code]))?;
            if code == "unavailable"
                && let Ok(version) = i64::try_from(identity.input.expected_revision)
            {
                identity.notice(tx, "rejected", "plugin_failure", version)?;
            }
            Ok(())
        })
    }
}

struct Identity<'a> {
    input: PluginAdminIntent<'a>,
    key: String,
    command: String,
}

impl<'a> Identity<'a> {
    fn notice(
        &self,
        tx: &Transaction<'_>,
        phase: &str,
        category: &str,
        version: i64,
    ) -> StorageResult<()> {
        let subject = if self.input.subject_id == "launcher" {
            "local-user"
        } else {
            self.input.subject_id
        };
        crate::storage::notifications::publish_committed_notice(
            tx,
            &audit_id(&self.key, phase),
            subject,
            category,
            self.input.plugin_id,
            version,
        )
    }

    fn new(input: PluginAdminIntent<'a>) -> StorageResult<Self> {
        Self::with_key(input, intent_key(input.idempotency_key)?)
    }

    fn with_key(input: PluginAdminIntent<'a>, key: String) -> StorageResult<Self> {
        if !matches!(input.action, "upgrade" | "rollback" | "disable")
            || input.expected_revision == u64::MAX
            || !valid_text(input.plugin_id, 128)
            || !valid_text(input.target_version, 128)
            || !valid_text(input.request_id, 256)
            || !valid_text(input.subject_id, 256)
            || input
                .device_id
                .is_some_and(|device| !valid_text(device, 256))
            || !is_file_digest(input.package_sha256)
            || !is_file_digest(input.confirmation_digest)
            || !is_file_digest(&key)
        {
            return Err(conflict());
        }
        let command = fingerprint(&[
            &key,
            input.action,
            input.plugin_id,
            input.target_version,
            input.package_sha256,
            &input.expected_revision.to_string(),
            input.request_id,
            input.subject_id,
            input.device_id.unwrap_or(""),
            input.confirmation_digest,
        ]);
        Ok(Self {
            input,
            key,
            command,
        })
    }

    fn has_confirmation(&self, tx: &Transaction<'_>) -> StorageResult<bool> {
        let input = self.input;
        Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_records WHERE audit_id=?1 AND request_id=?2
              AND subject_id=?7 AND device_id IS ?8 AND plugin_id=?3 AND plugin_version=?4
              AND action=?5 AND resource=?3 AND decision='confirmed' AND details_digest=?6)",
            params![
                audit_id(&self.key, "confirmed"),
                input.request_id,
                input.plugin_id,
                input.target_version,
                format!("plugin.{}", input.action),
                self.command,
                input.subject_id,
                input.device_id
            ],
            |row| row.get(0),
        )?)
    }

    fn audit(&self, tx: &Transaction<'_>, phase: &str, digest: &str) -> StorageResult<()> {
        let input = self.input;
        if tx.execute(
            "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id,
                plugin_id, plugin_version, action, resource, decision, details_digest, device_id, retention_until)
             VALUES (?1,strftime('%Y-%m-%dT%H:%M:%fZ','now'),?2,?3,?9,?4,?5,?6,?4,?7,?8,?10,
                strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))",
            params![audit_id(&self.key, phase), self.key, input.request_id, input.plugin_id,
                input.target_version, format!("plugin.{}", input.action), phase, digest,
                input.subject_id, input.device_id],
        )? != 1 {
            return Err(conflict());
        }
        Ok(())
    }
}

fn intent_key(key: &str) -> StorageResult<String> {
    if !valid_text(key, 256) {
        return Err(conflict());
    }
    Ok(fingerprint(&["codeagent.plugin-admin-idempotency.v1", key]))
}

fn valid_text(value: &str, max: usize) -> bool {
    value.len() <= max && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn audit_id(key: &str, phase: &str) -> String {
    format!("plugin-admin:{key}:{phase}")
}

fn fingerprint(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

fn conflict() -> StorageError {
    StorageError::Conflict("plugin administration confirmation or outcome conflicts".into())
}
