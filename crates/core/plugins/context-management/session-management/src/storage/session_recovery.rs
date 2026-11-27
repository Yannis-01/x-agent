//! Session 事件完整性隔离与幂等修复。恢复标记独立于可能损坏的事件日志。

use crate::storage::{
    RecoveryIssue, RecoveryReport, RecoveryState, SessionRecovery, SqliteStore, StorageError,
    StorageResult, VerifiedEventPage,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

#[cfg(test)]
#[path = "../../tests/unit/storage/session_recovery/tests.rs"]
mod tests;

impl SqliteStore {
    pub fn session_recovery(&self, session_id: &str) -> StorageResult<Option<SessionRecovery>> {
        self.with_read_connection(|db| read_session_recovery(db, session_id))
    }

    pub fn read_verified_events(
        &self,
        session_id: &str,
        after: i64,
        limit: i64,
    ) -> StorageResult<VerifiedEventPage> {
        self.with_read_transaction(|db| {
            if let Some(record) =
                read_session_recovery(db, session_id)?.filter(SessionRecovery::is_isolated)
            {
                return Ok(VerifiedEventPage::Blocked(record));
            }
            if let Some(issue) = tail_issue(db, session_id)? {
                return Ok(VerifiedEventPage::Invalid(issue));
            }
            let mut issues = Vec::new();
            crate::storage::recovery::validate_event_range(
                db,
                session_id,
                Some((after, limit)),
                &mut issues,
            )?;
            if let Some(issue) = issues.into_iter().next() {
                return Ok(VerifiedEventPage::Invalid(issue));
            }
            Ok(VerifiedEventPage::Page(
                crate::storage::events::read_event_page(db, session_id, after, limit)?,
            ))
        })
    }

    /// 锁住写边界后复验观察到的故障。有效修复与陈旧证据之间不会产生误隔离。
    pub fn quarantine_session(
        &self,
        issue: &RecoveryIssue,
    ) -> StorageResult<Option<SessionRecovery>> {
        let Some(session) = &issue.session_id else {
            return Ok(None);
        };
        if !isolateable(issue) {
            return Ok(None);
        }
        self.with_immediate_write_transaction(|db| {
            if let Some(record) =
                read_session_recovery(db, session)?.filter(SessionRecovery::is_isolated)
            {
                return Ok(Some(record));
            }
            let mut observed = Vec::new();
            crate::storage::recovery::validate_session_events(db, session, &mut observed)?;
            let Some(current) = observed.iter().find(|observed| {
                observed.code == issue.code && observed.sequence == issue.sequence
            }) else {
                return Ok(None);
            };
            quarantine(db, session, current).map(Some)
        })
    }

    /// 启动阶段只隔离单个日志损坏的 Session。结构和其他恢复错误仍交给整库维护流程。
    pub fn synchronize_session_recovery(&self, schema: &str) -> StorageResult<RecoveryReport> {
        self.with_immediate_write_transaction(|db| {
            let mut report = crate::storage::recovery::scan_connection(db, schema)?;
            if report.issues.iter().any(|issue| !isolateable(issue)) {
                return Ok(report);
            }
            for issue in &report.issues {
                let session = issue
                    .session_id
                    .as_deref()
                    .expect("local recovery issue has Session");
                quarantine(db, session, issue)?;
            }
            report.state = RecoveryState::Ready;
            Ok(report)
        })
    }

    /// Recovering 先独立提交。中断后使用同一预期修订可以继续和重放结果。
    pub fn repair_session_recovery(
        &self,
        session: &str,
        expected_revision: i64,
        schema: &str,
    ) -> StorageResult<SessionRecovery> {
        let begin = self.with_immediate_write_transaction(|db| {
            let (record, prior_state, existing_repair) = recovery_row(db, session)?
                .ok_or_else(|| StorageError::NotFound("Session recovery record".into()))?;
            if existing_repair == Some(expected_revision) {
                return Ok(record);
            }
            if record.state != "RecoveryError" || record.revision != expected_revision {
                return Err(StorageError::TurnConflict);
            }
            change_state(
                db,
                &record,
                "Recovering",
                "Recovering",
                &prior_state,
                Some(expected_revision),
                "session.recovery.begin",
            )
        })?;
        let record = if begin.state == "Recovering" {
            self.with_immediate_write_transaction(|db| {
                finish_repair(db, session, expected_revision, schema)
            })?
        } else {
            begin
        };
        if record.state == "RecoveryError" {
            return Err(StorageError::Recovery(record.issue_code));
        }
        Ok(record)
    }
}

pub(super) fn isolateable(issue: &RecoveryIssue) -> bool {
    issue.session_id.is_some()
        && matches!(
            issue.code.as_str(),
            "event_sequence_gap"
                | "event_version_incompatible"
                | "event_payload_invalid"
                | "event_payload_digest_mismatch"
        )
}

pub(super) fn read_session_recovery(
    db: &Connection,
    session: &str,
) -> StorageResult<Option<SessionRecovery>> {
    if !recovery_schema(db)? {
        return Ok(None);
    }
    Ok(recovery_row(db, session)?.map(|(record, _, _)| record))
}

/// 隔离记录与 Session 生命周期在同一事务提交，分离说明持久控制状态已损坏。
pub(super) fn check_recovery_consistency(db: &Connection) -> StorageResult<Option<RecoveryIssue>> {
    if !recovery_schema(db)? {
        return Ok(None);
    }
    let session: Option<String> = db
        .query_row(
            "SELECT s.session_id FROM sessions s LEFT JOIN session_recovery r USING(session_id)
         WHERE CASE WHEN s.state IN ('RecoveryError', 'Recovering')
                    THEN r.state IS NOT s.state
                    ELSE r.state IN ('RecoveryError', 'Recovering') END
         ORDER BY s.session_id LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(session.map(|session| RecoveryIssue {
        code: "session_recovery_state_mismatch".into(),
        session_id: Some(session),
        sequence: None,
        detail: "Session lifecycle and persisted recovery record disagree".into(),
    }))
}

fn recovery_schema(db: &Connection) -> StorageResult<bool> {
    let count: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_schema
         WHERE (type='table' AND name IN ('session_event_heads','session_recovery'))
            OR (type='trigger' AND name='track_committed_session_event' AND tbl_name='events')",
        [],
        |row| row.get(0),
    )?;
    if count == 3 {
        return Ok(true);
    }
    let has_history: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='_sqlx_migrations')",
        [],
        |row| row.get(0),
    )?;
    if count != 0
        || (has_history
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version=27 AND success)",
                [],
                |row| row.get(0),
            )?)
    {
        return Err(StorageError::Recovery(
            "Session recovery schema is missing".into(),
        ));
    }
    // 迁移前的已验证只读备份没有独立高水，只能校验镜像中保留的事件。
    Ok(false)
}

pub(super) fn committed_watermark(db: &Connection, session: &str) -> StorageResult<Option<i64>> {
    if !recovery_schema(db)? {
        return Ok(None);
    }
    Ok(Some(db.query_row("SELECT COALESCE((SELECT committed_sequence FROM session_event_heads WHERE session_id=?1),0)", [session], |row| row.get(0))?))
}

pub(super) fn tail_issue(db: &Connection, session: &str) -> StorageResult<Option<RecoveryIssue>> {
    let Some(committed) = committed_watermark(db, session)? else {
        return Ok(None);
    };
    let actual: i64 = db.query_row("SELECT COALESCE(MAX(sequence),0) FROM events WHERE session_id=?1 AND typeof(sequence)='integer' AND sequence>0", [session], |row| row.get(0))?;
    Ok((committed != actual).then(|| RecoveryIssue {
        code: "event_sequence_gap".into(),
        session_id: Some(session.into()),
        sequence: actual.min(committed).checked_add(1),
        detail: format!("committed event high-water {committed}, physical tail {actual}"),
    }))
}

pub(super) fn require_session_writable(db: &Connection, session: &str) -> StorageResult<()> {
    let state: Option<String> = db
        .query_row(
            "SELECT state FROM sessions WHERE session_id=?1",
            [session],
            |row| row.get(0),
        )
        .optional()?;
    match state.as_deref() {
        Some("RecoveryError" | "Recovering") => Err(StorageError::SessionRecoveryRequired),
        _ => Ok(()),
    }
}

fn recovery_row(
    db: &Connection,
    session: &str,
) -> StorageResult<Option<(SessionRecovery, String, Option<i64>)>> {
    Ok(db.query_row("SELECT state,revision,issue_code,sequence,prior_state,repair_from_revision FROM session_recovery WHERE session_id=?1", [session], |row| {
        Ok((SessionRecovery { session_id:session.into(), state:row.get(0)?, revision:row.get(1)?, issue_code:row.get(2)?, sequence:row.get(3)? }, row.get(4)?, row.get(5)?))
    }).optional()?)
}

fn quarantine(
    db: &Transaction<'_>,
    session: &str,
    issue: &RecoveryIssue,
) -> StorageResult<SessionRecovery> {
    let existing = recovery_row(db, session)?;
    if let Some((record, _, _)) = &existing
        && record.is_isolated()
    {
        return Ok(record.clone());
    }
    let prior_state: String = db.query_row(
        "SELECT state FROM sessions WHERE session_id=?1",
        [session],
        |row| row.get(0),
    )?;
    let record = SessionRecovery {
        session_id: session.into(),
        state: prior_state.clone(),
        revision: existing.map_or(0, |(record, _, _)| record.revision),
        issue_code: issue.code.clone(),
        sequence: issue.sequence,
    };
    change_state(
        db,
        &record,
        "RecoveryError",
        "RecoveryError",
        &prior_state,
        None,
        "session.recovery.quarantine",
    )
}

fn finish_repair(
    db: &Transaction<'_>,
    session: &str,
    expected_revision: i64,
    schema: &str,
) -> StorageResult<SessionRecovery> {
    let (mut record, prior_state, repair_from) = recovery_row(db, session)?
        .ok_or_else(|| StorageError::NotFound("Session recovery record".into()))?;
    if repair_from != Some(expected_revision) {
        return Err(StorageError::TurnConflict);
    }
    if record.state != "Recovering" {
        return Ok(record);
    }
    let mut issues = Vec::new();
    let head = crate::storage::recovery::validate_session_events(db, session, &mut issues)?;
    if let crate::storage::snapshots::SnapshotSelection::Invalid(issue) =
        crate::storage::snapshots::select_snapshot(db, session, schema, head)?
    {
        issues.push(issue);
    }
    if issues.is_empty() {
        match crate::storage::turn_restore::validate_repaired_session_queue(
            db,
            session,
            &prior_state,
        ) {
            Ok(()) => {}
            Err(StorageError::Recovery(detail)) => issues.push(RecoveryIssue {
                code: "turn_queue_invalid".into(),
                session_id: Some(session.into()),
                sequence: None,
                detail,
            }),
            Err(error) => return Err(error),
        }
    }
    if let Some(issue) = issues.into_iter().next() {
        record.issue_code = issue.code;
        record.sequence = issue.sequence;
        return change_state(
            db,
            &record,
            "RecoveryError",
            "RecoveryError",
            &prior_state,
            repair_from,
            "session.recovery.rejected",
        );
    }
    let complete = change_state(
        db,
        &record,
        "Active",
        &prior_state,
        &prior_state,
        repair_from,
        "session.recovery.complete",
    )?;
    let payload = serde_json::json!({"state": prior_state, "recovery_revision": complete.revision})
        .to_string();
    let event_id = format!("{session}:recovery:{}", complete.revision);
    let now = now(db)?;
    crate::storage::events::append_event_to(
        db,
        &event_id,
        session,
        None,
        "SessionRecoveryCompleted",
        1,
        Some(&payload),
        &format!("{:x}", Sha256::digest(payload.as_bytes())),
        None,
        &now,
    )?;
    Ok(complete)
}

fn change_state(
    db: &Transaction<'_>,
    current: &SessionRecovery,
    state: &str,
    session_state: &str,
    prior_state: &str,
    repair_from: Option<i64>,
    action: &str,
) -> StorageResult<SessionRecovery> {
    let revision = current
        .revision
        .checked_add(1)
        .ok_or(StorageError::TurnConflict)?;
    let now = now(db)?;
    let session = &current.session_id;
    if db.execute("UPDATE sessions SET state=?2,state_version=state_version+1,updated_at=?3 WHERE session_id=?1 AND state=?4 AND state_version < 9223372036854775807",
        params![session,session_state,now,current.state])? != 1 { return Err(StorageError::TurnConflict); }
    db.execute("INSERT INTO session_recovery(session_id,state,revision,issue_code,sequence,prior_state,repair_from_revision,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
                ON CONFLICT(session_id) DO UPDATE SET state=excluded.state,revision=excluded.revision,issue_code=excluded.issue_code,
                sequence=excluded.sequence,prior_state=excluded.prior_state,repair_from_revision=excluded.repair_from_revision,updated_at=excluded.updated_at",
        params![session,state,revision,current.issue_code,current.sequence,prior_state,repair_from,now])?;
    let id = format!("{session}:recovery-audit:{revision}");
    let digest = format!(
        "{:x}",
        Sha256::digest(
            serde_json::json!([&current.issue_code, current.sequence, revision, state])
                .to_string()
                .as_bytes()
        )
    );
    db.execute("INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,session_id,action,resource,decision,details_digest,retention_until)
                VALUES(?1,?2,?1,?1,'local-user',?3,?4,?3,?5,?6,strftime('%Y-%m-%dT%H:%M:%fZ',?2,'+90 days'))",
        params![id,now,session,action,state,digest])?;
    Ok(SessionRecovery {
        state: state.into(),
        revision,
        ..current.clone()
    })
}

fn now(db: &Connection) -> StorageResult<String> {
    Ok(
        db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| {
            row.get(0)
        })?,
    )
}
