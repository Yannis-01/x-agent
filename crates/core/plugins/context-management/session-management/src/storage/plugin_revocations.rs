//! 从插件库不可回退的撤销证明重建数据库登记和安全审计。

use crate::storage::{SqliteStore, StorageError, StorageResult, attachment_gc::is_file_digest};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

const OPERATOR: &str = "local-launcher";
pub(crate) const EMERGENCY_EVENT_PREFIX: &str = "plugin-emergency-revocation:";

#[derive(Clone, Copy)]
pub struct PluginRevocation<'a> {
    pub plugin_id: &'a str,
    pub version: &'a str,
    pub host_api_range: &'a str,
    pub runtime_kind: &'a str,
    pub replace_policy: &'a str,
    pub manifest_sha256: &'a str,
    pub signature_sha256: &'a str,
    pub package_sha256: &'a str,
    pub state_schema_sha256: Option<&'a str>,
    pub storage_reference: &'a str,
    pub reason: &'a str,
    pub revoked_at_unix_seconds: i64,
    pub emergency: bool,
}

impl SqliteStore {
    pub fn projected_plugin_revocations(&self) -> StorageResult<Vec<(String, String)>> {
        self.with_read_connection(|db| {
            let mut rows = db.prepare_cached(
                "SELECT plugin_id,plugin_version FROM plugin_revocations ORDER BY plugin_id,plugin_version",
            )?;
            let records = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(records.collect::<Result<_, _>>()?)
        })
    }

    /// 调用方持有实例锁。以独立证明为事实源，一次事务提交登记、撤销、审计和通知。
    pub fn project_plugin_revocation(&self, record: PluginRevocation<'_>) -> StorageResult<bool> {
        if ![
            record.manifest_sha256,
            record.signature_sha256,
            record.package_sha256,
        ]
        .into_iter()
        .chain(record.state_schema_sha256)
        .all(is_file_digest)
            || !matches!(record.runtime_kind, "worker" | "wasm")
            || !matches!(record.replace_policy, "fixed" | "allowlisted" | "disabled")
            || [
                record.plugin_id,
                record.version,
                record.host_api_range,
                record.reason,
                record.storage_reference,
            ]
            .iter()
            .any(|field| field.trim().is_empty() || field.chars().any(char::is_control))
            || record.revoked_at_unix_seconds <= 0
        {
            return Err(conflict());
        }
        self.with_durable_transaction(|tx| {
            register_package(tx, record)?;
            if let Some(matches) = tx.query_row(
                "SELECT reason=?3 AND revoked_by=?4 AND unixepoch(revoked_at)=?5
                 FROM plugin_revocations WHERE plugin_id=?1 AND plugin_version=?2",
                params![record.plugin_id, record.version, record.reason, OPERATOR, record.revoked_at_unix_seconds],
                |row| row.get::<_, bool>(0),
            ).optional()? {
                let prior_emergency: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM notifications WHERE event_id=?1
                       AND subject_id='local-user' AND category='security' AND resource_key=?2
                       AND resource_version=0)",
                    params![format!("{EMERGENCY_EVENT_PREFIX}{}", record.package_sha256), record.package_sha256],
                    |row| row.get(0),
                )?;
                return if matches && prior_emergency == record.emergency {
                    Ok(false)
                } else {
                    Err(conflict())
                };
            }
            tx.execute(
                "INSERT INTO plugin_revocations(plugin_id,plugin_version,reason,revoked_by,revoked_at)
                 VALUES(?1,?2,?3,?4,strftime('%Y-%m-%dT%H:%M:%fZ',?5,'unixepoch'))",
                params![record.plugin_id, record.version, record.reason, OPERATOR, record.revoked_at_unix_seconds],
            )?;
            append_audit(tx, record)?;
            Ok(true)
        })
    }
}

fn register_package(tx: &Transaction<'_>, record: PluginRevocation<'_>) -> StorageResult<()> {
    // 旧离线安装可能只包含文件收据。补登记时保持已知摘要，不推断未知风险等级。
    tx.execute(
        "INSERT INTO plugin_versions(plugin_id,plugin_version,host_api_range,runtime_kind,
             manifest_digest,signature_digest,state_schema_version,risk_level,replace_policy,
             certification_state,created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,'unclassified',?8,'unverified',
                strftime('%Y-%m-%dT%H:%M:%fZ',?9,'unixepoch'))
         ON CONFLICT(plugin_id,plugin_version) DO NOTHING",
        params![
            record.plugin_id,
            record.version,
            record.host_api_range,
            record.runtime_kind,
            record.manifest_sha256,
            record.signature_sha256,
            record.state_schema_sha256.unwrap_or("unavailable"),
            record.replace_policy,
            record.revoked_at_unix_seconds
        ],
    )?;
    tx.execute(
        "INSERT INTO plugin_packages(package_id,plugin_id,plugin_version,storage_reference,package_digest)
         VALUES(?1,?2,?3,?4,?1) ON CONFLICT DO NOTHING",
        params![record.package_sha256, record.plugin_id, record.version, record.storage_reference],
    )?;
    let consistent: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM plugin_versions v JOIN plugin_packages p
             USING(plugin_id,plugin_version)
         WHERE v.plugin_id=?1 AND v.plugin_version=?2 AND v.manifest_digest=?3
           AND v.signature_digest=?4 AND p.package_digest=?5 AND p.storage_reference=?6)",
        params![
            record.plugin_id,
            record.version,
            record.manifest_sha256,
            record.signature_sha256,
            record.package_sha256,
            record.storage_reference
        ],
        |row| row.get(0),
    )?;
    if !consistent {
        return Err(conflict());
    }
    Ok(())
}

fn append_audit(tx: &Transaction<'_>, record: PluginRevocation<'_>) -> StorageResult<()> {
    let (prefix, action) = if record.emergency {
        (EMERGENCY_EVENT_PREFIX, "plugin.emergency_revoke")
    } else {
        ("plugin-revocation:", "plugin.revoke")
    };
    let audit_id = format!("{prefix}{}", record.package_sha256);
    let details = format!("{:x}", Sha256::digest(record.reason.as_bytes()));
    tx.execute(
        "INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,plugin_id,
             plugin_version,action,resource,decision,details_digest,retention_until)
         VALUES(?1,strftime('%Y-%m-%dT%H:%M:%fZ',?6,'unixepoch'),?1,?1,?2,?3,?4,
             ?8,?5,'revoked',?7,strftime('%Y-%m-%dT%H:%M:%fZ',?6,'unixepoch','+90 days'))",
        params![
            audit_id,
            OPERATOR,
            record.plugin_id,
            record.version,
            record.package_sha256,
            record.revoked_at_unix_seconds,
            details,
            action
        ],
    )?;
    crate::storage::notifications::publish_committed_notice(
        tx,
        &audit_id,
        "local-user",
        "security",
        record.package_sha256,
        0,
    )
}

fn conflict() -> StorageError {
    StorageError::Conflict(
        "plugin revocation differs from the persisted package or original action".into(),
    )
}
