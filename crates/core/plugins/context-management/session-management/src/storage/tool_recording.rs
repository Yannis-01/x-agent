//! ToolRuntime data pairs in the existing invocation/message/event transaction.
use super::{
    SqliteStore, StorageError, StorageResult, events::append_event_to,
    turn_state::ensure_execution_slot,
};
use crate::tool_recording::*;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
fn conflict() -> StorageError {
    StorageError::TurnConflict
}
fn category(error: StorageError) -> ToolRecordingError {
    match error {
        StorageError::TurnConflict | StorageError::Conflict(_) => ToolRecordingError::Conflict,
        _ => ToolRecordingError::Unavailable,
    }
}
fn encoded<T: serde::Serialize>(value: &T) -> StorageResult<String> {
    serde_json::to_string(value).map_err(|_| conflict())
}

fn read(db: &Connection, position: &ToolRecordPosition) -> StorageResult<Option<ToolRecordEntry>> {
    let key = position.key();
    let row = db.query_row(
        "SELECT c.content_json,c.content_digest,r.content_json,r.content_digest,i.request_digest,i.phase
         FROM invocations i JOIN turns t USING(turn_id)
         JOIN sessions s ON s.session_id=t.session_id JOIN workspaces w USING(workspace_id)
         JOIN messages c ON c.message_id=?1 || ':call' AND c.role='tool_call'
             AND c.turn_id=t.turn_id AND c.session_id=t.session_id AND c.branch_id=t.branch_id
         LEFT JOIN messages r ON r.message_id=?1 || ':result' AND r.role='tool_result'
             AND r.turn_id=t.turn_id AND r.session_id=t.session_id AND r.branch_id=t.branch_id
         WHERE i.invocation_id=?1 AND i.kind='ToolRuntime' AND t.turn_id=?2
             AND t.session_id=?3 AND s.workspace_id=?4 AND w.owner_id=?5",
        params![key, position.turn_id, position.session_id, position.workspace_id, position.owner_id],
        |row| Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?,row.get::<_, Option<String>>(2)?,row.get::<_, Option<String>>(3)?,row.get::<_, String>(4)?,row.get::<_, String>(5)?)),
    ).optional()?;
    let Some((call, call_digest, result, result_digest, request_digest, phase)) = row else {
        return Ok(None);
    };
    if digest(&call) != call_digest
        || call_digest != request_digest
        || (result.is_some() != (phase == "Completed"))
    {
        return Err(conflict());
    }
    let call: ToolCallRecord = serde_json::from_str(&call).map_err(|_| conflict())?;
    call.validate().map_err(|_| conflict())?;
    if call.position != *position {
        return Err(conflict());
    }
    let result = match (result, result_digest) {
        (None, None) => None,
        (Some(result), Some(expected)) if digest(&result) == expected => {
            Some(serde_json::from_str(&result).map_err(|_| conflict())?)
        }
        _ => return Err(conflict()),
    };
    Ok(Some(ToolRecordEntry { call, result }))
}

fn message(
    tx: &Transaction<'_>,
    call: &ToolCallRecord,
    suffix: &str,
    role: &str,
    json: &str,
) -> StorageResult<()> {
    if tx.execute(
        "INSERT INTO messages(message_id,session_id,branch_id,turn_id,role,content_json,content_digest,created_at)
         SELECT ?1,session_id,branch_id,turn_id,?4,?5,?6,strftime('%Y-%m-%dT%H:%M:%fZ','now')
         FROM turns WHERE turn_id=?2 AND session_id=?3",
        params![format!("{}:{suffix}",call.position.key()),call.position.turn_id,call.position.session_id,role,json,digest(json)],
    )? != 1 { return Err(conflict()); }
    Ok(())
}
fn fact(tx: &Transaction<'_>, call: &ToolCallRecord, kind: &str) -> StorageResult<()> {
    let payload =
        serde_json::json!({"invocation_id":call.position.key(),"slot":call.position.slot})
            .to_string();
    let now: String = tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| {
        row.get(0)
    })?;
    append_event_to(
        tx,
        &format!("{}:{kind}", call.position.key()),
        &call.position.session_id,
        Some(&call.position.turn_id),
        kind,
        1,
        Some(&payload),
        &digest(&payload),
        None,
        &now,
    )?;
    Ok(())
}

impl ToolRecordingStore for SqliteStore {
    fn record_tool_call(
        &self,
        call: &ToolCallRecord,
    ) -> Result<ToolRecordAdmission, ToolRecordingError> {
        call.validate()?;
        self.with_durable_immediate_write_transaction(|tx| {
            if let Some(existing) = read(tx,&call.position)? {
                if existing.call != *call { return Err(conflict()); }
                return Ok(ToolRecordAdmission::Existing(Box::new(existing)));
            }
            ensure_execution_slot(tx,&call.position.session_id,&call.position.turn_id)?;
            if tx.execute(
                "UPDATE turns SET active_invocation_id=?1 WHERE turn_id=?2 AND session_id=?3
                 AND state='Running' AND state_version=?4 AND active_invocation_id IS NULL
                 AND EXISTS(SELECT 1 FROM sessions s JOIN workspaces w USING(workspace_id)
                     WHERE s.session_id=?3 AND s.workspace_id=?5 AND w.owner_id=?6)
                 AND 1=(SELECT COUNT(*) FROM turn_queue_links l JOIN queue_entries q USING(queue_entry_id)
                     WHERE l.turn_id=?2 AND q.session_id=?3 AND q.state='Running')
                 AND NOT EXISTS(SELECT 1 FROM invocations i WHERE i.turn_id=?2
                     AND (i.phase IN ('Started','Running') OR i.side_effect_state='OutcomeUnknown'))",
                params![call.position.key(),call.position.turn_id,call.position.session_id,call.turn_version,call.position.workspace_id,call.position.owner_id],
            )? != 1 { return Err(conflict()); }
            let json = encoded(call)?;
            // This distinct domain is recording evidence, never an EffectLedger
            // confirmation or artifact publication reference.
            tx.execute("INSERT INTO invocations(invocation_id,turn_id,kind,plugin_id,plugin_version,idempotency_key,request_digest,phase,side_effect_state,started_at)
                VALUES(?1,?2,'ToolRuntime',?3,?4,?1,?5,'Started','OutcomeUnknown',strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![call.position.key(),call.position.turn_id,crate::PLUGIN_ID,env!("CARGO_PKG_VERSION"),digest(&json)])?;
            message(tx,call,"call","tool_call",&json)?;
            fact(tx,call,"ToolCallRecorded")?;
            Ok(ToolRecordAdmission::New)
        }).map_err(category)
    }
    fn record_tool_result(
        &self,
        call: &ToolCallRecord,
        result: &ToolResultRecord,
    ) -> Result<(), ToolRecordingError> {
        call.validate()?;
        result.validate()?;
        self.with_durable_immediate_write_transaction(|tx| {
            let Some(existing) = read(tx,&call.position)? else { return Err(conflict()); };
            if existing.call != *call { return Err(conflict()); }
            if let Some(recorded) = existing.result { return if recorded == *result { Ok(()) } else { Err(conflict()) }; }
            let state = match result.execution {
                RecordedToolExecution::NotStarted => "NotStarted",
                RecordedToolExecution::Returned => "CallbackReturned",
                RecordedToolExecution::Unknown => "OutcomeUnknown",
            };
            message(tx,call,"result","tool_result",&encoded(result)?)?;
            let changed = tx.execute("UPDATE invocations SET phase='Completed',side_effect_state=?2,completed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE invocation_id=?1 AND kind='ToolRuntime'",
                params![call.position.key(),state])?;
            if changed != 1 { return Err(conflict()); }
            if result.execution != RecordedToolExecution::Unknown {
                let changed = tx.execute("UPDATE turns SET active_invocation_id=NULL WHERE turn_id=?1 AND session_id=?2 AND active_invocation_id=?3",
                    params![call.position.turn_id,call.position.session_id,call.position.key()])?;
                if changed != 1 { return Err(conflict()); }
            }
            fact(tx,call,"ToolResultRecorded")
        }).map_err(category)
    }
    fn read_tool_record(
        &self,
        position: &ToolRecordPosition,
    ) -> Result<Option<ToolRecordEntry>, ToolRecordingError> {
        position.validate()?;
        self.with_read_transaction(|tx| read(tx, position))
            .map_err(category)
    }
}
