//! 展示视角的消息读取：与模型视图分开的一份数据。
//!
//! `/session/{id}/message` 回答的是「这次会话里写过什么」，`showPreCompactMessages` 打开时
//! 压缩前的消息也要在；模型视图（`get_session_messages`，也就是 `get_request_context` 组装
//! 上下文用的 message view）永远按压缩后的正常消息列表演算。两者不是同一份数据，所以这里
//! 不经过会话的消息日志，直接从转录按「压缩不执行消息替换」读一遍。

use context_management_contracts::session::{Message, MessageExt, SessionError};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::{ReadParams, TranscriptError, TranscriptTarget};
use core_contracts::SessionId;

use super::codec::{Projected, project};
use super::ids::legacy_message_id;
use super::replay::{ReplayOptions, replay_view};
use super::session::map_session_error;

/// 读压缩前的全量消息：`compact` op 不替换它覆盖的区间，压缩边界与摘要插在区间之后。
///
/// 目标定位与恢复一致：给出父会话断言时只在父会话目录的 `subagents/` 下找，否则按会话 ID
/// 两级定位。会话从未落盘（没有历史）按 `NotFound` 返回，由调用方决定降级。
pub(crate) async fn pre_compact_messages(
    transcript: &TranscriptService,
    session_id: &SessionId,
    parent_session_id: Option<&SessionId>,
) -> Result<Vec<Message>, SessionError> {
    // 父子关系由落点直接给出：给出断言就只认该父会话目录下的那一份文件。
    let target = match parent_session_id {
        Some(parent) => TranscriptTarget::SubSession {
            session_id: session_id.clone(),
            parent_session_id: parent.clone(),
        },
        None => TranscriptTarget::Session(session_id.clone()),
    };
    let params = ReadParams::default();
    let records = match transcript.api.read_events(&target, &params).await {
        Ok(records) => records,
        Err(TranscriptError::BackendUnavailable { .. }) => return Err(SessionError::NotFound),
        Err(error) => return Err(map_session_error(error)),
    };
    // 转录端口对不存在的会话返回空记录：空结果不能当作「存在但没有消息」，否则展示视角
    // 会把已删除/从未存在的会话读成 200 空列表。判定失败（后端故障）原样返回。
    if records.is_empty() {
        let exists = transcript
            .api
            .session_exists(session_id)
            .await
            .map_err(map_session_error)?;
        if !exists {
            return Err(SessionError::NotFound);
        }
    }
    // 展示视角固定「压缩不执行消息替换」：按压缩前的全量视图重放。
    let records = replay_view(
        &records,
        &ReplayOptions {
            keep_pre_compact: true,
            ..ReplayOptions::default()
        },
    );
    let mut index = 0;
    let mut messages = Vec::with_capacity(records.len());
    for record in &records {
        let Projected::Message(mut message) = project(&record.entry) else {
            continue;
        };
        index += 1;
        if message.head().id.0.is_empty() {
            message.head_mut().id = legacy_message_id(session_id, index);
        }
        messages.push(message);
    }
    Ok(messages)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/display/tests.rs"]
mod tests;
