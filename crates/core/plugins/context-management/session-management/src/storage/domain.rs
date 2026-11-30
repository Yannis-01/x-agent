//! SQLite 存储模块，保持单一职责。

#![allow(clippy::too_many_arguments)]

use super::*;
use rusqlite::{OptionalExtension, params};

impl SqliteStore {
    /// Include ownership markers so a nested foreign workspace cannot resolve through an allowed parent.
    pub fn workspace_roots(&self, owner_id: &str) -> StorageResult<Vec<(String, String, bool)>> {
        self.with_read_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT workspace_id, root_path, owner_id = ?1 FROM workspaces ORDER BY workspace_id",
            )?;
            let rows = statement.query_map([owner_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    pub fn create_workspace(
        &self,
        workspace_id: &str,
        owner_id: &str,
        root_path: &str,
        policy_snapshot_id: &str,
        now: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|connection| {
            connection.execute(
                "INSERT INTO workspaces(workspace_id, owner_id, root_path, policy_snapshot_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![workspace_id, owner_id, root_path, policy_snapshot_id, now],
            )?;
            Ok(())
        })
    }

    pub fn create_session(
        &self,
        session_id: &str,
        workspace_id: &str,
        config_snapshot_id: &str,
        retention_until: &str,
        now: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|connection| {
            connection.execute(
                "INSERT INTO sessions(session_id, workspace_id, state, state_version, config_snapshot_id, retention_until, created_at, updated_at) VALUES (?1, ?2, 'Active', 0, ?3, ?4, ?5, ?5)",
                params![session_id, workspace_id, config_snapshot_id, retention_until, now],
            )?;
            Ok(())
        })
    }

    pub fn create_branch(
        &self,
        branch_id: &str,
        session_id: &str,
        parent_branch_id: Option<&str>,
        fork_event_id: &str,
        config_snapshot_id: &str,
        plugin_versions_json: &str,
        created_at: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|connection| {
            crate::storage::session_recovery::require_session_writable(connection, session_id)?;
            connection.execute(
                "INSERT INTO session_branches(branch_id, session_id, parent_branch_id, fork_event_id, config_snapshot_id, plugin_versions_json, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![branch_id, session_id, parent_branch_id, fork_event_id, config_snapshot_id, plugin_versions_json, created_at],
            )?;
            Ok(())
        })
    }

    pub fn create_message(
        &self,
        message_id: &str,
        session_id: &str,
        branch_id: &str,
        turn_id: Option<&str>,
        role: &str,
        content_json: Option<&str>,
        content_digest: &str,
        created_at: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|connection| {
            crate::storage::session_recovery::require_session_writable(connection, session_id)?;
            connection.execute(
                "INSERT INTO messages(message_id, session_id, branch_id, turn_id, role, content_json, content_digest, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![message_id, session_id, branch_id, turn_id, role, content_json, content_digest, created_at],
            )?;
            Ok(())
        })
    }

    pub fn create_turn(
        &self,
        turn_id: &str,
        session_id: &str,
        branch_id: &str,
        input_message_id: &str,
        config_snapshot_id: &str,
        plugin_versions_json: &str,
        secret_reference_versions_json: &str,
        budget_snapshot_json: &str,
        now: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|connection| {
            crate::storage::session_recovery::require_session_writable(connection, session_id)?;
            connection.execute(
                "INSERT INTO turns(turn_id, session_id, branch_id, state, state_version, input_message_id, config_snapshot_id, plugin_versions_json, secret_reference_versions_json, budget_snapshot_json, created_at, updated_at) VALUES (?1, ?2, ?3, 'Created', 0, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![turn_id, session_id, branch_id, input_message_id, config_snapshot_id, plugin_versions_json, secret_reference_versions_json, budget_snapshot_json, now],
            )?;
            Ok(())
        })
    }

    pub fn create_turn_and_admit_queue(
        &self,
        turn_id: &str,
        session_id: &str,
        branch_id: &str,
        input_message_id: &str,
        config_snapshot_id: &str,
        plugin_versions_json: &str,
        secret_reference_versions_json: &str,
        budget_snapshot_json: &str,
        queue_entry_id: &str,
        request_id: &str,
        idempotency_key: &str,
        input_reference: &str,
        now: &str,
    ) -> StorageResult<i64> {
        self.with_transaction(|transaction| {
            if let Some(existing) = transaction
                .query_row(
                    "SELECT queue_sequence, request_id, input_reference FROM queue_entries WHERE session_id = ?1 AND idempotency_key = ?2",
                    params![session_id, idempotency_key],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?
            {
                if existing.1 == request_id && existing.2 == input_reference {
                    return Ok(existing.0);
                }
                return Err(StorageError::Conflict(format!(
                    "idempotency key {idempotency_key} was reused with a different request"
                )));
            }
            crate::storage::session_recovery::require_session_writable(transaction, session_id)?;
            transaction.execute(
                "INSERT INTO turns(turn_id, session_id, branch_id, state, state_version, input_message_id, config_snapshot_id, plugin_versions_json, secret_reference_versions_json, budget_snapshot_json, created_at, updated_at) VALUES (?1, ?2, ?3, 'Created', 0, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![turn_id, session_id, branch_id, input_message_id, config_snapshot_id, plugin_versions_json, secret_reference_versions_json, budget_snapshot_json, now],
            )?;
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
                params![queue_entry_id, session_id, request_id, idempotency_key, sequence, input_reference, now],
            )?;
            Ok(sequence)
        })
    }

    pub fn append_audit(
        &self,
        audit_id: &str,
        occurred_at: &str,
        trace_id: &str,
        request_id: &str,
        subject_id: &str,
        action: &str,
        resource: &str,
        decision: &str,
        details_digest: &str,
        retention_until: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|connection| {
            connection.execute(
                "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id, action, resource, decision, details_digest, retention_until) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![audit_id, occurred_at, trace_id, request_id, subject_id, action, resource, decision, details_digest, retention_until],
            )?;
            Ok(())
        })
    }
}
