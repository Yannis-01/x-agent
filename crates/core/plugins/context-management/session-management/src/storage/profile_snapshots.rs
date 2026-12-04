//! 现有配置快照表保存有效 Profile。实例修订记录负责发布、回滚和幂等重放。

use crate::storage::{
    RestoredTurnQueue, SqliteStore, StorageError, StorageResult,
    attachment_gc::is_file_digest,
    read_pool::ReadPool,
    turn_restore::{read_restored_turn_queue, restore_turn_queue},
};
use configuration_and_feature_flags_contracts::config::{FieldChange, Profile, SCHEMA_VERSION};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use std::path::Path;

mod command;
use command::{Prepared, ReplayIdentity};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredProfileSnapshot {
    pub snapshot_id: String,
    pub revision: u64,
    pub previous_id: Option<String>,
    pub effective_json: String,
    pub source_digest: String,
    pub schema_version: u32,
    pub created_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileSnapshotOperation<'a> {
    Initialize,
    Apply,
    Rollback { snapshot_id: &'a str },
    Rebase,
}

#[derive(Clone, Copy)]
pub struct ProfileSnapshotWrite<'a> {
    pub expected_revision: u64,
    pub operation: ProfileSnapshotOperation<'a>,
    /// 由可信应用完成严格 Schema、插件目录和权限校验后提交，不接收 YAML 或密钥材料。
    pub profile: &'a Profile,
    pub source_digest: &'a str,
    pub command_digest: &'a str,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub subject_id: &'a str,
    pub device_id: Option<&'a str>,
    pub fields: &'a [FieldChange],
}

#[derive(Debug, Eq, PartialEq)]
pub struct ProfileSnapshotCommit {
    pub snapshot: StoredProfileSnapshot,
    /// 已提交的历史回执可重复读取，但不得再向当前运行时发布。
    pub replayed: bool,
}

const MAX_PROFILE_BYTES: usize = 256 * 1024;
const PROFILE_REVISIONS_MIGRATION: u32 = 22;

impl SqliteStore {
    pub fn active_profile_snapshot(&self) -> StorageResult<Option<StoredProfileSnapshot>> {
        self.with_read_connection(|db| read(db, None))
    }

    /// Read the committed Profile from an existing database without starting the service or migrating it.
    pub fn read_existing_active_profile(
        path: &Path,
    ) -> StorageResult<Option<StoredProfileSnapshot>> {
        ReadPool::new(path, 1)?.read(None::<fn() -> bool>, |db| {
            let has_revisions: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='service_profile_revisions')",
                [],
                |row| row.get(0),
            )?;
            if !has_revisions {
                let migrated: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version >= ?1)",
                    [PROFILE_REVISIONS_MIGRATION],
                    |row| row.get(0),
                )?;
                return if migrated { Err(conflict()) } else { Ok(None) };
            }
            read(db, None)
        })
    }

    /// 启动重读 YAML 时，仅沿用由操作员显式管理的热更新字段。
    pub fn profile_hot_override_paths(&self) -> StorageResult<Vec<String>> {
        self.with_read_connection(|db| {
            let mut statement = db.prepare_cached(
                "SELECT DISTINCT json_extract(field.value, '$.path') AS path
                 FROM service_profile_revisions revision
                 JOIN json_each(revision.changes_json, '$.fields') field
                 WHERE revision.operation IN ('apply', 'rollback')
                   AND json_extract(field.value, '$.policy')='hot_update'
                 ORDER BY path",
            )?;
            Ok(statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?)
        })
    }

    pub fn profile_snapshot(&self, id: &str) -> StorageResult<Option<StoredProfileSnapshot>> {
        self.with_read_connection(|db| read(db, Some(id)))
    }

    /// 旧版 Turn 可能未固定实例 Profile。已引用的新版快照缺失时不能借用当前配置。
    pub fn turn_profile_snapshot(
        &self,
        turn_id: &str,
    ) -> StorageResult<Option<StoredProfileSnapshot>> {
        self.with_read_transaction(|tx| read_turn_profile(tx, turn_id))
    }

    pub fn replay_profile_snapshot(
        &self,
        idempotency_key: &str,
        command_digest: &str,
        subject_id: &str,
        device_id: Option<&str>,
    ) -> StorageResult<Option<StoredProfileSnapshot>> {
        let identity = ReplayIdentity::new(idempotency_key, command_digest, subject_id, device_id)?;
        self.with_read_transaction(|tx| {
            identity
                .find(tx)?
                .map(|(id, _)| read(tx, Some(&id))?.ok_or_else(conflict))
                .transpose()
        })
    }

    /// 快照、版本推进与审计事实一起提交。先读取精确回执，再检查当前修订。
    pub fn commit_profile_snapshot(
        &self,
        write: ProfileSnapshotWrite<'_>,
    ) -> StorageResult<ProfileSnapshotCommit> {
        self.commit_profile_snapshot_with(write, |_, _| Ok(()))
            .map(|(commit, ())| commit)
    }

    /// 启动选版和队列恢复同事务提交，失败的启动不会伪造 TurnStarted 事实。
    pub fn commit_startup_profile_snapshot(
        &self,
        write: ProfileSnapshotWrite<'_>,
    ) -> StorageResult<(ProfileSnapshotCommit, RestoredTurnQueue)> {
        if !matches!(
            write.operation,
            ProfileSnapshotOperation::Initialize | ProfileSnapshotOperation::Rebase
        ) {
            return Err(conflict());
        }
        self.commit_profile_snapshot_with(write, |tx, commit| {
            if commit.replayed {
                if read(tx, None)?.as_ref() != Some(&commit.snapshot) {
                    return Err(conflict());
                }
                return read_restored_turn_queue(tx);
            }
            restore_turn_queue(tx)
        })
    }

    fn commit_profile_snapshot_with<T>(
        &self,
        write: ProfileSnapshotWrite<'_>,
        finish: impl FnOnce(&Transaction<'_>, &ProfileSnapshotCommit) -> StorageResult<T>,
    ) -> StorageResult<(ProfileSnapshotCommit, T)> {
        let prepared = Prepared::new(write)?;
        self.with_durable_transaction(|tx| {
            if let Some((id, admission)) = prepared.identity.find(tx)? {
                if admission != prepared.admission_digest {
                    return Err(StorageError::DuplicateIdempotency);
                }
                let snapshot = read(tx, Some(&id))?.ok_or_else(conflict)?;
                let commit = ProfileSnapshotCommit { snapshot, replayed: true };
                let additional = finish(tx, &commit)?;
                return Ok((commit, additional));
            }
            let current = read(tx, None)?;
            let previous = current.as_ref().map(|snapshot| snapshot.snapshot_id.as_str());
            let revision = current.as_ref().map_or(0, |snapshot| snapshot.revision);
            if revision != write.expected_revision {
                return Err(conflict());
            }
            match (write.operation, current.as_ref()) {
                (ProfileSnapshotOperation::Initialize, None) => {}
                (ProfileSnapshotOperation::Apply | ProfileSnapshotOperation::Rebase, Some(_)) => {}
                (ProfileSnapshotOperation::Rollback { snapshot_id }, Some(current)) => {
                    if current.previous_id.as_deref() != Some(snapshot_id) {
                        return Err(conflict());
                    }
                    let target = read(tx, Some(snapshot_id))?.ok_or_else(conflict)?;
                    if target.effective_json != prepared.effective_json || target.source_digest != write.source_digest {
                        return Err(conflict());
                    }
                }
                _ => return Err(conflict()),
            }
            if let Some(current) = current.as_ref() {
                prepared.verify_changes(&current.effective_json)?;
            }
            let revision = revision.checked_add(1).ok_or_else(conflict)?;
            let revision_i64 = i64::try_from(revision).map_err(|_| conflict())?;
            let id = snapshot_id(revision, &prepared.effective_json, write.source_digest);
            let created_at: String = tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| row.get(0))?;
            tx.execute(
                "INSERT INTO config_snapshots(snapshot_id,source_digest,schema_version,effective_config_json,created_by,created_at)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![id, write.source_digest, SCHEMA_VERSION.to_string(), prepared.effective_json, write.subject_id, created_at],
            )?;
            prepared.publish(tx, &id, revision_i64, previous, &created_at)?;
            let snapshot = read(tx, Some(&id))?.ok_or_else(conflict)?;
            let commit = ProfileSnapshotCommit { snapshot, replayed: false };
            let additional = finish(tx, &commit)?;
            Ok((commit, additional))
        })
    }
}

/// 创建 Session、接纳 Turn 时只取同一事务中可见的有效标识。
pub(crate) fn active_profile_id(tx: &Transaction<'_>) -> StorageResult<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT snapshot_id FROM service_profile_revisions ORDER BY revision DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

/// 复用调用方的读取视图，确保会话输入与固定 Profile 来自同一个持久版本。
pub(super) fn read_turn_profile(
    db: &Connection,
    turn_id: &str,
) -> StorageResult<Option<StoredProfileSnapshot>> {
    let id: String = db
        .query_row(
            "SELECT config_snapshot_id FROM turns WHERE turn_id=?1",
            [turn_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| StorageError::NotFound("turn".into()))?;
    if !id.starts_with("profile:") {
        return Ok(None);
    }
    let snapshot = read(db, Some(&id))?.ok_or_else(conflict)?;
    Ok(Some(snapshot))
}

fn read(db: &Connection, id: Option<&str>) -> StorageResult<Option<StoredProfileSnapshot>> {
    let snapshot = db
        .query_row(
            "SELECT r.revision, s.snapshot_id, r.previous_id, s.effective_config_json,
                s.source_digest, s.schema_version, s.created_at, p.snapshot_id
         FROM service_profile_revisions r
         LEFT JOIN config_snapshots s USING(snapshot_id)
         LEFT JOIN service_profile_revisions p ON p.revision=r.revision-1
         WHERE ?1 IS NULL OR r.snapshot_id=?1 ORDER BY r.revision DESC LIMIT 1",
            [id],
            |row| {
                Ok((
                    StoredProfileSnapshot {
                        revision: row.get(0)?,
                        snapshot_id: row.get(1)?,
                        previous_id: row.get(2)?,
                        effective_json: row.get(3)?,
                        source_digest: row.get(4)?,
                        schema_version: SCHEMA_VERSION,
                        created_at: row.get(6)?,
                    },
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            },
        )
        .optional()?;
    snapshot
        .map(|(snapshot, schema, prior)| {
            if schema != SCHEMA_VERSION.to_string()
                || snapshot.previous_id != prior
                || !is_file_digest(&snapshot.source_digest)
                || snapshot.effective_json.len() > MAX_PROFILE_BYTES
                || snapshot.snapshot_id
                    != snapshot_id(
                        snapshot.revision,
                        &snapshot.effective_json,
                        &snapshot.source_digest,
                    )
                || serde_json::from_str::<Profile>(&snapshot.effective_json).is_err()
            {
                return Err(conflict());
            }
            Ok(snapshot)
        })
        .transpose()
}

fn snapshot_id(revision: u64, effective_json: &str, source_digest: &str) -> String {
    let mut identity = Sha256::new();
    identity.update(source_digest);
    identity.update(effective_json);
    format!("profile:{revision}:{:x}", identity.finalize())
}

fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

fn conflict() -> StorageError {
    StorageError::Conflict("invalid or outdated service profile snapshot".into())
}
