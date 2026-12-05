//! 把问答工具的事实变化写入会话存储。
//!
//! 工具本身只提出“发生了什么”，具体落库由这里完成：三条事实
//! （`QuestionAsked`、`QuestionReplied`、`QuestionRejected`）与对应的业务状态在
//! 同一个事务里提交，出口再把它们折叠成 `question.*` 事件。
//!
//! 写入结果会如实返回给工具：答复与拒绝在落库成功之前不会被确认，否则一次写入
//! 失败就会让用户提交的答案静默丢失。

use codeagent_plugin_session_management::storage::{NewQuestionRecord, SqliteStore, StorageError};
use codeagent_plugin_tool_ask_user::{
    PendingQuestion, QuestionPublisher, QuestionResultMetadata, QuestionStoreError,
};
use serde_json::{Value, json};

/// 以 SQLite 为事实来源的记录器。
pub struct SqliteQuestionPublisher {
    store: std::sync::Arc<SqliteStore>,
}

impl SqliteQuestionPublisher {
    pub fn new(store: std::sync::Arc<SqliteStore>) -> Self {
        Self { store }
    }
}

impl SqliteQuestionPublisher {
    /// 把存储错误翻译成工具能理解的两种结果。
    ///
    /// 存储层用 `NotFound` 表示“这条提问已经不在等待状态”（已被答复、拒绝，或所属
    /// 会话已删除）。这是终态，必须原样保留：客户端会得到 404，而不会把它当成暂时
    /// 故障去重试。其余错误才是真正的持久化故障。
    fn translate(error: StorageError) -> QuestionStoreError {
        match error {
            StorageError::NotFound(_) => QuestionStoreError::NotFound,
            _ => QuestionStoreError::Persistence,
        }
    }
}

impl QuestionPublisher for SqliteQuestionPublisher {
    fn asked(&self, pending: &PendingQuestion) -> Result<(), QuestionStoreError> {
        let questions_json = serde_json::to_string(&pending.questions)
            .map_err(|_| QuestionStoreError::Persistence)?;
        let tool = pending.tool.as_ref().map(|tool| {
            json!({
                "messageID": tool.message_id,
                "callID": tool.call_id,
            })
        });
        // 可选字段没有值时不写键：契约把它们声明为 `skip_serializing_if =
        // "Option::is_none"`，`json!` 会把 `None` 写成 `null`，严格解码的客户端会拒绝。
        let agent = pending.agent.as_ref().map(|agent| {
            let mut value = serde_json::Map::new();
            value.insert("id".into(), json!(agent.id));
            if let Some(name) = &agent.name {
                value.insert("name".into(), json!(name));
            }
            if let Some(color) = &agent.color {
                value.insert("color".into(), json!(color));
            }
            Value::Object(value)
        });
        let record = NewQuestionRecord {
            request_id: &pending.id,
            session_id: &pending.session_id,
            turn_id: pending.turn_id.as_deref(),
            owner_id: &pending.owner_id,
            directory: &pending.directory,
            questions_json: &questions_json,
            tool,
            agent,
        };
        self.store.record_question(record).map_err(Self::translate)
    }

    fn replied(
        &self,
        pending: &PendingQuestion,
        answers: &[Vec<String>],
        metadata: &QuestionResultMetadata,
    ) -> Result<(), QuestionStoreError> {
        // 元数据是结果的正式组成部分：它与事件负载一同落库，供 SDK 历史与会话导出读取。
        let metadata =
            serde_json::to_value(metadata).map_err(|_| QuestionStoreError::Persistence)?;
        self.store
            .reply_question(&pending.id, answers, &metadata)
            .map(|_| ())
            .map_err(Self::translate)
    }

    fn rejected(
        &self,
        pending: &PendingQuestion,
        reason: Option<&str>,
    ) -> Result<(), QuestionStoreError> {
        self.store
            .reject_question(&pending.id, reason)
            .map(|_| ())
            .map_err(Self::translate)
    }
}
