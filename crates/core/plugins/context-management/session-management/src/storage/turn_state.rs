//! 持久化 Turn 版本、执行槽及控制命令收据。

use crate::storage::{SqliteStore, StorageError, StorageResult, events::append_event_to};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnVersion<'a> {
    pub state: &'a str,
    pub version: i64,
}

#[derive(Clone, Copy)]
pub struct TurnWrite<'a> {
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub before: TurnVersion<'a>,
    pub after: TurnVersion<'a>,
}

pub struct TurnControl<'a> {
    pub turn_id: &'a str,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub command: &'a str,
    pub reason: Option<&'a str>,
    pub expected_version: i64,
}

#[derive(Debug, Eq, PartialEq)]
pub struct StoredTurn {
    pub turn_id: String,
    pub session_id: String,
    pub state: String,
    pub state_version: i64,
}

/// 启动执行所需的持久输入、版本与所属工作区；输入不进入诊断输出。
pub struct StoredTurnExecution {
    pub session_id: String,
    pub workspace_id: String,
    pub owner_id: String,
    pub state: String,
    pub state_version: i64,
    pub input: String,
}

impl SqliteStore {
    pub fn idempotency_exists(
        &self,
        session_id: &str,
        idempotency_key: &str,
    ) -> StorageResult<bool> {
        self.with_read_connection(|connection| Ok(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE session_id = ?1 AND idempotency_key = ?2)",
            params![session_id, idempotency_key], |row| row.get(0),
        )?))
    }
    /// 检查幂等键是否已在同一 Session 的其它分支上使用。
    pub fn idempotency_branch_conflict(
        &self,
        session_id: &str,
        idempotency_key: &str,
        branch_id: &str,
    ) -> StorageResult<bool> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(
                SELECT 1 FROM queue_entries q
                JOIN turns t ON t.session_id = q.session_id
                WHERE q.session_id = ?1 AND q.idempotency_key = ?2 AND t.branch_id <> ?3
            )",
                params![session_id, idempotency_key, branch_id],
                |row| row.get(0),
            )?)
        })
    }
    /// 读取已提交的用户输入及其 Session，供持有执行槽的运行时装配。
    pub fn load_turn_input(&self, turn_id: &str) -> StorageResult<Option<(String, String)>> {
        Ok(self
            .load_turn_execution(turn_id)?
            .map(|execution| (execution.session_id, execution.input)))
    }

    /// 一次读取同一持久视图的作用域、版本和用户输入，避免跨 Workspace 选择能力。
    pub fn load_turn_execution(&self, turn_id: &str) -> StorageResult<Option<StoredTurnExecution>> {
        self.with_read_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT t.session_id, s.workspace_id, w.owner_id, t.state, t.state_version, m.content_json
                     FROM turns t
                     JOIN sessions s ON s.session_id = t.session_id
                     JOIN workspaces w ON w.workspace_id = s.workspace_id
                     JOIN messages m ON m.message_id = t.input_message_id
                         AND m.session_id = t.session_id AND m.role = 'user'
                     WHERE t.turn_id = ?1 AND m.content_json IS NOT NULL",
                    [turn_id],
                    |row| Ok(StoredTurnExecution {
                        session_id: row.get(0)?, workspace_id: row.get(1)?, owner_id: row.get(2)?,
                        state: row.get(3)?, state_version: row.get(4)?, input: row.get(5)?,
                    }),
                )
                .optional()?)
        })
    }

    /// 查询最新持久版本；命令的原始接纳回执由单独入口读取。
    pub fn load_turn(&self, turn_id: &str) -> StorageResult<Option<StoredTurn>> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT turn_id, session_id, state, state_version FROM turns WHERE turn_id = ?1",
                [turn_id],
                |row| Ok(StoredTurn {
                    turn_id: row.get(0)?, session_id: row.get(1)?,
                    state: row.get(2)?, state_version: row.get(3)?,
                }),
            ).optional()?)
        })
    }

    /// 重试只查询持久视图，不重新分配 Turn 或触发执行。
    pub fn find_admitted_turn(
        &self,
        session_id: &str,
        branch_id: &str,
        request_id: &str,
        idempotency_key: &str,
        input: &str,
        capabilities: &str,
    ) -> StorageResult<Option<StoredTurn>> {
        self.with_read_connection(|connection| {
            let record = connection.query_row(
                "SELECT t.turn_id, q.session_id,
                        COALESCE(r.admitted_state, 'Admitted'),
                        COALESCE(r.admitted_version, 1),
                        q.request_id = ?3 AND m.content_json IS ?4 AND t.branch_id = ?6
                            AND COALESCE(r.client_capabilities_json, '[]') = ?5
                 FROM queue_entries q
                 LEFT JOIN turn_admission_receipts r ON r.queue_entry_id = q.queue_entry_id
                 LEFT JOIN turn_queue_links l ON l.queue_entry_id = q.queue_entry_id
                     AND (SELECT COUNT(*) FROM turn_queue_links WHERE queue_entry_id = q.queue_entry_id) = 1
                 LEFT JOIN turns t ON t.session_id = q.session_id AND t.turn_id = l.turn_id
                 LEFT JOIN messages m ON m.message_id = t.input_message_id
                     AND m.session_id = q.session_id AND m.role = 'user' AND m.branch_id = t.branch_id
                 WHERE q.session_id = ?1 AND q.idempotency_key = ?2",
                params![session_id, idempotency_key, request_id, input, capabilities, branch_id],
                |row| {
                    let turn_id = row.get::<_, Option<String>>(0)?;
                    let matches: bool = row.get(4)?;
                    if let Some(turn_id) = turn_id.filter(|_| matches) {
                        Ok(Some(StoredTurn { turn_id, session_id: row.get(1)?,
                            state: row.get(2)?, state_version: row.get(3)? }))
                    } else {
                        Ok(None)
                    }
                },
            ).optional()?;
            record.map_or(Ok(None), |record| record.map(Some).ok_or(StorageError::DuplicateIdempotency))
        })
    }

    /// 同一控制命令重复提交时返回首次事务回执，参数变化则报冲突。
    pub fn find_turn_control(
        &self,
        request: &TurnControl<'_>,
    ) -> StorageResult<Option<StoredTurn>> {
        self.with_read_connection(|connection| {
            let record = connection.query_row(
                "SELECT c.turn_id, t.session_id, c.resulting_state, c.resulting_version,
                        c.request_id = ?3 AND c.command = ?4 AND c.reason_digest IS ?5 AND c.expected_version = ?6
                 FROM turn_control_receipts c JOIN turns t ON t.turn_id = c.turn_id
                 WHERE c.turn_id = ?1 AND c.idempotency_key = ?2",
                params![request.turn_id, request.idempotency_key, request.request_id,
                    request.command, reason_digest(request.reason), request.expected_version],
                |row| Ok((StoredTurn { turn_id: row.get(0)?, session_id: row.get(1)?,
                    state: row.get(2)?, state_version: row.get(3)? }, row.get::<_, bool>(4)?)),
            ).optional()?;
            match record {
                Some((turn, true)) => Ok(Some(turn)),
                Some((_, false)) => Err(StorageError::DuplicateIdempotency),
                None => Ok(None),
            }
        })
    }

    /// 原子提交控制事件、结果版本、队首接替及幂等回执。
    pub fn commit_turn_control(
        &self,
        request: &TurnControl<'_>,
        transition: TurnWrite<'_>,
        promotion: Option<TurnWrite<'_>>,
    ) -> StorageResult<()> {
        self.with_immediate_write_transaction(|transaction| {
            if transition.turn_id != request.turn_id
                || transition.before.version != request.expected_version
            {
                return Err(StorageError::Conflict(
                    "Turn control request does not match transition".into(),
                ));
            }
            match request.command {
                "cancel"
                    if transition.before == transition.after
                        && matches!(
                            transition.after.state,
                            "Failed" | "Completed" | "Cancelled"
                        )
                        && promotion.is_none() =>
                {
                    let unchanged: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM turns WHERE turn_id = ?1 AND session_id = ?2
                            AND state = ?3 AND state_version = ?4)",
                        params![
                            transition.turn_id,
                            transition.session_id,
                            transition.after.state,
                            transition.after.version
                        ],
                        |row| row.get(0),
                    )?;
                    if !unchanged {
                        return Err(StorageError::TurnConflict);
                    }
                }
                "cancel" if transition.after.state == "Cancelled" => {
                    write_turn_and_promote(transaction, transition, promotion, "TurnCancelled")?
                }
                "resume" if transition.after.state == "Running" && promotion.is_none() => {
                    if matches!(transition.before.state, "Failed" | "Suspended") {
                        // 上个执行版本已结束，先关闭遗漏的只读调用结果，再允许显式重试。
                        crate::storage::provider_observation::close_interrupted(
                            transaction,
                            Some(transition.turn_id),
                        )?;
                    }
                    write_transition(transaction, transition, "TurnResumed")?
                }
                _ => {
                    return Err(StorageError::Conflict(
                        "invalid Turn command transition".into(),
                    ));
                }
            }
            transaction.execute(
                "INSERT INTO turn_control_receipts(turn_id, idempotency_key, request_id, command,
                    reason_digest, expected_version, resulting_state, resulting_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    request.turn_id,
                    request.idempotency_key,
                    request.request_id,
                    request.command,
                    reason_digest(request.reason),
                    request.expected_version,
                    transition.after.state,
                    transition.after.version
                ],
            )?;
            Ok(())
        })
    }
}

fn reason_digest(reason: Option<&str>) -> Option<String> {
    reason.map(|value| format!("{:x}", Sha256::digest(value)))
}

pub(super) fn write_turn_and_promote(
    transaction: &Transaction<'_>,
    transition: TurnWrite<'_>,
    promotion: Option<TurnWrite<'_>>,
    event_type: &str,
) -> StorageResult<()> {
    write_turn_and_promote_with_model_error(transaction, transition, promotion, event_type, None)
}

pub(super) fn write_turn_and_promote_with_model_error(
    transaction: &Transaction<'_>,
    transition: TurnWrite<'_>,
    promotion: Option<TurnWrite<'_>>,
    event_type: &str,
    model_error_json: Option<&str>,
) -> StorageResult<()> {
    if let Some(promotion) = promotion
        && (promotion.session_id != transition.session_id
            || promotion.before.state != "Admitted"
            || promotion.after.state != "Running")
    {
        return Err(StorageError::TurnConflict);
    }
    write_transition_with_payload(transaction, transition, event_type, None, model_error_json)?;
    if let Some(promotion) = promotion {
        write_transition(transaction, promotion, "TurnStarted")?;
    }
    Ok(())
}

pub(super) fn ensure_execution_slot(
    transaction: &Transaction<'_>,
    session_id: &str,
    turn_id: &str,
) -> StorageResult<()> {
    crate::storage::session_lifecycle::require_open_session(transaction, session_id)?;
    let occupied: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM turns WHERE session_id = ?1 AND turn_id != ?2
         AND state IN ('Running', 'Committing', 'WaitingApproval', 'Suspended', 'Recovering', 'Reconcile'))",
        params![session_id, turn_id],
        |row| row.get(0),
    )?;
    if occupied {
        return Err(StorageError::TurnConflict);
    }
    Ok(())
}

pub(super) fn write_transition(
    transaction: &Transaction<'_>,
    change: TurnWrite<'_>,
    event_type: &str,
) -> StorageResult<()> {
    write_transition_with_output(transaction, change, event_type, None)
}

pub(super) fn write_transition_with_output(
    transaction: &Transaction<'_>,
    change: TurnWrite<'_>,
    event_type: &str,
    output_message_id: Option<&str>,
) -> StorageResult<()> {
    write_transition_with_payload(transaction, change, event_type, output_message_id, None)
}

fn write_transition_with_payload(
    transaction: &Transaction<'_>,
    change: TurnWrite<'_>,
    event_type: &str,
    output_message_id: Option<&str>,
    model_error_json: Option<&str>,
) -> StorageResult<()> {
    let TurnWrite {
        turn_id,
        session_id,
        before,
        after,
    } = change;
    if after.version <= before.version {
        return Err(StorageError::Conflict("Turn version must advance".into()));
    }
    if after.state == "Running" {
        ensure_execution_slot(transaction, session_id, turn_id)?;
        // 已封存的审批必须经对应检查点的 CAS 续跑，普通恢复命令不得重播该步骤。
        let pending_checkpoint: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE turn_id = ?1 AND checkpoint_id IS NOT NULL)",
            [turn_id],
            |row| row.get(0),
        )?;
        if pending_checkpoint {
            return Err(StorageError::TurnConflict);
        }
    }
    // 未提交副作用结果时保留原执行槽和账本，等待显式对账。
    if matches!(
        after.state,
        "Running" | "WaitingApproval" | "Cancelled" | "Completed" | "Failed"
    ) {
        let unresolved: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM turns t WHERE t.turn_id = ?1
                AND (t.active_invocation_id IS NOT NULL OR EXISTS (
                    SELECT 1 FROM invocations i WHERE i.turn_id = t.turn_id
                        AND NOT (i.kind = 'TextProvider' AND i.side_effect_state = 'None')
                        AND (i.phase IN ('Started', 'Running') OR i.side_effect_state = 'OutcomeUnknown')
                )))",
            [turn_id], |row| row.get(0),
        )?;
        if unresolved {
            return Err(StorageError::TurnConflict);
        }
    }
    // 旧版接纳保存 Created@0，兼容首次消费或取消时的 Admitted@1 投影。
    let updated = transaction.execute(
        "UPDATE turns
         SET state = ?5, state_version = ?6, updated_at = CURRENT_TIMESTAMP,
             completed_at = CASE WHEN ?5 IN ('Cancelled', 'Completed', 'Failed')
                                 THEN CURRENT_TIMESTAMP END
         WHERE turn_id = ?1 AND session_id = ?2 AND
             ((state = ?3 AND state_version = ?4)
                 OR (state = 'Created' AND state_version = 0 AND ?3 = 'Admitted' AND ?4 = 1))",
        params![
            turn_id,
            session_id,
            before.state,
            before.version,
            after.state,
            after.version
        ],
    )?;
    if updated != 1 {
        return Err(StorageError::TurnConflict);
    }
    if matches!(after.state, "Cancelled" | "Completed" | "Failed") {
        // 终态无需保留可继续执行的正文，删除与终态事实放在同一事务。
        transaction.execute(
            "DELETE FROM checkpoints WHERE turn_id = ?1 AND checkpoint_id = (
                SELECT checkpoint_id FROM turns WHERE turn_id = ?1)",
            [turn_id],
        )?;
        transaction.execute(
            "UPDATE turns SET checkpoint_id = NULL WHERE turn_id = ?1",
            [turn_id],
        )?;
    }
    let queue_state = match after.state {
        "Cancelled" | "Completed" | "Failed" => after.state,
        "Admitted" => "Queued",
        _ => "Running",
    };
    transaction.execute(
        "UPDATE queue_entries SET state = ?3,
             consumed_at = CASE WHEN ?3 = 'Queued' THEN consumed_at
                            ELSE COALESCE(consumed_at, CURRENT_TIMESTAMP) END
         WHERE session_id = ?1 AND queue_entry_id = (
             SELECT queue_entry_id FROM turn_queue_links WHERE turn_id = ?2
             GROUP BY turn_id HAVING COUNT(*) = 1)",
        params![session_id, turn_id, queue_state],
    )?;
    let (payload, occurred_at): (String, String) = transaction.query_row(
        "SELECT json_patch(
                   json_object('turn_id', ?1, 'state', ?2, 'state_version', ?3),
                   json_object('output_message_id', ?4, 'model_error', json(?5))),
                strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        params![
            turn_id,
            after.state,
            after.version,
            output_message_id,
            model_error_json
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    append_event_to(
        transaction,
        &format!("{turn_id}:state:{}", after.version),
        session_id,
        Some(turn_id),
        event_type,
        1,
        Some(&payload),
        &format!("{:x}", Sha256::digest(payload.as_bytes())),
        None,
        &occurred_at,
    )?;
    Ok(())
}
