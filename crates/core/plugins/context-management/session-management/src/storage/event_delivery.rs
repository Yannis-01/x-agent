//! 权威快照、订阅范围与会话路由解析端口。

use super::{SqliteStore, StorageError, StorageResult};
use core_contracts::sse_event::{SessionRoutingContext, SseEventSource};
use rusqlite::{OptionalExtension, params};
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

fn routing_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRoutingContext> {
    Ok(SessionRoutingContext {
        owner_id: row.get(0)?,
        directory: row.get(1)?,
    })
}

/// 事务内捕获会话路由上下文（owner 与 directory）；会话行不存在返回 `None`。
///
/// 删除类事务在 DELETE 前经过本函数，捕获仍然成立。
pub(crate) fn capture_routing(
    transaction: &rusqlite::Transaction<'_>,
    session: &str,
) -> StorageResult<Option<SessionRoutingContext>> {
    let routing = transaction
        .query_row(
            "SELECT w.owner_id, w.root_path FROM sessions s JOIN workspaces w USING(workspace_id)
             WHERE s.session_id=?1",
            params![session],
            routing_row,
        )
        .optional()?;
    Ok(routing)
}

/// 事务内捕获路由并记入待发事实（直接事实点：不经 events 表追加的场景）。
/// 会话行不存在时静默丢弃（与既有发件箱行为一致）。
pub(crate) fn stage_fact(
    transaction: &rusqlite::Transaction<'_>,
    session_id: &str,
    fact: &str,
    payload: Value,
) -> StorageResult<()> {
    if let Some(routing) = capture_routing(transaction, session_id)? {
        crate::storage::events::stage_session_fact(core_contracts::sse_event::SessionFact {
            session_id: session_id.to_owned(),
            turn_id: None,
            parent_session_id: None,
            routing,
            fact: fact.to_owned(),
            payload,
        });
    }
    Ok(())
}

impl SseEventSource for SqliteStore {
    fn session_routing(&self, session: &str) -> Result<Option<SessionRoutingContext>, String> {
        self.with_read_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT w.owner_id, w.root_path FROM sessions s JOIN workspaces w USING(workspace_id)
                     WHERE s.session_id=?1",
                    params![session],
                    routing_row,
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
            if allowed { if let Some(session) = session { validate_session(connection, session, &mut issues)?; } }
            Ok(allowed)
        });
        finish_integrity(self, result, issues)
    }

    fn snapshot(
        &self,
        owner: &str,
        directory: Option<&str>,
        session: Option<&str>,
    ) -> Result<Value, String> {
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
            let state = json!({"sessions":states});
            if serde_json::to_vec(&state).map_err(|error| StorageError::Conflict(error.to_string()))?.len() > 16 * 1024 * 1024 {
                return Err(StorageError::Conflict("snapshot exceeds byte limit".into()));
            }
            Ok(state)
        });
        finish_integrity(self, result, issues)
    }
}
