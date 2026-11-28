//! 启动恢复中的调用副作用对账事实。

use crate::storage::{StorageResult, StoredTurn, events::append_event_to};
use rusqlite::Transaction;
use sha2::{Digest, Sha256};

pub(crate) fn mark_unconfirmed(
    transaction: &Transaction<'_>,
    turn: &StoredTurn,
) -> StorageResult<()> {
    // 只处理已开始且仅保存了意图的副作用。已确认结果、只读调用和未派发意图保留原状态。
    let ids = {
        let mut statement = transaction.prepare(
            "UPDATE invocations SET side_effect_state = 'OutcomeUnknown'
             WHERE turn_id = ?1 AND phase IN ('Started', 'Running')
               AND side_effect_state = 'IntentRecorded'
             RETURNING invocation_id",
        )?;
        statement
            .query_map([&turn.turn_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    if ids.is_empty() {
        return Ok(());
    }
    let now: String =
        transaction.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
            row.get(0)
        })?;
    let mut ids = ids;
    ids.sort_unstable();
    for id in ids {
        let payload = serde_json::json!({
            "invocation_id": id,
            "side_effect_state": "OutcomeUnknown",
        })
        .to_string();
        append_event_to(
            transaction,
            &format!("invocation:recovery:{:x}", Sha256::digest(id.as_bytes())),
            &turn.session_id,
            Some(&turn.turn_id),
            "InvocationOutcomeUnknown",
            1,
            Some(&payload),
            &format!("{:x}", Sha256::digest(payload.as_bytes())),
            None,
            &now,
        )?;
    }
    Ok(())
}
