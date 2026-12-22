//! 回退的 token 补偿：把回退前视图的累计用量追加为转录条目。
//!
//! 回退会截断会话视图，被移除消息的用量随之离开视图；若不补偿，会话累计用量会凭空下降，
//! 上下文计量与配额统计都会偏小。设计（AR-SR-09）要求回退在返回前追加一条
//! `session-tokens-accumulated` 条目，携带回退前视图全部消息的用量之和。
//!
//! 追加失败只记 warn：补偿是计量精度修正，不能把已经成功的回退改判为失败。

use context_management_contracts::session::MessageExt;
use std::sync::Arc;

use context_management_contracts::SessionId;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::Message;
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::{
    EntryBase, EntryInput, SessionTokensAccumulatedEntry, TranscriptError,
};

use super::session_revert::LOG_TARGET;

/// 单条消息计入累计用量的 token 数：输入、输出与两侧缓存用量之和。
fn message_tokens(usage: &NormalizedTokenUsage) -> u64 {
    usage
        .input_tokens
        .saturating_add(usage.output_tokens)
        .saturating_add(usage.cache_creation_input_tokens)
        .saturating_add(usage.cache_read_input_tokens)
}

/// 回退前视图的累计用量：所有带用量的消息之和（饱和累加，避免溢出回绕）。
pub(crate) fn accumulated_tokens(messages: &[Message]) -> u64 {
    messages.iter().fold(0_u64, |total, message| {
        message
            .conversation()
            .and_then(|body| body.usage.as_ref())
            .map_or(total, |usage| total.saturating_add(message_tokens(usage)))
    })
}

/// 追加 `session-tokens-accumulated` 条目；失败只 warn。
pub(crate) async fn append_accumulated_tokens(
    transcript: &Arc<TranscriptService>,
    session_id: &SessionId,
    accumulated_tokens: u64,
) {
    let entry = EntryInput::SessionTokensAccumulated(SessionTokensAccumulatedEntry {
        base: EntryBase {
            session_id: session_id.as_str().to_owned(),
        },
        accumulated_tokens,
    });
    if let Err(error) = transcript
        .api
        .append_entry(session_id, entry, None, None)
        .await
    {
        agent_telemetry::event!(
            Warn,
            "session_revert_token_compensation_failed",
            session_id = session_id.as_str(),
        );
        tracing::warn!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            accumulated_tokens,
            error_kind = transcript_error_kind(&error),
            "session_revert_token_compensation_failed"
        );
    }
}

/// 日志用的转录错误类别：只记类别，不记后端内部消息。
fn transcript_error_kind(error: &TranscriptError) -> &'static str {
    match error {
        TranscriptError::StaleRevision { .. } => "stale_revision",
        TranscriptError::DeleteFenced { .. } => "delete_fenced",
        TranscriptError::BackendUnavailable { .. } => "backend_unavailable",
        TranscriptError::IoError { .. } => "io",
        TranscriptError::BackendError { .. } => "backend",
    }
}
