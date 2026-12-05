//! 问答请求的持久事实与生命周期事务。
//!
//! 挂起中的提问以进程内登记表为准，这里保存的是可供对账与历史回读的记录：
//! 提问本身、用户答复和收口理由。三个状态变化各自发布一条会话事实，SSE 层再
//! 把它们折叠成 `question.asked`、`question.replied` 与 `question.rejected`。

use crate::storage::{SqliteStore, StorageError, StorageResult, events::append_event_to};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// 问答请求的持久状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuestionState {
    Pending,
    Replied,
    Rejected,
    /// 进程重启后仍处于挂起状态的请求：会话已经不再等待，仅保留历史。
    Abandoned,
}

impl QuestionState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Replied => "replied",
            Self::Rejected => "rejected",
            Self::Abandoned => "abandoned",
        }
    }
}

/// 新登记的一次提问。
pub struct NewQuestionRecord<'a> {
    pub request_id: &'a str,
    pub session_id: &'a str,
    pub turn_id: Option<&'a str>,
    pub owner_id: &'a str,
    pub directory: &'a str,
    /// 题目数组的序列化结果，形状与 `question.asked` 的 `questions` 一致。
    pub questions_json: &'a str,
    pub tool: Option<Value>,
    pub agent: Option<Value>,
}

/// 收口前需要确认的最小事实：请求属于哪个会话与轮次，以及它当前的状态。
#[derive(Clone, Debug)]
pub(crate) struct StoredQuestion {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub state: String,
}

impl SqliteStore {
    /// 登记一次提问，并与 `QuestionAsked` 事实一同提交。
    pub fn record_question(&self, record: NewQuestionRecord<'_>) -> StorageResult<()> {
        self.with_immediate_write_transaction(|transaction| {
            let now = timestamp(transaction)?;
            transaction.execute(
                "INSERT INTO question_requests(request_id, session_id, turn_id, owner_id, directory, questions_json, tool_json, agent_json, state, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    record.request_id,
                    record.session_id,
                    record.turn_id,
                    record.owner_id,
                    record.directory,
                    record.questions_json,
                    record.tool.as_ref().map(Value::to_string),
                    record.agent.as_ref().map(Value::to_string),
                    QuestionState::Pending.as_str(),
                    now,
                ],
            )?;
            // 事件属性沿用契约的 snake_case 命名，与 `question.asked` 声明一致。
            // 契约把可缺省字段声明为 `skip_serializing_if = "Option::is_none"`：
            // 没有值时整个键不出现，而不是写成 `null`，否则严格解码的客户端会失败。
            let mut payload = serde_json::Map::new();
            payload.insert("id".into(), json!(record.request_id));
            payload.insert("sessionID".into(), json!(record.session_id));
            payload.insert(
                "questions".into(),
                serde_json::from_str::<Value>(record.questions_json)
                    .map_err(|_| StorageError::Conflict("question payload is not JSON".into()))?,
            );
            let agent = |key: &str| record.agent.as_ref().and_then(|agent| agent.get(key)).cloned();
            set_optional(&mut payload, "tool", record.tool.clone());
            set_optional(&mut payload, "agent_id", agent("id"));
            set_optional(&mut payload, "agent_name", agent("name"));
            set_optional(&mut payload, "agent_color", agent("color"));
            let payload = Value::Object(payload);
            fact(
                transaction,
                record.request_id,
                record.session_id,
                record.turn_id,
                "QuestionAsked",
                payload,
                &now,
            )
        })
    }

    /// 用户提交答案，并与 `QuestionReplied` 事实一同提交。
    ///
    /// `metadata` 是 `answers` 与 `annotations` 的结构化投影，供 SDK 历史与会话导出
    /// 读取；只有仍处于 `pending` 的请求可以被答复，第二次提交返回
    /// [`StorageError::NotFound`]，对应设计里“重复提交是终态”的约定。
    ///
    /// `answers` 是按题目顺序排列的字符串数组，直接作为 `question.replied` 事件的
    /// 负载；`metadata` 是模型可见结果的元数据投影，单独持久化。
    pub fn reply_question(
        &self,
        request_id: &str,
        answers: &[Vec<String>],
        metadata: &Value,
    ) -> StorageResult<String> {
        self.with_immediate_write_transaction(|transaction| {
            let record = require_pending(transaction, request_id)?;
            let now = timestamp(transaction)?;
            transaction.execute(
                "UPDATE question_requests SET state = ?2, metadata_json = ?3, settled_at = ?4 WHERE request_id = ?1",
                params![
                    request_id,
                    QuestionState::Replied.as_str(),
                    metadata.to_string(),
                    now
                ],
            )?;
            // 事件负载只放契约声明的三个字段；完整结果由 `metadata_json` 承载。
            let payload = json!({
                "sessionID": record.session_id,
                "requestID": request_id,
                "answers": answers,
            });
            fact(
                transaction,
                request_id,
                &record.session_id,
                record.turn_id.as_deref(),
                "QuestionReplied",
                payload,
                &now,
            )?;
            Ok(record.session_id)
        })
    }

    /// 用户拒绝或系统收口，并与 `QuestionRejected` 事实一同提交。
    pub fn reject_question(&self, request_id: &str, reason: Option<&str>) -> StorageResult<String> {
        self.with_immediate_write_transaction(|transaction| {
            let record = require_pending(transaction, request_id)?;
            let now = timestamp(transaction)?;
            transaction.execute(
                "UPDATE question_requests SET state = ?2, rejection_reason = ?3, settled_at = ?4 WHERE request_id = ?1",
                params![request_id, QuestionState::Rejected.as_str(), reason, now],
            )?;
            let mut payload = serde_json::Map::new();
            payload.insert("sessionID".into(), json!(record.session_id));
            payload.insert("requestID".into(), json!(request_id));
            set_optional(&mut payload, "reason", reason.map(|reason| json!(reason)));
            let payload = Value::Object(payload);
            fact(
                transaction,
                request_id,
                &record.session_id,
                record.turn_id.as_deref(),
                "QuestionRejected",
                payload,
                &now,
            )?;
            Ok(record.session_id)
        })
    }

    /// 一次性收口某个会话下全部挂起提问。
    ///
    /// 会话取消或删除时调用，保证每个问答流都拿到终态事件。
    pub fn reject_session_questions(&self, session_id: &str, reason: &str) -> StorageResult<u64> {
        self.with_immediate_write_transaction(|transaction| {
            reject_session_questions_in(transaction, session_id, reason)
        })
    }

    /// 重启对账：把所有仍然标记为挂起的请求改为已放弃。
    ///
    /// 进程内的等待者已经随进程消失，不能留下永远等待的卡片。
    pub fn abandon_pending_questions(&self) -> StorageResult<u64> {
        self.with_immediate_write_transaction(|transaction| {
            let now = timestamp(transaction)?;
            let changed = transaction.execute(
                "UPDATE question_requests SET state = ?1, settled_at = ?2 WHERE state = ?3",
                params![
                    QuestionState::Abandoned.as_str(),
                    now,
                    QuestionState::Pending.as_str()
                ],
            )?;
            Ok(changed as u64)
        })
    }
}

/// 在调用方事务内收口一个会话的全部挂起提问。
///
/// 会话删除时与删除本身同事务提交，避免出现“会话没了但问答还挂着”的中间态。
pub(super) fn reject_session_questions_in(
    transaction: &Transaction<'_>,
    session_id: &str,
    reason: &str,
) -> StorageResult<u64> {
    let mut statement = transaction.prepare(
        "SELECT request_id, turn_id FROM question_requests WHERE session_id = ?1 AND state = ?2",
    )?;
    let pending = statement
        .query_map(
            params![session_id, QuestionState::Pending.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(statement);
    let now = timestamp(transaction)?;
    for (request_id, turn_id) in &pending {
        transaction.execute(
            "UPDATE question_requests SET state = ?2, rejection_reason = ?3, settled_at = ?4 WHERE request_id = ?1",
            params![request_id, QuestionState::Rejected.as_str(), reason, now],
        )?;
        let payload = json!({
            "sessionID": session_id,
            "requestID": request_id,
            "reason": reason,
        });
        fact(
            transaction,
            request_id,
            session_id,
            turn_id.as_deref(),
            "QuestionRejected",
            payload,
            &now,
        )?;
    }
    Ok(pending.len() as u64)
}

/// 只有仍处于挂起状态的请求可以收口。
fn require_pending(
    transaction: &Transaction<'_>,
    request_id: &str,
) -> StorageResult<StoredQuestion> {
    transaction
        .query_row(
            "SELECT session_id, turn_id, state FROM question_requests WHERE request_id = ?1",
            params![request_id],
            |row| {
                Ok(StoredQuestion {
                    session_id: row.get(0)?,
                    turn_id: row.get(1)?,
                    state: row.get(2)?,
                })
            },
        )
        .optional()?
        .filter(|record| record.state == QuestionState::Pending.as_str())
        .ok_or_else(|| StorageError::NotFound("question".into()))
}

/// 写入一个可缺省的事件属性：没有值时不写键，与契约的
/// `skip_serializing_if = "Option::is_none"` 保持一致。
fn set_optional(payload: &mut serde_json::Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        payload.insert(key.to_owned(), value);
    }
}

/// 写一条问答事实。事件 ID 由资源与事实种类拼成，重放时保持稳定。
fn fact(
    transaction: &Transaction<'_>,
    request_id: &str,
    session_id: &str,
    turn_id: Option<&str>,
    kind: &str,
    payload: Value,
    now: &str,
) -> StorageResult<()> {
    let payload = payload.to_string();
    let digest = format!("{:x}", Sha256::digest(payload.as_bytes()));
    append_event_to(
        transaction,
        &format!("{request_id}:{kind}"),
        session_id,
        turn_id,
        kind,
        1,
        Some(&payload),
        &digest,
        None,
        now,
    )?;
    Ok(())
}

/// 事务内的统一时间戳：与其它事实模块保持同一份实现，时间由 SQLite 生成。
fn timestamp(transaction: &Transaction<'_>) -> StorageResult<String> {
    Ok(
        transaction.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
            row.get(0)
        })?,
    )
}
