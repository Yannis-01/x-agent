//! Session 快照捕获、阈值判定和读写。

use crate::storage::{RecoveryIssue, SnapshotRecord, SqliteStore, StorageError, StorageResult};
pub use context_management_contracts::SnapshotTrigger;
use context_management_contracts::{
    SessionProjection, SessionProjectionError, SessionProjectionReader, SessionProjectionSnapshot,
    SnapshotCapture, SnapshotCaptureError, SnapshotCaptureReceipt, SnapshotCaptureRequest,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use sha2::{Digest, Sha256};
use std::borrow::Cow;

#[derive(Clone, Copy)]
pub(super) struct SnapshotThresholds {
    events: i64,
    bytes: i64,
}

impl Default for SnapshotThresholds {
    fn default() -> Self {
        Self {
            events: 100,
            bytes: 10_485_760,
        }
    }
}
const SNAPSHOT_FORMAT: &str = "codeagent.sqlite.session.v1";
const SNAPSHOT_DIGEST_PREFIX: &str = "codeagent.sqlite.session.v1:sha256:";

const INSERT_SNAPSHOT: &str = "INSERT INTO snapshots(snapshot_id, session_id, last_sequence,
    snapshot_json, snapshot_digest, schema_version, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

pub(super) mod pending;

impl SnapshotCapture for SqliteStore {
    fn capture(
        &self,
        request: SnapshotCaptureRequest<'_>,
    ) -> Result<Option<SnapshotCaptureReceipt>, SnapshotCaptureError> {
        // 公共端口只能请求捕获。SQLite 自行读取游标、计算摘要并写入事务。
        self.capture_snapshot(
            request.session_id,
            request.snapshot_id,
            request.schema_version,
            request.trigger,
            request.created_at,
        )
        .map(|saved| {
            saved.map(|saved| SnapshotCaptureReceipt {
                snapshot_id: saved.snapshot_id,
                last_sequence: saved.last_sequence,
                schema_version: saved.schema_version,
            })
        })
        .map_err(capture_error)
    }

    fn pending_sessions(&self, after: &str) -> Result<Vec<String>, SnapshotCaptureError> {
        self.pending_snapshot_sessions(after).map_err(capture_error)
    }

    fn check_pending(
        &self,
        session_id: &str,
        schema_version: &str,
    ) -> Result<bool, SnapshotCaptureError> {
        self.check_pending_snapshot(session_id, schema_version)
            .map_err(capture_error)
    }
}

fn capture_error(error: StorageError) -> SnapshotCaptureError {
    match error {
        StorageError::NotFound(_) => SnapshotCaptureError::SessionNotFound,
        StorageError::Recovery(_) | StorageError::SessionRecoveryRequired => {
            SnapshotCaptureError::UnverifiedHistory
        }
        StorageError::WriteContention | StorageError::ReadTimeout => SnapshotCaptureError::Busy,
        StorageError::Sqlite(rusqlite::Error::SqliteFailure(failure, _))
            if matches!(
                failure.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) =>
        {
            SnapshotCaptureError::Busy
        }
        _ => SnapshotCaptureError::Unavailable,
    }
}

impl SessionProjectionReader for SqliteStore {
    fn session_visible(
        &self,
        session_id: &str,
        owner: Option<&str>,
    ) -> Result<bool, SessionProjectionError> {
        match owner {
            Some(owner) => self.owns_session(owner, session_id),
            None => self.session_exists(session_id),
        }
        .map_err(|_| SessionProjectionError)
    }

    fn turn_owned(&self, turn_id: &str, owner: &str) -> Result<bool, SessionProjectionError> {
        self.owns_turn(owner, turn_id)
            .map_err(|_| SessionProjectionError)
    }

    fn read_session_projection(
        &self,
        session_id: &str,
        owner: Option<&str>,
        schema_version: &str,
    ) -> Result<Option<SessionProjection>, SessionProjectionError> {
        Ok(self
            .read_scoped_snapshot(session_id, owner, schema_version)
            .map_err(|_| SessionProjectionError)?
            .map(
                |ScopedSessionSnapshot {
                     session_id,
                     owner_id,
                     read,
                 }| SessionProjection {
                    session_id,
                    owner_id,
                    state: read.state,
                    state_version: read.state_version,
                    retention_until: read.retention_until,
                    snapshot: read.snapshot.map(|snapshot| SessionProjectionSnapshot {
                        snapshot_id: snapshot.snapshot_id,
                        session_id: snapshot.session_id,
                        last_sequence: snapshot.last_sequence,
                        snapshot_json: snapshot.snapshot_json,
                        schema_version: snapshot.schema_version,
                    }),
                    branch_catalog: read.branch_catalog,
                    recovery: read.recovery,
                },
            ))
    }
}

impl SqliteStore {
    /// 当前会话状态与已验证快照共用同一读事务，游标仍指向快照覆盖的位置。
    pub fn read_session_snapshot(
        &self,
        session_id: &str,
        owner: Option<&str>,
        expected_schema_version: &str,
    ) -> StorageResult<Option<SessionSnapshotRead>> {
        self.read_scoped_snapshot(session_id, owner, expected_schema_version)
            .map(|result| result.map(|scoped| scoped.read))
    }

    fn read_scoped_snapshot(
        &self,
        session_id: &str,
        owner: Option<&str>,
        expected_schema_version: &str,
    ) -> StorageResult<Option<ScopedSessionSnapshot>> {
        self.with_read_transaction(|transaction| {
            let metadata = transaction
                .query_row(
                    "SELECT s.session_id, w.owner_id, s.state, s.state_version, s.retention_until
                     FROM sessions s
                     JOIN workspaces w USING(workspace_id)
                     WHERE s.session_id = ?1 AND (?2 IS NULL OR w.owner_id = ?2)",
                    params![session_id, owner],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get::<_, String>(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()?;
            let Some((stored_session, owner_id, state, state_version, retention_until)) = metadata
            else {
                return Ok(None);
            };
            let recovery =
                crate::storage::session_recovery::read_session_recovery(transaction, session_id)?;
            let verified = !matches!(state.as_str(), "RecoveryError" | "Recovering");
            // 隔离时只投影会话状态，避免把坏流水派生的游标和分支交给消费端。
            let (snapshot, branch_catalog) = if verified {
                (
                    read_compatible_snapshot(transaction, session_id, expected_schema_version)?,
                    Some(crate::storage::branch_fork::catalog(
                        transaction,
                        session_id,
                    )?),
                )
            } else {
                (None, None)
            };
            Ok(Some(ScopedSessionSnapshot {
                session_id: stored_session,
                owner_id,
                read: SessionSnapshotRead {
                    state,
                    state_version,
                    retention_until,
                    snapshot,
                    branch_catalog,
                    recovery,
                },
            }))
        })
    }
    /// 在服务装配时应用 Profile 阈值，克隆的存储句柄沿用同一策略。
    pub fn with_snapshot_thresholds(mut self, events: u64, bytes: u64) -> StorageResult<Self> {
        let positive = |value: u64| {
            i64::try_from(value)
                .ok()
                .filter(|value| *value > 0)
                .ok_or_else(|| {
                    StorageError::Conflict(
                        "snapshot threshold must be a positive SQLite integer".into(),
                    )
                })
        };
        self.snapshot_thresholds = SnapshotThresholds {
            events: positive(events)?,
            bytes: positive(bytes)?,
        };
        Ok(self)
    }

    /// 基于已提交的 Session 视图生成快照。调用方在领域事实提交后触发阈值检查，
    /// 并独立处理快照失败。相同持久序号只保留一份快照。
    /// 阈值计算使用 SQLite 中的 UTF-8 payload 字节，实时信号和外部文件不在此处读取。
    pub fn capture_snapshot(
        &self,
        session_id: &str,
        snapshot_id: &str,
        schema_version: &str,
        trigger: SnapshotTrigger,
        created_at: &str,
    ) -> StorageResult<Option<SnapshotRecord>> {
        self.with_transaction(|transaction| {
            self.capture_snapshot_in(
                transaction,
                session_id,
                Some(snapshot_id),
                schema_version,
                trigger,
                created_at,
            )
        })
    }

    fn capture_snapshot_in(
        &self,
        transaction: &Transaction<'_>,
        session_id: &str,
        snapshot_id: Option<&str>,
        schema_version: &str,
        trigger: SnapshotTrigger,
        created_at: &str,
    ) -> StorageResult<Option<SnapshotRecord>> {
        if crate::storage::session_recovery::read_session_recovery(transaction, session_id)?
            .is_some_and(|record| record.is_isolated())
        {
            // 保留待检查记录，恢复验证成功后再用修复后的事实生成快照。
            return Ok(None);
        }
        let previous = transaction
            .query_row(
                "SELECT (SELECT MAX(last_sequence) FROM snapshots WHERE session_id = ?1)
                     FROM sessions WHERE session_id = ?1",
                params![session_id],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()?
            .ok_or_else(|| StorageError::NotFound(session_id.to_owned()))?;
        let baseline = previous.unwrap_or(0);
        let (sequence, event_count, payload_bytes): (i64, i64, i64) = transaction.query_row(
            "SELECT COALESCE((SELECT MAX(sequence) FROM events WHERE session_id = ?1), 0),
                        COUNT(*),
                        COALESCE(SUM(length(CAST(payload_json AS BLOB))), 0)
                 FROM events WHERE session_id = ?1 AND sequence > ?2",
            params![session_id, baseline],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if !(0..=sequence).contains(&baseline) {
            return Err(StorageError::Recovery(format!(
                "session {session_id} snapshot cursor {baseline} is outside 0..={sequence}"
            )));
        }
        if sequence.checked_sub(baseline) != Some(event_count) {
            return Err(StorageError::Recovery(format!(
                "session {session_id} contains a gap after sequence {baseline}"
            )));
        }
        // 事务内已经检查当前事件头。人工修复可能缩短历史，因此待检查序号不能作为清理条件。
        transaction.execute(
            "DELETE FROM snapshot_pending_sessions WHERE session_id = ?1",
            [session_id],
        )?;
        if previous == Some(sequence)
            || (trigger == SnapshotTrigger::Threshold
                && event_count < self.snapshot_thresholds.events
                && payload_bytes < self.snapshot_thresholds.bytes)
        {
            return Ok(None);
        }

        // 投影数据、快照序号与写入共享一个事务，避免快照内容和续订位置错位。
        let snapshot_json: String = transaction.query_row(
            SNAPSHOT_PROJECTION,
            params![session_id, sequence, schema_version, SNAPSHOT_FORMAT],
            |row| row.get(0),
        )?;
        let snapshot_digest = generated_digest(&snapshot_json);
        let snapshot_id = snapshot_id
            .map(Cow::Borrowed)
            .unwrap_or_else(|| Cow::Owned(format!("threshold:{session_id}:{sequence}")));
        transaction.execute(
            INSERT_SNAPSHOT,
            params![
                snapshot_id.as_ref(),
                session_id,
                sequence,
                snapshot_json,
                snapshot_digest,
                schema_version,
                created_at
            ],
        )?;
        Ok(Some(SnapshotRecord {
            snapshot_id: snapshot_id.into_owned(),
            session_id: session_id.to_owned(),
            last_sequence: sequence,
            snapshot_json,
            snapshot_digest,
            schema_version: schema_version.to_owned(),
            created_at: created_at.to_owned(),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_snapshot(
        &self,
        snapshot_id: &str,
        session_id: &str,
        last_sequence: i64,
        snapshot_json: &str,
        snapshot_digest: &str,
        schema_version: &str,
        created_at: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|connection| {
            connection.execute(
                INSERT_SNAPSHOT,
                params![
                    snapshot_id,
                    session_id,
                    last_sequence,
                    snapshot_json,
                    snapshot_digest,
                    schema_version,
                    created_at
                ],
            )?;
            Ok(())
        })
    }

    /// 读取原始最新快照，供诊断和兼容已有调用使用。
    pub fn latest_snapshot(&self, session_id: &str) -> StorageResult<Option<SnapshotRecord>> {
        self.with_read_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT snapshot_id, session_id, last_sequence, snapshot_json,
                            snapshot_digest, schema_version, created_at
                     FROM snapshots WHERE session_id = ?1
                     ORDER BY last_sequence DESC LIMIT 1",
                    params![session_id],
                    read_snapshot,
                )
                .optional()?)
        })
    }

    /// 按序号从新到旧选择与指定 Schema 兼容的完整快照。
    /// 没有快照时返回 `None`，存在快照但均校验失败时返回恢复错误。
    pub fn latest_compatible_snapshot(
        &self,
        session_id: &str,
        expected_schema_version: &str,
    ) -> StorageResult<Option<SnapshotRecord>> {
        self.with_read_transaction(|transaction| {
            read_compatible_snapshot(transaction, session_id, expected_schema_version)
        })
    }
}

pub struct SessionSnapshotRead {
    pub state: String,
    pub state_version: i64,
    pub retention_until: String,
    pub snapshot: Option<SnapshotRecord>,
    pub branch_catalog: Option<crate::storage::SessionBranchCatalog>,
    pub recovery: Option<crate::storage::SessionRecovery>,
}

struct ScopedSessionSnapshot {
    session_id: String,
    owner_id: String,
    read: SessionSnapshotRead,
}

fn read_compatible_snapshot(
    connection: &Connection,
    session_id: &str,
    expected_schema_version: &str,
) -> StorageResult<Option<SnapshotRecord>> {
    let head = connection.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE session_id = ?1",
        params![session_id],
        |row| row.get(0),
    )?;
    match select_snapshot(connection, session_id, expected_schema_version, head)? {
        SnapshotSelection::Missing => Ok(None),
        SnapshotSelection::Selected(record) => Ok(Some(record)),
        SnapshotSelection::Invalid(issue) => Err(StorageError::Recovery(issue.detail)),
    }
}

pub(super) enum SnapshotSelection {
    Missing,
    Selected(SnapshotRecord),
    Invalid(RecoveryIssue),
}

pub(super) fn select_snapshot(
    connection: &Connection,
    session_id: &str,
    expected_schema_version: &str,
    last_event_sequence: i64,
) -> StorageResult<SnapshotSelection> {
    select_snapshot_for_recovery(
        connection,
        session_id,
        expected_schema_version,
        last_event_sequence,
        false,
    )
}

/// 启动确认日志缺口时允许对应锚点事件缺席，快照正文、摘要和其它元数据仍需匹配。
pub(super) fn select_snapshot_for_recovery(
    connection: &Connection,
    session_id: &str,
    expected_schema_version: &str,
    last_event_sequence: i64,
    allow_missing_anchor: bool,
) -> StorageResult<SnapshotSelection> {
    let mut statement = connection.prepare(
        "SELECT snapshot_id, snapshots.session_id, last_sequence, snapshot_json,
                snapshot_digest, schema_version, created_at,
                CASE WHEN json_valid(snapshot_json)
                     THEN json_extract(snapshot_json, '$.snapshot_format') IS ?2
                     ELSE FALSE END AS generated_format,
                CASE WHEN json_valid(snapshot_json)
                     THEN json_extract(snapshot_json, '$.session.session_id') IS snapshots.session_id
                          AND json_extract(snapshot_json, '$.last_sequence') IS last_sequence
                          AND json_extract(snapshot_json, '$.schema_version') IS schema_version
                          AND CASE WHEN anchor.event_id IS NOT NULL
                                  THEN json_extract(snapshot_json, '$.last_event_id') IS anchor.event_id
                                   WHEN last_sequence = 0
                                  THEN json_extract(snapshot_json, '$.last_event_id') IS NULL
                                   ELSE ?3
                                    AND json_type(snapshot_json, '$.last_event_id') IS 'text'
                                    AND trim(json_extract(snapshot_json, '$.last_event_id')) <> ''
                              END
                     ELSE FALSE END AS metadata_matches
         FROM snapshots LEFT JOIN events anchor
              ON anchor.session_id=snapshots.session_id AND anchor.sequence=last_sequence
         WHERE snapshots.session_id = ?1 ORDER BY last_sequence DESC",
    )?;
    let mut rows = statement.query(params![session_id, SNAPSHOT_FORMAT, allow_missing_anchor])?;
    let mut newest_issue = None;
    while let Some(row) = rows.next()? {
        let snapshot = read_snapshot(row)?;
        let generated_format = row.get::<_, bool>(7)?;
        let metadata_matches = row.get::<_, bool>(8)?;
        let problem = snapshot_problem(
            &snapshot,
            generated_format,
            metadata_matches,
            expected_schema_version,
            last_event_sequence,
        );
        match problem {
            None => return Ok(SnapshotSelection::Selected(snapshot)),
            Some((code, detail)) => {
                newest_issue.get_or_insert_with(|| RecoveryIssue {
                    code: code.to_owned(),
                    session_id: Some(snapshot.session_id),
                    sequence: Some(snapshot.last_sequence),
                    detail,
                });
            }
        }
    }
    Ok(newest_issue.map_or(SnapshotSelection::Missing, SnapshotSelection::Invalid))
}

fn read_snapshot(row: &Row<'_>) -> rusqlite::Result<SnapshotRecord> {
    Ok(SnapshotRecord {
        snapshot_id: row.get(0)?,
        session_id: row.get(1)?,
        last_sequence: row.get(2)?,
        snapshot_json: row.get(3)?,
        snapshot_digest: row.get(4)?,
        schema_version: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn snapshot_problem(
    snapshot: &SnapshotRecord,
    generated_format: bool,
    metadata_matches: bool,
    expected_schema_version: &str,
    last_event_sequence: i64,
) -> Option<(&'static str, String)> {
    if !(0..=last_event_sequence).contains(&snapshot.last_sequence)
        || snapshot.snapshot_json.trim().is_empty()
        || snapshot.snapshot_digest.trim().is_empty()
    {
        return Some((
            "snapshot_invalid",
            format!(
                "snapshot cursor is outside 0..={last_event_sequence} or the payload/digest is empty"
            ),
        ));
    }
    if snapshot.schema_version != expected_schema_version {
        return Some((
            "snapshot_schema_incompatible",
            format!(
                "expected schema {expected_schema_version}, found {}",
                snapshot.schema_version
            ),
        ));
    }

    // 旧调用可保存自定义非空摘要。生成快照以两处标记区分，任一侧损坏仍会触发校验。
    if generated_format || snapshot.snapshot_digest.starts_with(SNAPSHOT_DIGEST_PREFIX) {
        if snapshot.snapshot_digest != generated_digest(&snapshot.snapshot_json) {
            return Some((
                "snapshot_digest_mismatch",
                "snapshot SHA-256 does not match the stored payload".to_owned(),
            ));
        }
        if !generated_format || !metadata_matches {
            return Some((
                "snapshot_invalid",
                "generated snapshot metadata does not match the stored row".to_owned(),
            ));
        }
    }
    None
}

fn generated_digest(payload: &str) -> String {
    format!(
        "{SNAPSHOT_DIGEST_PREFIX}{:x}",
        Sha256::digest(payload.as_bytes())
    )
}

// 只投影消息和凭据之外的恢复信息。子查询显式排序，使相同视图产生相同摘要。
pub(super) const SNAPSHOT_PROJECTION: &str = "
SELECT json_object(
    'snapshot_format', ?4,
    'schema_version', ?3,
    'last_sequence', ?2,
    'last_event_id', (SELECT event_id FROM events WHERE session_id = ?1 AND sequence = ?2),
    'session', json_object(
        'session_id', session_id, 'workspace_id', workspace_id, 'state', state,
        'state_version', state_version, 'config_snapshot_id', config_snapshot_id,
        'retention_until', retention_until, 'created_at', created_at,
        'updated_at', updated_at, 'archived_at', archived_at
    ),
    'branches', (
        SELECT json_group_array(json_object(
            'branch_id', branch_id, 'parent_branch_id', parent_branch_id,
            'fork_event_id', fork_event_id, 'config_snapshot_id', config_snapshot_id,
            'plugin_versions', json(plugin_versions_json), 'created_at', created_at
        )) FROM (SELECT * FROM session_branches WHERE session_id = ?1 ORDER BY created_at, branch_id)
    ),
    'messages', (
        SELECT json_group_array(json_object(
            'message_id', message_id, 'branch_id', branch_id, 'turn_id', turn_id,
            'role', role, 'content_reference', content_reference,
            'content_digest', content_digest, 'created_at', created_at
        )) FROM (SELECT * FROM messages WHERE session_id = ?1 ORDER BY created_at, message_id)
    ),
    'active_turns', (
        SELECT json_group_array(json_object(
            'turn_id', turn_id, 'branch_id', branch_id, 'state', state,
            'state_version', state_version, 'input_message_id', input_message_id,
            'config_snapshot_id', config_snapshot_id, 'plugin_versions', json(plugin_versions_json),
            'active_invocation_id', active_invocation_id, 'checkpoint_id', checkpoint_id,
            'created_at', created_at, 'updated_at', updated_at
        )) FROM (
            SELECT * FROM turns WHERE session_id = ?1 AND state NOT IN ('Completed', 'Failed', 'Cancelled')
            ORDER BY created_at, turn_id
        )
    )
) FROM sessions WHERE session_id = ?1";
