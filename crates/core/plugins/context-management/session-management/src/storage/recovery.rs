//! 恢复扫描和队列接纳。

#![allow(clippy::too_many_arguments)]

use super::*;
use crate::storage::snapshots::{SnapshotSelection, select_snapshot_for_recovery};
use rusqlite::{OptionalExtension, params, types::ValueRef};
use sha2::{Digest, Sha256};

const EVENT_VERSION: i64 = 1;

impl SqliteStore {
    pub fn admit_queue_entry(
        &self,
        session_id: &str,
        queue_entry_id: &str,
        request_id: &str,
        idempotency_key: &str,
        input_reference: &str,
        admitted_at: &str,
    ) -> StorageResult<i64> {
        let guard = self.connection.lock().map_err(|_| StorageError::Poisoned)?;
        let transaction = guard.unchecked_transaction()?;
        if let Some(existing) = transaction.query_row(
            "SELECT queue_sequence, request_id, input_reference FROM queue_entries WHERE session_id = ?1 AND idempotency_key = ?2",
            params![session_id, idempotency_key],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        ).optional()? {
            if existing.1 == request_id && existing.2 == input_reference {
                return Ok(existing.0);
            }
            return Err(StorageError::Conflict(format!(
                "idempotency key {idempotency_key} was reused with a different request"
            )));
        }
        crate::storage::session_lifecycle::require_open_session(&transaction, session_id)?;
        let count: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM queue_entries WHERE session_id = ?1 AND state IN ('Admitted', 'Queued', 'Running')",
            params![session_id],
            |row| row.get(0),
        )?;
        if count >= self.queue_limit {
            return Err(StorageError::QueueFull);
        }
        let current: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(queue_sequence), 0) FROM queue_entries WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        let sequence = current + 1;
        transaction.execute(
            "INSERT INTO queue_entries(queue_entry_id, session_id, request_id, idempotency_key, queue_sequence, input_reference, state, admitted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'Queued', ?7)",
            params![queue_entry_id, session_id, request_id, idempotency_key, sequence, input_reference, admitted_at],
        )?;
        match transaction.commit() {
            Ok(()) => {
                super::events::settle_staged_facts(true);
                Ok(sequence)
            }
            Err(error) => {
                super::events::settle_staged_facts(false);
                Err(error.into())
            }
        }
    }

    pub fn scan_recovery(&self, expected_schema_version: &str) -> StorageResult<RecoveryReport> {
        self.with_read_transaction(|connection| {
            scan_connection(connection, expected_schema_version)
        })
    }

    pub fn validate_integrity(&self) -> StorageResult<()> {
        self.with_read_transaction(|connection| {
            let mut issues = Vec::new();
            validate_sqlite_integrity(connection, &mut issues)?;
            if let Some(issue) = issues.into_iter().next() {
                return Err(StorageError::Recovery(issue.detail));
            }
            Ok(())
        })
    }

    /// 验证 SQLite 页和索引结构。外键及业务数据仍由恢复扫描检查。
    pub fn validate_sqlite_structure(&self) -> StorageResult<()> {
        self.with_read_transaction(|connection| match sqlite_structure_issue(connection)? {
            Some(issue) => Err(StorageError::Recovery(issue)),
            None => Ok(()),
        })
    }
}

pub(super) fn scan_connection(
    connection: &Connection,
    expected_schema_version: &str,
) -> StorageResult<RecoveryReport> {
    let mut issues = Vec::new();
    validate_sqlite_integrity(connection, &mut issues)?;
    if let Some(issue) = crate::storage::session_recovery::check_recovery_consistency(connection)? {
        issues.push(issue);
    }

    let session_ids = {
        let mut statement =
            connection.prepare("SELECT session_id FROM sessions ORDER BY session_id")?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };

    let mut last_sequence_by_session = Vec::with_capacity(session_ids.len());
    let mut last_snapshot_by_session = Vec::new();
    for session_id in &session_ids {
        let before = issues.len();
        let last_sequence = validate_session_events(connection, session_id, &mut issues)?;
        let missing_anchor = issues[before..]
            .iter()
            .any(|issue| issue.code == "event_sequence_gap");
        let snapshot_limit = if missing_anchor {
            crate::storage::session_recovery::committed_watermark(connection, session_id)?
                .unwrap_or(last_sequence)
        } else {
            last_sequence
        };
        // 已知事件缺口只影响同位置的锚点，独立快照错误仍需推动整库维护。
        match select_snapshot_for_recovery(
            connection,
            session_id,
            expected_schema_version,
            snapshot_limit,
            missing_anchor,
        )? {
            SnapshotSelection::Selected(snapshot) => last_snapshot_by_session.push((
                session_id.clone(),
                RecoverySnapshotEvidence {
                    snapshot_id: snapshot.snapshot_id,
                    sequence: snapshot.last_sequence,
                },
            )),
            SnapshotSelection::Invalid(issue) => issues.push(issue),
            SnapshotSelection::Missing => {}
        }
        last_sequence_by_session.push((session_id.clone(), last_sequence));
    }

    let recoverable_turns = load_recoverable_turns(connection)?;
    let state = if issues.is_empty() {
        RecoveryState::Ready
    } else {
        RecoveryState::RecoveryError
    };

    Ok(RecoveryReport {
        state,
        sessions_checked: session_ids.len(),
        last_sequence_by_session,
        last_snapshot_by_session,
        recoverable_turns,
        issues,
    })
}

fn validate_sqlite_integrity(
    connection: &Connection,
    issues: &mut Vec<RecoveryIssue>,
) -> StorageResult<()> {
    if let Some(detail) = sqlite_structure_issue(connection)? {
        issues.push(RecoveryIssue {
            code: "sqlite_integrity_failed".to_owned(),
            session_id: None,
            sequence: None,
            detail,
        });
    }

    let mut statement = connection.prepare("PRAGMA foreign_key_check")?;
    let violations = statement
        .query_map([], |row| {
            let table: String = row.get(0)?;
            let row_id: i64 = row.get(1)?;
            let parent: String = row.get(2)?;
            Ok((table, row_id, parent))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (table, row_id, parent) in violations {
        issues.push(RecoveryIssue {
            code: "foreign_key_violation".to_owned(),
            session_id: None,
            sequence: None,
            detail: format!("table={table}, rowid={row_id}, parent={parent}"),
        });
    }
    Ok(())
}

fn sqlite_structure_issue(connection: &Connection) -> StorageResult<Option<String>> {
    let integrity: String = connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    Ok((integrity != "ok").then_some(integrity))
}

pub(super) fn validate_session_events(
    connection: &Connection,
    session_id: &str,
    issues: &mut Vec<RecoveryIssue>,
) -> StorageResult<i64> {
    let last = validate_event_range(connection, session_id, None, issues)?;
    if let Some(issue) = crate::storage::session_recovery::tail_issue(connection, session_id)? {
        issues.push(issue);
    }
    Ok(last)
}

pub(super) fn validate_event_range(
    connection: &Connection,
    session_id: &str,
    page: Option<(i64, i64)>,
    issues: &mut Vec<RecoveryIssue>,
) -> StorageResult<i64> {
    const COLUMNS: &str = "SELECT sequence,event_type,event_version,payload_digest,payload_json,
        payload_reference IS NOT NULL AND trim(payload_reference) <> '' FROM events WHERE session_id=?1";
    let sql = if page.is_some() {
        format!("{COLUMNS} AND sequence>?2 ORDER BY sequence LIMIT ?3")
    } else {
        format!("{COLUMNS} ORDER BY sequence")
    };
    let mut statement = connection.prepare(&sql)?;
    let mut rows = match page {
        Some((after, limit)) => statement.query(params![session_id, after, limit])?,
        None => statement.query(params![session_id])?,
    };

    let mut last = page.map_or(0, |(after, _)| after);
    let mut expected = last.saturating_add(1);
    while let Some(row) = rows.next()? {
        let Some(sequence) = row
            .get_ref(0)?
            .as_i64()
            .ok()
            .filter(|sequence| *sequence > 0)
        else {
            issues.push(RecoveryIssue {
                code: "event_sequence_gap".into(),
                session_id: Some(session_id.into()),
                sequence: Some(expected),
                detail: "event sequence must be a positive integer".into(),
            });
            continue;
        };
        let event_type = row.get_ref(1)?.as_str().ok();
        let version = row.get_ref(2)?.as_i64().ok();
        let digest = row.get_ref(3)?.as_str().ok();
        let mut issue = |code: &str, detail: String| {
            issues.push(RecoveryIssue {
                code: code.to_owned(),
                session_id: Some(session_id.to_owned()),
                sequence: Some(sequence),
                detail,
            })
        };
        if sequence != expected {
            issue(
                "event_sequence_gap",
                format!("expected sequence {expected}, found {sequence}"),
            );
        }
        if version != Some(EVENT_VERSION) {
            let detail = version.map_or_else(
                || "event version is not an integer".to_owned(),
                |version| format!("unsupported event version {version}"),
            );
            issue("event_version_incompatible", detail);
        }
        match (event_type, digest) {
            (Some(event_type), Some(digest))
                if !event_type.trim().is_empty() && !digest.trim().is_empty() =>
            {
                if payload_digest_mismatch(digest, row.get_ref(4)?, row.get(5)?) {
                    issue(
                        "event_payload_digest_mismatch",
                        "inline event payload SHA-256 does not match".to_owned(),
                    );
                }
            }
            _ => issue(
                "event_payload_invalid",
                "event type and payload digest must be nonempty text".to_owned(),
            ),
        }
        expected = sequence.saturating_add(1);
        last = sequence;
    }
    Ok(last)
}

fn payload_digest_mismatch(digest: &str, inline: ValueRef<'_>, has_reference: bool) -> bool {
    // 外置载荷及旧占位摘要没有可在 SQLite 中验证的原文字节。
    if has_reference && matches!(inline, ValueRef::Null) {
        return false;
    }
    let expected = match digest.strip_prefix("sha256:") {
        Some(tagged) => tagged,
        None if digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) => digest,
        None => return false,
    };
    // 摘要覆盖写入时的 UTF-8 原始字节，避免 JSON 重新序列化改变空白和顺序。
    let bytes = match inline {
        ValueRef::Null => b"".as_slice(),
        ValueRef::Text(bytes) => bytes,
        _ => return true,
    };
    !format!("{:x}", Sha256::digest(bytes)).eq_ignore_ascii_case(expected)
}

fn load_recoverable_turns(connection: &Connection) -> StorageResult<Vec<RecoverableTurn>> {
    let mut statement = connection.prepare(
        "SELECT turn_id, session_id, state, state_version, active_invocation_id
         FROM turns WHERE state IN ('Running', 'WaitingApproval', 'Committing',
                                    'Recovering', 'Reconcile', 'Suspended')
         ORDER BY created_at, turn_id",
    )?;
    let turns = statement
        .query_map([], |row| {
            Ok(RecoverableTurn {
                turn_id: row.get(0)?,
                session_id: row.get(1)?,
                state: row.get(2)?,
                state_version: row.get(3)?,
                active_invocation_id: row.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(turns)
}
