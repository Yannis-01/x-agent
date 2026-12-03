//! 审批检查点及其 Turn 状态提交使用同一事务。

use crate::storage::{
    ApprovalBindingRecord, NewApprovalRequest, SqliteStore, StorageError, StorageResult, TurnWrite,
    approval_receipts::{
        has_committed_negative_in, record_pending_in, require_approved_in,
        require_linked_disposition,
    },
    turn_state::{write_transition, write_turn_and_promote},
};
use rusqlite::{OptionalExtension, Transaction, params};

const MAX_CHECKPOINT_BYTES: usize = 16 * 1024 * 1024;

mod renewal;
pub use renewal::{
    ApprovalRenewalCandidate, ApprovalRenewalCommand, ApprovalRenewalPage, ApprovalRenewalReceipt,
};

pub use authorization_and_approval_contracts::StoredApprovalCheckpoint;

impl SqliteStore {
    pub fn commit_approval_checkpoint(
        &self,
        change: TurnWrite<'_>,
        model_step: u32,
        sealed_json: &str,
    ) -> StorageResult<()> {
        self.commit_approval_waiting(change, model_step, sealed_json, None)
    }

    /// 可信宿主同时写入待审批记录和签名检查点，审批绑定必须由原授权上下文构造。
    pub fn commit_approval_checkpoint_with_request(
        &self,
        change: TurnWrite<'_>,
        model_step: u32,
        sealed_json: &str,
        approval: NewApprovalRequest<'_>,
    ) -> StorageResult<()> {
        if approval.binding.turn_id != change.turn_id
            || approval.binding.session_id != change.session_id
        {
            return Err(StorageError::TurnConflict);
        }
        self.commit_approval_waiting(change, model_step, sealed_json, Some(approval))
    }

    fn commit_approval_waiting(
        &self,
        change: TurnWrite<'_>,
        model_step: u32,
        sealed_json: &str,
        approval: Option<NewApprovalRequest<'_>>,
    ) -> StorageResult<()> {
        if !matches_edge(change, "Running", "WaitingApproval")
            || model_step == 0
            || sealed_json.is_empty()
            || sealed_json.len() > MAX_CHECKPOINT_BYTES
        {
            return Err(StorageError::TurnConflict);
        }
        let checkpoint_id = approval_checkpoint_id(change.turn_id, change.after.version);
        self.with_transaction(|transaction| {
            let previous: Option<String> = transaction.query_row(
                "SELECT checkpoint_id FROM turns WHERE turn_id = ?1 AND session_id = ?2
                    AND state = 'Running' AND state_version = ?3",
                params![change.turn_id, change.session_id, change.before.version],
                |row| row.get(0),
            ).optional()?.ok_or(StorageError::TurnConflict)?;
            // 再次等待时，只能替换恰好来自上一等待版本的已消费续跑标记。
            if let Some(previous) = &previous
                && Some(previous.as_str()) != change.before.version.checked_sub(1)
                    .map(|version| approval_checkpoint_id(change.turn_id, version)).as_deref()
            {
                return Err(StorageError::TurnConflict);
            }
            let inserted = transaction.execute(
                "INSERT INTO checkpoints
                    (checkpoint_id, turn_id, step, checkpoint_json, plugin_versions_json, created_at)
                 SELECT ?1, turn_id, ?2, ?3, plugin_versions_json, CURRENT_TIMESTAMP FROM turns
                 WHERE turn_id = ?4 AND session_id = ?5
                    AND state = 'Running' AND state_version = ?6 AND checkpoint_id IS ?7",
                params![checkpoint_id, model_step, sealed_json, change.turn_id, change.session_id, change.before.version, previous],
            )?;
            if inserted != 1 {
                return Err(StorageError::TurnConflict);
            }
            write_transition(transaction, change, "TurnWaitingApproval")?;
            if transaction.execute(
                "UPDATE turns SET checkpoint_id = ?2 WHERE turn_id = ?1",
                params![change.turn_id, checkpoint_id],
            )? != 1 {
                return Err(StorageError::TurnConflict);
            }
            if let Some(previous) = previous
                && transaction.execute(
                    "DELETE FROM checkpoints WHERE checkpoint_id = ?1 AND turn_id = ?2",
                    params![previous, change.turn_id],
                )? != 1
            {
                return Err(StorageError::TurnConflict);
            }
            if let Some(approval) = approval {
                // 此时的 Turn 已进入等待版本。审批和等待状态一起提交或一起回滚。
                record_pending_in(transaction, &approval)?;
                transaction.execute(
                    "INSERT INTO checkpoint_approval_links(checkpoint_id, approval_id) VALUES (?1, ?2)",
                    params![checkpoint_id, approval.binding.approval_id],
                )?;
            }
            Ok(())
        })
    }

    /// 只读取当前 WaitingApproval 版本直接引用的记录。
    pub fn load_approval_checkpoint(
        &self,
        turn_id: &str,
        expected_version: i64,
    ) -> StorageResult<Option<StoredApprovalCheckpoint>> {
        self.with_read_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT c.checkpoint_id, t.turn_id, t.session_id, s.workspace_id, w.owner_id,
                     t.state_version, c.checkpoint_json
                 FROM turns t
                 JOIN checkpoints c ON c.checkpoint_id = t.checkpoint_id AND c.turn_id = t.turn_id
                     AND c.plugin_versions_json = t.plugin_versions_json
                 JOIN sessions s ON s.session_id = t.session_id
                 JOIN workspaces w ON w.workspace_id = s.workspace_id
                 WHERE t.turn_id = ?1 AND t.state = 'WaitingApproval' AND t.state_version = ?2
                     AND length(CAST(c.checkpoint_json AS BLOB)) <= ?3",
                    params![turn_id, expected_version, MAX_CHECKPOINT_BYTES],
                    |row| {
                        Ok(StoredApprovalCheckpoint {
                            checkpoint_id: row.get(0)?,
                            turn_id: row.get(1)?,
                            session_id: row.get(2)?,
                            workspace_id: row.get(3)?,
                            owner_id: row.get(4)?,
                            waiting_version: row.get(5)?,
                            sealed_json: row.get(6)?,
                        })
                    },
                )
                .optional()?)
        })
    }

    /// 应用验签后提交续跑状态。只有刚验过的同一份记录可被消费一次。
    pub fn consume_approval_checkpoint(
        &self,
        change: TurnWrite<'_>,
        record: &StoredApprovalCheckpoint,
    ) -> StorageResult<()> {
        self.consume_checkpoint(change, record, None)
    }

    /// 可信宿主完成验签、权限和 Provider 核对后，在同一事务检查记录及持久批准。
    pub fn consume_approved_checkpoint(
        &self,
        change: TurnWrite<'_>,
        record: &StoredApprovalCheckpoint,
        approval: &ApprovalBindingRecord<'_>,
        now: u64,
    ) -> StorageResult<()> {
        self.consume_checkpoint(change, record, Some((approval, now)))
    }

    fn consume_checkpoint(
        &self,
        change: TurnWrite<'_>,
        record: &StoredApprovalCheckpoint,
        approval: Option<(&ApprovalBindingRecord<'_>, u64)>,
    ) -> StorageResult<()> {
        if !matches_edge(change, "WaitingApproval", "Running")
            || change.turn_id != record.turn_id
            || change.session_id != record.session_id
            || change.before.version != record.waiting_version
        {
            return Err(StorageError::TurnConflict);
        }
        self.with_transaction(|transaction| {
            if !matches_waiting_record(transaction, record)? {
                return Err(StorageError::TurnConflict);
            }
            let link: Option<String> = transaction
                .query_row(
                    "SELECT approval_id FROM checkpoint_approval_links WHERE checkpoint_id = ?1",
                    [&record.checkpoint_id],
                    |row| row.get(0),
                )
                .optional()?;
            match (link.as_deref(), approval) {
                (None, None) => {}
                (Some(id), Some((binding, now)))
                    if id == binding.approval_id
                        && binding.turn_id == record.turn_id
                        && binding.session_id == record.session_id
                        && binding.subject_id == record.owner_id =>
                {
                    require_approved_in(transaction, binding, record.waiting_version, now)?;
                }
                _ => return Err(StorageError::TurnConflict),
            }
            let updated = transaction.execute(
                "UPDATE turns SET checkpoint_id = NULL
                 WHERE turn_id = ?1",
                [&record.turn_id],
            )?;
            if updated != 1 {
                return Err(StorageError::TurnConflict);
            }
            write_transition(transaction, change, "TurnApprovalResumed")?;
            // 检查点在新版本不可再次消费，但仍标记已经进入续跑。
            // 进程此刻中断时，自动启动和普通恢复不会从用户输入重播旧步骤。
            if transaction.execute(
                "UPDATE turns SET checkpoint_id = ?1 WHERE turn_id = ?2
                    AND state = 'Running' AND state_version = ?3 AND checkpoint_id IS NULL",
                params![record.checkpoint_id, record.turn_id, change.after.version],
            )? != 1
            {
                return Err(StorageError::TurnConflict);
            }
            Ok(())
        })
    }

    /// 暂停前重新核对验签过的同一份记录，保留检查点防止普通续跑重新执行旧步骤。
    pub fn suspend_expired_approval(
        &self,
        change: TurnWrite<'_>,
        record: &StoredApprovalCheckpoint,
    ) -> StorageResult<()> {
        if !matches_edge(change, "WaitingApproval", "Suspended")
            || change.turn_id != record.turn_id
            || change.session_id != record.session_id
            || change.before.version != record.waiting_version
        {
            return Err(StorageError::TurnConflict);
        }
        self.with_transaction(|transaction| {
            if !matches_waiting_record(transaction, record)?
                || has_committed_negative_in(transaction, record)?
            {
                return Err(StorageError::TurnConflict);
            }
            write_transition(transaction, change, "TurnApprovalExpired")
        })
    }
}

impl SqliteStore {
    /// 同时校验等待版本及决定。在拒绝时原子结束 Turn，在到期时保留恢复标记。
    pub fn close_linked_approval_checkpoint(
        &self,
        change: TurnWrite<'_>,
        record: &StoredApprovalCheckpoint,
        binding: &ApprovalBindingRecord<'_>,
        disposition: crate::storage::LinkedApprovalState,
        promotion: Option<TurnWrite<'_>>,
    ) -> StorageResult<()> {
        use crate::storage::LinkedApprovalState::{Approved, Cancelled, Denied, Expired};
        let (after, fact) = match disposition {
            Denied => ("Cancelled", "TurnApprovalDenied"),
            Cancelled => ("Cancelled", "TurnApprovalCancelled"),
            Expired if promotion.is_none() => ("Suspended", "TurnApprovalExpired"),
            Approved | Expired => return Err(StorageError::TurnConflict),
        };
        if !matches_edge(change, "WaitingApproval", after)
            || change.turn_id != record.turn_id
            || change.session_id != record.session_id
            || change.before.version != record.waiting_version
            || binding.turn_id != record.turn_id
            || binding.session_id != record.session_id
            || binding.subject_id != record.owner_id
        {
            return Err(StorageError::TurnConflict);
        }
        self.with_transaction(|transaction| {
            let linked: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM checkpoint_approval_links
                  WHERE checkpoint_id = ?1 AND approval_id = ?2)",
                params![record.checkpoint_id, binding.approval_id],
                |row| row.get(0),
            )?;
            if !linked || !matches_waiting_record(transaction, record)? {
                return Err(StorageError::TurnConflict);
            }
            require_linked_disposition(transaction, binding, record.waiting_version, disposition)?;
            write_turn_and_promote(transaction, change, promotion, fact)
        })
    }
}

fn matches_waiting_record(
    transaction: &Transaction<'_>,
    record: &StoredApprovalCheckpoint,
) -> StorageResult<bool> {
    Ok(transaction.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM turns t
            JOIN checkpoints c ON c.checkpoint_id = t.checkpoint_id AND c.turn_id = t.turn_id
              AND c.plugin_versions_json = t.plugin_versions_json
            JOIN sessions s ON s.session_id = t.session_id
            JOIN workspaces w ON w.workspace_id = s.workspace_id
            WHERE t.turn_id = ?1 AND t.session_id = ?2
              AND t.state = 'WaitingApproval' AND t.state_version = ?3
              AND c.checkpoint_id = ?4 AND c.checkpoint_json = ?5
              AND s.workspace_id = ?6 AND w.owner_id = ?7
        )",
        params![
            record.turn_id,
            record.session_id,
            record.waiting_version,
            record.checkpoint_id,
            record.sealed_json,
            record.workspace_id,
            record.owner_id,
        ],
        |row| row.get(0),
    )?)
}

fn matches_edge(change: TurnWrite<'_>, from: &str, to: &str) -> bool {
    change.before.state == from
        && change.after.state == to
        && change.before.version.checked_add(1) == Some(change.after.version)
}

fn approval_checkpoint_id(turn_id: &str, version: i64) -> String {
    format!("{turn_id}:approval-checkpoint:{version}")
}
