//! 服务启动时校验并恢复 Session 执行槽和持久队列。

use crate::storage::turn_state::write_transition;
use crate::storage::{
    SqliteStore, StorageError, StorageResult, StoredTurn, TurnVersion, TurnWrite,
};
use rusqlite::{Connection, Row, Transaction};
use std::collections::HashSet;

pub(super) mod invocation;

pub type RestoredTurnQueue = (Vec<String>, Vec<StoredTurn>);

struct RecoveryRow {
    turn: StoredTurn,
    invocation_needs_reconcile: bool,
    session_state: String,
}

struct PlannedTurn {
    before: StoredTurn,
    transition: Option<StartupTransition>,
}

struct StartupTransition {
    state: &'static str,
    version: i64,
    event: &'static str,
}

impl SqliteStore {
    /// 在本机实例持有启动独占锁时调用，保留排队顺序，禁止自动重放中断的 Turn。
    pub fn restore_turn_queue(&self) -> StorageResult<RestoredTurnQueue> {
        self.with_transaction(restore_turn_queue)
    }

    /// 已通过精确的启动提交回执确认恢复事务完成时，只重读执行槽。
    pub fn read_restored_turn_queue(&self) -> StorageResult<RestoredTurnQueue> {
        self.with_read_transaction(|tx| read_restored_turn_queue(tx))
    }

    /// 备份与启动共享队列规划，校验阶段不会写入状态或恢复事件。
    pub fn validate_turn_queue(&self) -> StorageResult<()> {
        self.with_read_transaction(|transaction| plan_turn_queue(transaction).map(|_| ()))
    }
}

pub(super) fn restore_turn_queue(tx: &Transaction<'_>) -> StorageResult<RestoredTurnQueue> {
    let plan = plan_turn_queue(tx)?;
    crate::storage::provider_observation::close_interrupted(tx, None)?;
    let sessions = load_sessions(tx)?;
    let turns = plan
        .into_iter()
        .map(|planned| planned.apply(tx))
        .collect::<StorageResult<Vec<_>>>()?;
    Ok((sessions, turns))
}

pub(super) fn read_restored_turn_queue(db: &Connection) -> StorageResult<RestoredTurnQueue> {
    let sessions = load_sessions(db)?;
    let turns = load_queue_rows(db, None)?
        .into_iter()
        .map(|row| row.turn)
        .collect();
    Ok((sessions, turns))
}

fn load_sessions(db: &Connection) -> StorageResult<Vec<String>> {
    let mut statement = db.prepare("SELECT session_id FROM sessions WHERE state NOT IN ('RecoveryError','Recovering') ORDER BY session_id")?;
    Ok(statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?)
}

fn plan_turn_queue(connection: &Connection) -> StorageResult<Vec<PlannedTurn>> {
    plan_turn_queue_including(connection, None)
}

/// 解除隔离前使用即将恢复的生命周期状态检查队列，不改变执行槽。
pub(super) fn validate_repaired_session_queue(
    connection: &Connection,
    session_id: &str,
    restored_state: &str,
) -> StorageResult<()> {
    plan_turn_queue_including(connection, Some((session_id, restored_state))).map(|_| ())
}

fn plan_turn_queue_including(
    connection: &Connection,
    recovering: Option<(&str, &str)>,
) -> StorageResult<Vec<PlannedTurn>> {
    validate_queue_links(connection)?;
    let rows = load_queue_rows(connection, recovering)?;
    let mut active = HashSet::new();
    let mut plan = Vec::with_capacity(rows.len());
    for RecoveryRow {
        turn,
        invocation_needs_reconcile,
        session_state,
    } in rows
    {
        if session_state == "Archived"
            && !matches!(turn.state.as_str(), "Completed" | "Cancelled" | "Failed")
        {
            // 归档会话持有未结束 Turn 时，备份校验与启动恢复都应拒绝该状态。
            return Err(StorageError::Recovery(
                "archived Session has an unfinished Turn".into(),
            ));
        }
        if turn.state_version < 0 || (turn.state == "Admitted" && turn.state_version == i64::MAX) {
            return Err(StorageError::Recovery(
                "invalid persisted Turn version".into(),
            ));
        }
        let transition = match turn.state.as_str() {
            "Completed" | "Cancelled" | "Failed" if invocation_needs_reconcile => {
                return Err(StorageError::Recovery(
                    "terminal Turn has an unresolved invocation".into(),
                ));
            }
            "Completed" | "Cancelled" | "Failed" => None,
            "Admitted" if !invocation_needs_reconcile => None,
            "Admitted" | "Running" | "Committing" | "Recovering" | "WaitingApproval"
            | "Reconcile" | "Suspended" => {
                if !active.insert(turn.session_id.clone()) {
                    return Err(StorageError::Recovery(
                        "multiple active Turns in one Session".into(),
                    ));
                }
                match turn.state.as_str() {
                    "Reconcile" => None,
                    _ if invocation_needs_reconcile => Some(StartupTransition::new(
                        &turn,
                        "Reconcile",
                        "TurnNeedsReconciliation",
                    )?),
                    "Running" | "Committing" | "Recovering" => {
                        Some(StartupTransition::new(&turn, "Suspended", "TurnSuspended")?)
                    }
                    _ => None,
                }
            }
            _ => {
                return Err(StorageError::Recovery(
                    "unknown persisted Turn state".into(),
                ));
            }
        };
        plan.push(PlannedTurn {
            before: turn,
            transition,
        });
    }

    // 校验完所有持久记录后才补领执行槽，排队记录不能掩盖同 Session 的中断任务。
    for entry in &mut plan {
        if entry.transition.is_none()
            && entry.before.state == "Admitted"
            && active.insert(entry.before.session_id.clone())
        {
            entry.transition = Some(StartupTransition::new(
                &entry.before,
                "Running",
                "TurnStarted",
            )?);
        }
    }
    Ok(plan)
}

impl StartupTransition {
    fn new(turn: &StoredTurn, state: &'static str, event: &'static str) -> StorageResult<Self> {
        let version = turn
            .state_version
            .checked_add(1)
            .ok_or_else(|| StorageError::Recovery("Turn state version exhausted".into()))?;
        Ok(Self {
            state,
            version,
            event,
        })
    }
}

impl PlannedTurn {
    fn apply(self, transaction: &Transaction<'_>) -> StorageResult<StoredTurn> {
        let Self {
            mut before,
            transition,
        } = self;
        if before.state == "Reconcile"
            || transition
                .as_ref()
                .is_some_and(|next| next.state == "Reconcile")
        {
            invocation::mark_unconfirmed(transaction, &before)?;
        }
        if let Some(change) = transition {
            write_transition(
                transaction,
                TurnWrite {
                    turn_id: &before.turn_id,
                    session_id: &before.session_id,
                    before: TurnVersion {
                        state: &before.state,
                        version: before.state_version,
                    },
                    after: TurnVersion {
                        state: change.state,
                        version: change.version,
                    },
                },
                change.event,
            )?;
            before.state = change.state.to_owned();
            before.state_version = change.version;
        }
        Ok(before)
    }
}

fn validate_queue_links(connection: &Connection) -> StorageResult<()> {
    let ambiguous: bool = connection.query_row(
        "SELECT EXISTS(
            SELECT q.queue_entry_id FROM queue_entries q
            LEFT JOIN turn_queue_links l ON l.queue_entry_id = q.queue_entry_id
            WHERE q.state IN ('Queued', 'Admitted', 'Running')
            GROUP BY q.queue_entry_id HAVING COUNT(l.turn_id) != 1
            UNION ALL
            SELECT turn_id FROM turn_queue_links GROUP BY turn_id HAVING COUNT(*) != 1
         )",
        [],
        |row| row.get(0),
    )?;
    if ambiguous {
        return Err(StorageError::Recovery(
            "persisted queue has unbound or ambiguous Turn references".into(),
        ));
    }
    Ok(())
}

fn load_queue_rows(
    connection: &Connection,
    recovering: Option<(&str, &str)>,
) -> StorageResult<Vec<RecoveryRow>> {
    let mut statement = connection.prepare(
        "SELECT t.turn_id, t.session_id,
               CASE WHEN t.state = 'Created' AND t.state_version = 0 THEN 'Admitted' ELSE t.state END,
               CASE WHEN t.state = 'Created' AND t.state_version = 0 THEN 1 ELSE t.state_version END,
               t.active_invocation_id IS NOT NULL OR EXISTS (
                   SELECT 1 FROM invocations i WHERE i.turn_id = t.turn_id
                   AND NOT (i.kind = 'TextProvider' AND i.side_effect_state = 'None')
                   AND (i.phase IN ('Started', 'Running') OR i.side_effect_state = 'OutcomeUnknown')
               ), CASE WHEN s.session_id = ?1 THEN ?2 ELSE s.state END
         FROM turns t
         JOIN sessions s ON s.session_id = t.session_id
         LEFT JOIN turn_queue_links l ON l.turn_id = t.turn_id
         LEFT JOIN queue_entries q ON q.session_id = t.session_id AND q.queue_entry_id = l.queue_entry_id
         WHERE (s.state NOT IN ('RecoveryError','Recovering') OR s.session_id = ?1)
           AND (t.state != 'Created' OR q.state IN ('Queued', 'Admitted'))
         ORDER BY t.session_id, q.queue_sequence IS NULL, q.queue_sequence, t.turn_id",
    )?;
    let (session, state) = recovering.unzip();
    Ok(statement
        .query_map(rusqlite::params![session, state], decode_row)?
        .collect::<Result<Vec<_>, _>>()?)
}

fn decode_row(row: &Row<'_>) -> rusqlite::Result<RecoveryRow> {
    Ok(RecoveryRow {
        turn: StoredTurn {
            turn_id: row.get(0)?,
            session_id: row.get(1)?,
            state: row.get(2)?,
            state_version: row.get(3)?,
        },
        invocation_needs_reconcile: row.get(4)?,
        session_state: row.get(5)?,
    })
}
