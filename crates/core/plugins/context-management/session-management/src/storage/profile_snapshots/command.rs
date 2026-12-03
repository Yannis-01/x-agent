//! 固定配置命令身份，审计仅保存字段路径、策略和摘要。

use super::*;
use configuration_and_feature_flags_contracts::config::UpdatePolicy;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) struct ReplayIdentity<'a> {
    key: String,
    digest: &'a str,
    subject: &'a str,
    device: Option<&'a str>,
}

pub(super) struct Prepared<'a> {
    pub(super) identity: ReplayIdentity<'a>,
    pub(super) effective_json: String,
    pub(super) admission_digest: String,
    write: ProfileSnapshotWrite<'a>,
    operation: &'static str,
    rollback_id: Option<&'a str>,
    changes_json: String,
    paths: BTreeSet<&'a str>,
}

impl<'a> ReplayIdentity<'a> {
    pub(super) fn new(
        key: &str,
        digest: &'a str,
        subject: &'a str,
        device: Option<&'a str>,
    ) -> StorageResult<Self> {
        if !valid_text(key)
            || !is_file_digest(digest)
            || !valid_text(subject)
            || device.is_some_and(|id| {
                // 设备标识沿用凭据登记的长度，命令键仍使用更小的上限。
                id.is_empty()
                    || id.trim() != id
                    || id.len() > 512
                    || id.chars().any(char::is_control)
            })
        {
            return Err(conflict());
        }
        Ok(Self {
            key: super::digest(key.as_bytes()),
            digest,
            subject,
            device,
        })
    }

    pub(super) fn find(&self, db: &Connection) -> StorageResult<Option<(String, String)>> {
        let row: Option<(String, String, bool)> = db
            .query_row(
                "SELECT snapshot_id, admission_digest,
                    command_digest=?2 AND subject_id=?3 AND device_id IS ?4
             FROM service_profile_revisions WHERE command_key=?1",
                params![self.key, self.digest, self.subject, self.device],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        row.map(|(snapshot_id, admission, matches)| {
            if !matches || !is_file_digest(&admission) {
                return Err(StorageError::DuplicateIdempotency);
            }
            Ok((snapshot_id, admission))
        })
        .transpose()
    }
}

impl<'a> Prepared<'a> {
    pub(super) fn new(write: ProfileSnapshotWrite<'a>) -> StorageResult<Self> {
        let identity = ReplayIdentity::new(
            write.idempotency_key,
            write.command_digest,
            write.subject_id,
            write.device_id,
        )?;
        if !is_file_digest(write.source_digest)
            || !valid_text(write.request_id)
            || write.fields.len() > 512
            || (write.operation == ProfileSnapshotOperation::Initialize) != write.fields.is_empty()
        {
            return Err(conflict());
        }
        let (operation, layer, rollback_id) = match write.operation {
            ProfileSnapshotOperation::Initialize => ("initialize", "startup", None),
            ProfileSnapshotOperation::Apply => ("apply", "deployment", None),
            ProfileSnapshotOperation::Rollback { snapshot_id } if valid_text(snapshot_id) => {
                ("rollback", "history", Some(snapshot_id))
            }
            ProfileSnapshotOperation::Rebase
                if write.subject_id == "local-service" && write.device_id.is_none() =>
            {
                ("rebase", "startup", None)
            }
            _ => return Err(conflict()),
        };
        let effective_json = serde_json::to_string(write.profile).map_err(|_| conflict())?;
        if effective_json.len() > MAX_PROFILE_BYTES {
            return Err(conflict());
        }
        let mut paths = BTreeSet::new();
        let mut fields = Vec::with_capacity(write.fields.len());
        for field in write.fields {
            if !valid_text(&field.path)
                || !paths.insert(field.path.as_str())
                || !is_file_digest(&field.old_digest)
                || !is_file_digest(&field.new_digest)
                || field.old_digest == field.new_digest
            {
                return Err(conflict());
            }
            let policy = match field.policy {
                UpdatePolicy::HotUpdate => "hot_update",
                UpdatePolicy::FiberUpdate => "fiber_update",
                UpdatePolicy::EraReplace => "era_replace",
            };
            fields.push(json!({
                "path": field.path, "policy": policy, "old_sha256": field.old_digest,
                "new_sha256": field.new_digest,
            }));
        }
        let changes_json =
            json!({ "fields": fields, "source_layer": layer, "schema_version": SCHEMA_VERSION })
                .to_string();
        let admission = json!({
            "key": identity.key, "command_digest": write.command_digest, "actor": write.subject_id,
            "device": write.device_id, "request_id": write.request_id, "operation": operation,
            "expected_revision": write.expected_revision, "rollback_id": rollback_id,
            "source_digest": write.source_digest, "snapshot_digest": digest(effective_json.as_bytes()),
            "changes_digest": digest(changes_json.as_bytes()),
        });
        Ok(Self {
            identity,
            effective_json,
            admission_digest: digest(admission.to_string().as_bytes()),
            write,
            operation,
            rollback_id,
            changes_json,
            paths,
        })
    }

    /// 拒绝缺失或误写的变更摘要，避免审计与实际完整快照不一致。
    pub(super) fn verify_changes(&self, old: &str) -> StorageResult<()> {
        let old: Value = serde_json::from_str(old).map_err(|_| conflict())?;
        let new: Value = serde_json::from_str(&self.effective_json).map_err(|_| conflict())?;
        for field in self.write.fields {
            let old_digest = field_digest(&old, &field.path)?;
            let new_digest = field_digest(&new, &field.path)?;
            if old_digest != field.old_digest || new_digest != field.new_digest {
                return Err(conflict());
            }
        }
        if !covers_changes(&old, &new, "", &self.paths) {
            return Err(conflict());
        }
        Ok(())
    }

    pub(super) fn publish(
        &self,
        tx: &Transaction<'_>,
        id: &str,
        revision: i64,
        previous: Option<&str>,
        now: &str,
    ) -> StorageResult<()> {
        tx.execute(
            "INSERT INTO service_profile_revisions(revision,snapshot_id,previous_id,operation,rollback_id,
                command_key,command_digest,admission_digest,subject_id,device_id,changes_json)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![revision, id, previous, self.operation, self.rollback_id, self.identity.key,
                self.identity.digest, self.admission_digest, self.identity.subject, self.identity.device,
                self.changes_json],
        )?;
        tx.execute(
            "INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,device_id,
                action,resource,decision,details_digest,retention_until)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'applied',?9,
                strftime('%Y-%m-%dT%H:%M:%fZ',?2,'+90 days'))",
            params![format!("profile:{}", self.identity.key), now, self.identity.digest,
                self.write.request_id, self.identity.subject, self.identity.device,
                format!("profile.{}", self.operation), id, self.admission_digest],
        )?;
        Ok(())
    }
}

fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn field_digest(value: &Value, path: &str) -> StorageResult<String> {
    let leaf = path
        .split('.')
        .try_fold(value, |value, part| value.get(part))
        .unwrap_or(&Value::Null);
    let encoded = serde_json::to_vec(leaf).map_err(|_| conflict())?;
    Ok(digest(&encoded))
}

fn covers_changes(old: &Value, new: &Value, path: &str, paths: &BTreeSet<&str>) -> bool {
    if old == new || paths.contains(path) {
        return true;
    }
    let (Value::Object(old), Value::Object(new)) = (old, new) else {
        return false;
    };
    old.keys()
        .chain(new.keys().filter(|key| !old.contains_key(*key)))
        .all(|key| {
            let child = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            covers_changes(
                old.get(key).unwrap_or(&Value::Null),
                new.get(key).unwrap_or(&Value::Null),
                &child,
                paths,
            )
        })
}

#[cfg(test)]
#[path = "../../../tests/unit/storage/profile_snapshots/command/tests.rs"]
mod tests;
