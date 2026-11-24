//! 设备撤销是持久安全事实，只投影脱敏的设备摘要。

use super::{StorageResult, conflict, fingerprint, publish_committed_notice};
use rusqlite::{Transaction, params};

pub(crate) fn publish_device_revocation(
    tx: &Transaction<'_>,
    device_id: &str,
    version: i64,
) -> StorageResult<()> {
    let (owner, at): (String, String) = tx.query_row(
        "SELECT owner_id,revoked_at FROM devices WHERE device_id=?1 AND revoked_at IS NOT NULL",
        [device_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let resource = fingerprint(&[&owner, device_id]);
    let id = format!("security-device-revocation:{resource}");
    if tx.execute(
        "INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,action,resource,
             decision,details_digest,retention_until)
         VALUES(?1,?2,?1,?1,?3,'device.revoke',?4,'revoked',?4,strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))",
        params![id,at,owner,resource],
    )? != 1 {
        return Err(conflict());
    }
    publish_committed_notice(tx, &id, &owner, "security", &resource, version)
}
