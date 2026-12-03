//! 从同一 SQLite 读视图装配当前输入、分支内历史和切点前的父分支消息。

use crate::storage::{
    SqliteStore, StorageError, StorageResult, StoredTurnExecution,
    profile_snapshots::read_turn_profile,
};
use agent_runtime_contracts::{
    TurnContextReadError, TurnContextReader, TurnContextRequest, TurnDispatchRequest,
    TurnExecutionContext, TurnProviderBinding,
};
use rusqlite::{OptionalExtension, Transaction, params};

#[cfg(test)]
#[path = "../../../tests/unit/storage/turn_runtime/context/tests.rs"]
mod tests;

/// 当前执行绑定及按提交顺序排列的历史。正文不进入诊断输出。
pub struct TurnConversation {
    pub execution: StoredTurnExecution,
    pub history: Vec<[String; 2]>,
    pub retry_budget_snapshot_json: Option<String>,
}

struct ConversationBinding {
    execution: StoredTurnExecution,
    branch_id: String,
    position: Option<i64>,
    retry_budget_snapshot_json: Option<String>,
}

impl SqliteStore {
    /// 保留当前输入，并按内核的 UTF-8 字节规则从最近消息对开始裁剪。
    pub fn load_turn_conversation(
        &self,
        turn_id: &str,
        max_context_bytes: usize,
    ) -> StorageResult<Option<TurnConversation>> {
        self.with_read_transaction(|transaction| {
            self.check_turn_schema(transaction)?;
            turn_binding(transaction, turn_id)?
                .map(|binding| conversation(transaction, binding, max_context_bytes))
                .transpose()
        })
    }
}

impl TurnContextReader for SqliteStore {
    fn check_execution_health(&self) -> Result<(), TurnContextReadError> {
        if self.runtime_fault().is_some() {
            return Err(TurnContextReadError::Unavailable);
        }
        Ok(())
    }

    fn read_context(
        &self,
        request: TurnContextRequest<'_>,
    ) -> Result<Option<TurnExecutionContext>, TurnContextReadError> {
        self.with_read_transaction(|transaction| {
            self.check_turn_schema(transaction)?;
            let Some(binding) = turn_binding(transaction, request.turn_id.as_str())? else {
                return Ok(Ok(None));
            };
            let execution = &binding.execution;
            // 在同一读事务内核验执行版本与归属，再读取可能包含父分支的历史。
            if execution.state != "Running"
                || request
                    .expected_state_version
                    .is_some_and(|version| version != execution.state_version)
            {
                return Ok(Err(TurnContextReadError::NotActive));
            }
            if !request.matches_scope(
                &execution.session_id,
                &execution.owner_id,
                &execution.workspace_id,
            ) {
                return Ok(Err(TurnContextReadError::ContextMismatch));
            }
            let profile = read_turn_profile(transaction, request.turn_id.as_str())?
                .map(|snapshot| snapshot.effective_json);
            let turn = conversation(transaction, binding, request.max_context_bytes)?;
            Ok(Ok(Some(TurnExecutionContext {
                session_id: turn.execution.session_id.into(),
                owner_id: turn.execution.owner_id.into(),
                workspace_id: turn.execution.workspace_id.into(),
                state_version: turn.execution.state_version,
                input: turn.execution.input,
                history: turn.history,
                retry_budget_snapshot_json: turn.retry_budget_snapshot_json,
                effective_profile_json: profile,
            })))
        })
        .map_err(|error| TurnContextReadError::Backend(Box::new(error)))?
    }

    fn read_dispatch_binding(
        &self,
        request: TurnDispatchRequest<'_>,
    ) -> Result<Option<TurnProviderBinding>, TurnContextReadError> {
        self.load_turn_provider_config(
            request.turn_id,
            request.session_id,
            request.expected_state_version,
        )
        .map_err(|error| match error {
            StorageError::TurnConflict => TurnContextReadError::NotActive,
            other => TurnContextReadError::Backend(Box::new(other)),
        })
    }
}

fn turn_binding(
    transaction: &Transaction<'_>,
    turn_id: &str,
) -> StorageResult<Option<ConversationBinding>> {
    Ok(transaction
        .query_row(CURRENT_TURN, [turn_id], |row| {
            Ok(ConversationBinding {
                execution: StoredTurnExecution {
                    session_id: row.get(0)?,
                    workspace_id: row.get(1)?,
                    owner_id: row.get(2)?,
                    state: row.get(3)?,
                    state_version: row.get(4)?,
                    input: row.get(5)?,
                },
                branch_id: row.get(6)?,
                position: row.get(7)?,
                retry_budget_snapshot_json: row.get(8)?,
            })
        })
        .optional()?)
}

fn conversation(
    transaction: &Transaction<'_>,
    binding: ConversationBinding,
    max_context_bytes: usize,
) -> StorageResult<TurnConversation> {
    let ConversationBinding {
        execution,
        branch_id,
        position,
        retry_budget_snapshot_json,
    } = binding;
    // 内核为每条消息计入一个字节的固定开销，当前输入超限由内核处理。
    let remaining = max_context_bytes.saturating_sub(execution.input.len().saturating_add(1));
    let history = if let Some(position) = position.filter(|_| {
        execution.state == "Running" && !execution.input.trim().is_empty() && remaining >= 2
    }) {
        previous_pairs(
            transaction,
            &execution.session_id,
            &branch_id,
            position,
            remaining,
        )?
    } else {
        // 旧记录若没有可确认的队列位置，仍能按原方式处理当前输入。
        Vec::new()
    };
    Ok(TurnConversation {
        execution,
        history,
        retry_budget_snapshot_json,
    })
}

fn previous_pairs(
    transaction: &Transaction<'_>,
    session_id: &str,
    branch_id: &str,
    before: i64,
    mut remaining: usize,
) -> StorageResult<Vec<[String; 2]>> {
    // JSON 字符串的转义最多将原 UTF-8 字节扩为六倍，另有首尾双引号。
    let encoded_limit = remaining.saturating_mul(6).saturating_add(2);
    let mut statement = transaction.prepare(PRIOR_TURNS)?;
    let mut rows = statement.query(params![
        session_id,
        branch_id,
        before,
        i64::try_from(remaining).unwrap_or(i64::MAX),
        i64::try_from(encoded_limit).unwrap_or(i64::MAX),
        i64::try_from(remaining / 2).unwrap_or(i64::MAX)
    ])?;
    let mut pairs = Vec::new();
    while remaining >= 2 {
        let Some(row) = rows.next()? else { break };
        let (Some(user), Some(encoded)) = (
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
        ) else {
            break;
        };
        let Ok(assistant) = serde_json::from_str::<String>(&encoded) else {
            // 旧输出可能包含结构化内容，纯文本模型仅消费可识别的完整文本对。
            continue;
        };
        let pair_size = user.len().saturating_add(assistant.len()).saturating_add(2);
        let Some(next_budget) = remaining.checked_sub(pair_size) else {
            break;
        };
        remaining = next_budget;
        pairs.push([user, assistant]);
    }
    pairs.reverse();
    Ok(pairs)
}

// 重试预算只来自当前执行版本的显式恢复回执，审批续跑读取自己的签名检查点。
const CURRENT_TURN: &str = "
    SELECT t.session_id, s.workspace_id, w.owner_id, t.state, t.state_version,
           m.content_json, t.branch_id,
           (SELECT CASE WHEN COUNT(*) = 1 THEN MIN(q.queue_sequence) END
            FROM turn_queue_links l JOIN queue_entries q ON q.queue_entry_id = l.queue_entry_id
            WHERE l.turn_id = t.turn_id AND q.session_id = t.session_id),
           CASE WHEN t.state = 'Running' AND EXISTS (
               SELECT 1 FROM turn_control_receipts c WHERE c.turn_id = t.turn_id
                   AND c.command = 'resume' AND c.resulting_version = t.state_version
                   AND c.resulting_state = 'Running'
           ) THEN t.budget_snapshot_json END
    FROM turns t
    JOIN sessions s ON s.session_id = t.session_id
    JOIN workspaces w ON w.workspace_id = s.workspace_id
    JOIN session_branches b ON b.branch_id = t.branch_id AND b.session_id = t.session_id
    JOIN messages m ON m.message_id = t.input_message_id AND m.role = 'user'
        AND m.session_id = t.session_id AND m.branch_id = t.branch_id
    WHERE t.turn_id = ?1 AND m.content_json IS NOT NULL";

// 切点必须早于子分支的创建事实，旧记录中的前向引用不能在之后获得父历史。
// 完成事实按已知版本解释，同一 Turn 下其他助手消息不会被当作最终回答。
const PRIOR_TURNS: &str = "
    WITH RECURSIVE visible_branches(branch_id, through_sequence) AS (
        VALUES (?2, NULL)
        UNION ALL
        SELECT child.parent_branch_id, cut.sequence
        FROM visible_branches visible
        JOIN session_branches child ON child.branch_id = visible.branch_id AND child.session_id = ?1
        JOIN session_branches parent ON parent.branch_id = child.parent_branch_id AND parent.session_id = ?1
        JOIN events cut ON cut.event_id = child.fork_event_id AND cut.session_id = ?1
            AND cut.event_version = 1 AND child.fork_event_id <> 'genesis'
        JOIN events created ON created.event_id = 'branch:' || child.branch_id || ':created'
            AND created.session_id = ?1 AND created.event_type = 'BranchCreated'
            AND created.event_version = 1 AND created.turn_id IS NULL
            AND created.sequence > cut.sequence
        LEFT JOIN turns anchor ON anchor.turn_id = cut.turn_id AND anchor.session_id = ?1
        WHERE (anchor.branch_id = parent.branch_id OR (cut.event_type = 'BranchCreated'
            AND cut.turn_id IS NULL AND cut.event_id = 'branch:' || parent.branch_id || ':created'))
            AND (visible.through_sequence IS NULL OR cut.sequence < visible.through_sequence)
    )
    SELECT CASE WHEN LENGTH(CAST(input.content_json AS BLOB)) <= ?4 THEN input.content_json END,
           CASE WHEN LENGTH(CAST(output.content_json AS BLOB)) <= ?5 THEN output.content_json END
    FROM turns t
    JOIN visible_branches visible ON visible.branch_id = t.branch_id
    JOIN turn_queue_links l ON l.turn_id = t.turn_id
    JOIN queue_entries q ON q.queue_entry_id = l.queue_entry_id AND q.session_id = t.session_id
    JOIN messages input ON input.message_id = t.input_message_id AND input.role = 'user'
        AND input.session_id = t.session_id AND input.branch_id = t.branch_id
    JOIN events completed ON completed.event_id = t.turn_id || ':state:' || t.state_version
        AND completed.turn_id = t.turn_id AND completed.session_id = t.session_id
        AND completed.event_type = 'TurnCompleted' AND completed.event_version = 1
    JOIN messages output ON output.message_id = CASE WHEN json_valid(completed.payload_json)
        THEN json_extract(completed.payload_json, '$.output_message_id') END
        AND output.role = 'assistant' AND output.turn_id = t.turn_id
        AND output.session_id = t.session_id AND output.branch_id = t.branch_id
    WHERE t.session_id = ?1 AND t.state = 'Completed'
        AND (visible.through_sequence IS NULL OR completed.sequence <= visible.through_sequence)
        AND q.queue_sequence < ?3
        AND input.content_json IS NOT NULL AND output.content_json IS NOT NULL
        AND (SELECT COUNT(*) FROM turn_queue_links WHERE turn_id = t.turn_id) = 1
    ORDER BY q.queue_sequence DESC
    LIMIT ?6";
