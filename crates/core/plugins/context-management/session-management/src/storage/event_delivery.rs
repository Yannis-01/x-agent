//! 业务事实与短期 SSE 回放之间的事务 outbox。

use super::{SqliteStore, StorageError, StorageResult};
use core_contracts::sse_event::{
    EventAppendInput, EventStateSnapshot, ReplayStrategy, ServerEvent, SseEventSource,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

fn validate_session(
    connection: &rusqlite::Connection,
    session: &str,
    issues: &mut Vec<super::RecoveryIssue>,
) -> StorageResult<()> {
    if super::session_recovery::read_session_recovery(connection, session)?
        .is_some_and(|record| record.is_isolated())
    {
        return Err(StorageError::Conflict("session_recovery_required".into()));
    }
    super::recovery::validate_session_events(connection, session, issues)?;
    if !issues.is_empty() {
        return Err(StorageError::Conflict("session_recovery_required".into()));
    }
    Ok(())
}

fn finish_integrity<T>(
    store: &SqliteStore,
    result: StorageResult<T>,
    issues: Vec<super::RecoveryIssue>,
) -> Result<T, String> {
    for issue in &issues {
        store
            .quarantine_session(issue)
            .map_err(|error| error.to_string())?;
    }
    result.map_err(|error| match error {
        StorageError::Conflict(message) if message == "session_recovery_required" => message,
        other => other.to_string(),
    })
}

pub(crate) fn enqueue(
    transaction: &Transaction<'_>,
    source_id: &str,
    session: &str,
    event_type: &str,
    payload: Value,
) -> StorageResult<()> {
    let payload = serde_json::to_string(&payload)
        .map_err(|error| StorageError::Conflict(error.to_string()))?;
    transaction.execute(
        "INSERT INTO sse_outbox(source_id,session_id,directory,owner_id,event_type,payload)
         SELECT ?1,s.session_id,w.root_path,w.owner_id,?3,?4
         FROM sessions s JOIN workspaces w USING(workspace_id) WHERE s.session_id=?2",
        params![source_id, session, event_type, payload],
    )?;
    Ok(())
}

impl SseEventSource for SqliteStore {
    fn directory(&self, owner: &str, session: &str) -> Result<Option<String>, String> {
        self.with_read_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT w.root_path FROM sessions s JOIN workspaces w USING(workspace_id)
                WHERE s.session_id=?1 AND w.owner_id=?2",
                    params![session, owner],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .map_err(|error| error.to_string())
    }
    fn allows_scope(
        &self,
        owner: &str,
        directory: Option<&str>,
        session: Option<&str>,
    ) -> Result<bool, String> {
        if directory.is_none() && session.is_none() {
            return Ok(true);
        }
        let mut issues = Vec::new();
        let result = self.with_read_transaction(|connection| {
            let allowed = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions s JOIN workspaces w USING(workspace_id)
                 WHERE w.owner_id=?1 AND (?2 IS NULL OR w.root_path=?2) AND (?3 IS NULL OR s.session_id=?3))",
                params![owner, directory, session], |row| row.get(0),
            )?;
            if allowed && let Some(session) = session {
                validate_session(connection, session, &mut issues)?;
            }
            Ok(allowed)
        });
        finish_integrity(self, result, issues)
    }
    fn pending(&self, limit: usize) -> Result<Vec<EventAppendInput>, String> {
        self.with_read_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT source_id,source_sequence,session_id,directory,event_type,payload,owner_id
                 FROM sse_outbox WHERE committed_event_id IS NULL ORDER BY source_sequence LIMIT ?1",
            )?;
            let rows = statement.query_map([limit.clamp(1, 128) as i64], |row| {
                let raw: String = row.get(5)?;
                let mut payload: Value = serde_json::from_str(&raw).map_err(|error| rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(error)))?;
                let directory: String = row.get(3)?;
                payload["directory"] = Value::String(directory);
                payload["ownerID"] = Value::String(row.get(6)?);
                let event_type: String = row.get(4)?;
                let strategy = if event_type == "permission.asked" { ReplayStrategy::CheckPending } else { ReplayStrategy::Always };
                Ok(EventAppendInput::new(event_type, Some(row.get(2)?), payload)
                    .with_source(row.get(0)?, row.get::<_, i64>(1)? as u64)
                    .with_replay_strategy(strategy))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        }).map_err(|error| error.to_string())
    }

    fn snapshot(
        &self,
        owner: &str,
        directory: Option<&str>,
        session: Option<&str>,
    ) -> Result<EventStateSnapshot, String> {
        let pins = self.sse_snapshot_pins.clone();
        *pins.lock().map_err(|error| error.to_string())? += 1;
        let retention = std::sync::Arc::new(core_contracts::sse_event::EventRegistration::new(
            move || {
                if let Ok(mut count) = pins.lock() {
                    *count = count.saturating_sub(1);
                }
            },
        ));
        let mut issues = Vec::new();
        let result = self.with_read_transaction(|transaction| {
            let mut query = transaction.prepare(
                "SELECT s.session_id,s.state,s.state_version,w.root_path,s.retention_until FROM sessions s
                 JOIN workspaces w USING(workspace_id)
                 WHERE w.owner_id=?1 AND (?2 IS NULL OR w.root_path=?2) AND (?3 IS NULL OR s.session_id=?3)
                 ORDER BY s.session_id LIMIT 1001",
            )?;
            let sessions = query.query_map(params![owner, directory, session], |row| {
                Ok(json!({"session_id":row.get::<_,String>(0)?,"state":row.get::<_,String>(1)?,
                    "state_version":row.get::<_,i64>(2)?,"directory":row.get::<_,String>(3)?,
                    "retention_until_unix_seconds":time::OffsetDateTime::parse(&row.get::<_,String>(4)?, &time::format_description::well_known::Rfc3339).ok().map(|time| time.unix_timestamp())}))
            })?.collect::<Result<Vec<_>, _>>()?;
            if session.is_some() && sessions.is_empty() { return Err(StorageError::NotFound("session".into())); }
            if sessions.len() > 1000 { return Err(StorageError::Conflict("snapshot scope is too large".into())); }
            let mut states = Vec::new();
            let mut remaining = 16usize * 1024 * 1024;
            for mut metadata in sessions {
                let id = metadata["session_id"].as_str().unwrap_or_default().to_owned();
                validate_session(transaction, &id, &mut issues)?;
                let tables = [
                    ("turns", "SELECT json_object('turn_id',turn_id,'state',state,'state_version',state_version) FROM turns WHERE session_id=?1 ORDER BY created_at,turn_id"),
                    ("messages", "SELECT json_object('message_id',message_id,'turn_id',turn_id,'role',role,'content_json',content_json,'content_reference',content_reference,'created_at',created_at) FROM messages WHERE session_id=?1 ORDER BY created_at,message_id"),
                    ("queue", "SELECT json_object('queue_entry_id',queue_entry_id,'state',state,'queue_sequence',queue_sequence) FROM queue_entries WHERE session_id=?1 AND state IN ('Admitted','Queued','Running') ORDER BY queue_sequence"),
                    ("pending_approvals", "SELECT json_object('approval_id',approval_id,'turn_id',turn_id,'state',state,'expires_at',expires_at) FROM approval_requests WHERE session_id=?1 AND state='Pending' AND julianday(expires_at)>julianday('now') ORDER BY created_at,approval_id"),
                    ("tools", "SELECT json_object('invocation_id',i.invocation_id,'turn_id',i.turn_id,'phase',i.phase,'side_effect_state',i.side_effect_state,'result_reference',i.result_reference,'error_category',i.error_category) FROM invocations i JOIN turns t USING(turn_id) WHERE t.session_id=?1 ORDER BY i.started_at,i.invocation_id"),
                ];
                let mut projections = Vec::new();
                for (name, sql) in tables {
                    let bounded = format!("{sql} LIMIT 10001");
                    let mut statement = transaction.prepare(&bounded)?;
                    let mut values = Vec::new();
                    for raw in statement.query_map([&id], |row| row.get::<_, String>(0))? {
                        let raw = raw?;
                        remaining = remaining.checked_sub(raw.len()).ok_or_else(|| StorageError::Conflict("snapshot exceeds byte limit".into()))?;
                        values.push(serde_json::from_str::<Value>(&raw).map_err(|error| StorageError::Conflict(error.to_string()))?);
                    }
                    if values.len() > 10000 { return Err(StorageError::Conflict("snapshot scope is too large".into())); }
                    projections.push((name, values));
                }
                for (name, values) in projections { metadata[name] = Value::Array(values); }
                let sequence: i64 = transaction.query_row("SELECT COALESCE(MAX(sequence),0) FROM events WHERE session_id=?1", [&id], |row| row.get(0))?;
                let raw: String = transaction.query_row(super::snapshots::SNAPSHOT_PROJECTION,
                    params![id, sequence, "v1", "codeagent.sqlite.session.v1"], |row| row.get(0))?;
                remaining = remaining.checked_sub(raw.len()).ok_or_else(|| StorageError::Conflict("snapshot exceeds byte limit".into()))?;
                let mut projection: Value = serde_json::from_str(&raw).map_err(|error| StorageError::Conflict(error.to_string()))?;
                for name in ["queue", "pending_approvals", "tools"] { projection[name] = metadata[name].clone(); }
                let branches = projection["branches"].as_array().map(|branches| branches.iter().map(|branch| json!({"branch_id":branch["branch_id"],
                    "parent_branch_id":branch["parent_branch_id"],"latest_fork_event_id":branch["fork_event_id"]})).collect::<Vec<_>>()).unwrap_or_default();
                metadata["snapshot"] = json!({"session_id":id,"state":metadata["state"],
                    "state_version":metadata["state_version"],"snapshot_id":null,"last_sequence":sequence,
                    "snapshot_json":projection.to_string(),"schema_version":"v1",
                    "retention_until_unix_seconds":metadata["retention_until_unix_seconds"],
                    "branch_catalog":{"last_sequence":sequence,"branches":branches}});
                states.push(metadata);
            }
            let high: i64 = transaction.query_row("SELECT COALESCE(MAX(source_sequence),0) FROM sse_outbox", [], |row| row.get(0))?;
            let state = json!({"sessions":states});
            if serde_json::to_vec(&state).map_err(|error| StorageError::Conflict(error.to_string()))?.len() > 16 * 1024 * 1024 {
                return Err(StorageError::Conflict("snapshot exceeds byte limit".into()));
            }
            Ok(EventStateSnapshot { retention: Some(retention), source_sequence: high as u64, state })
        });
        finish_integrity(self, result, issues)
    }

    fn barrier(&self, through: u64, epoch: &str) -> Result<Option<String>, String> {
        self.with_read_transaction(|transaction| {
            let pending: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM sse_outbox WHERE source_sequence<=?1 AND committed_event_id IS NULL)",
                [through as i64], |row| row.get(0),
            )?;
            if pending { return Ok(None); }
            let prefix = format!("evt_{epoch}_");
            let cursor: Option<String> = transaction.query_row(
                "SELECT committed_event_id FROM sse_outbox WHERE source_sequence<=?1
                 AND substr(committed_event_id,1,length(?2))=?2 ORDER BY source_sequence DESC LIMIT 1",
                params![through as i64, prefix], |row| row.get(0),
            ).optional()?;
            Ok(Some(cursor.unwrap_or_else(|| format!("evt_{epoch}_0"))))
        }).map_err(|error| error.to_string())
    }

    fn should_replay(&self, event: &ServerEvent) -> bool {
        let Some(source) = event.source_id.as_deref() else {
            return false;
        };
        self.with_read_connection(|connection| {
            connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM approval_requests WHERE approval_id || ':ApprovalRequested'=?1
                 AND state='Pending' AND julianday(expires_at)>julianday('now'))",
                [source], |row| row.get(0),
            ).map_err(StorageError::from)
        }).unwrap_or(false)
    }
}

impl SqliteStore {
    pub(super) fn cleanup_sse_outbox(&self, before_millis: i64, keep: u64) -> StorageResult<u64> {
        let pins = self
            .sse_snapshot_pins
            .lock()
            .map_err(|_| StorageError::Poisoned)?;
        if *pins != 0 {
            return Ok(0);
        }
        self.with_immediate_write_transaction(|transaction| {
            let deleted = transaction.execute(
                "DELETE FROM sse_outbox WHERE committed_event_id IS NOT NULL
                 AND source_sequence < (SELECT MAX(source_sequence) FROM sse_outbox)
                 AND (julianday(committed_at) < julianday(?1 / 1000.0, 'unixepoch')
                   OR source_sequence IN (SELECT source_sequence FROM sse_outbox
                     WHERE committed_event_id IS NOT NULL ORDER BY source_sequence
                     LIMIT MAX(0,(SELECT COUNT(*) FROM sse_outbox WHERE committed_event_id IS NOT NULL)-?2)))",
                params![before_millis, i64::try_from(keep).unwrap_or(i64::MAX)],
            )?;
            Ok(deleted as u64)
        })
    }
}
