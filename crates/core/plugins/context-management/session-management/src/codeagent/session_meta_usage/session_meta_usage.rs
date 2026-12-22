//! `session-meta-usage` 的核心：订阅会话用量更新，首轮写入静态上下文开销。
//!
//! 静态上下文开销（`static_usage`）是 system prompt、工具定义等不随消息变化的部分。
//! 首个用量事件对应的 prompt 中只有一条对话消息时，用真实 API 输入总量减去该消息的本地
//! 估算，写入会话元数据 `(session-meta-usage, static_usage)`；压缩/区间压缩在没有可用锚点时
//! 用它加上摘要 token 推导压缩后的上下文用量。

use std::sync::Arc;

use context_management_contracts::context::NormalizedTokenUsage;
use context_management_contracts::context::context_usage::ContextUsage;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::session::session_meta::{MetaValue, SetSessionMetaParams};
use context_management_contracts::session::{Message, MessageExt};
use cordis_plugin_sdk::Context;
use core_contracts::SessionId;

use crate::codeagent::model_service;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_meta_usage";

/// 写入方插件名。
pub const USAGE_PLUGIN_NAME: &str = "session-meta-usage";
/// 静态上下文开销字段名。
pub const STATIC_USAGE: &str = "static_usage";

/// 从元数据值解析静态上下文开销。
pub fn parse_static_usage(value: &MetaValue) -> Option<u64> {
    value.as_u64()
}

/// 读取会话已记录的静态上下文开销；缺失、不可解析或读取失败返回 `None`。
pub async fn read_static_usage(meta: &SessionMetaService, session_id: &SessionId) -> Option<u64> {
    meta.api
        .get_session_meta(session_id, USAGE_PLUGIN_NAME, STATIC_USAGE)
        .await
        .ok()
        .flatten()
        .and_then(|value| parse_static_usage(&value))
}

/// 首轮提示词切分：找到最新一条有效助手 usage，并确认它之前的对话消息只有一条。
///
/// 流式回复按内容块拆成多条 assistant 记录时共用同一条消息标识（usage 记在最后一块），
/// 这些同响应记录都属于本轮回复，不计入 prompt；附件（如日期提醒）与扩展消息不算对话消息，
/// 但仍参与本地 token 估算；压缩边界、系统消息等非对话条目也保留在估算切片里。
fn first_turn_prompt(messages: &[Message]) -> Option<&[Message]> {
    let anchor = messages.iter().rposition(|message| {
        message.conversation().is_some_and(|body| {
            matches!(message, Message::Assistant(_))
                && !body.synthesized
                && !body.is_api_error
                && body
                    .usage
                    .is_some_and(|usage| usage != NormalizedTokenUsage::default())
        })
    })?;
    let anchor_id = &messages[anchor].head().id;
    let anchor_response = messages[anchor]
        .conversation()
        .and_then(|body| body.model_response_id.as_deref());
    let mut prompt_end = anchor;
    while prompt_end > 0 {
        let prior = &messages[prompt_end - 1];
        let same_response = matches!(prior, Message::Assistant(_))
            && (prior.head().id == *anchor_id
                || anchor_response.is_some_and(|response| {
                    prior
                        .conversation()
                        .and_then(|body| body.model_response_id.as_deref())
                        == Some(response)
                }));
        if !same_response {
            break;
        }
        prompt_end -= 1;
    }
    let conversation_count = messages[..prompt_end]
        .iter()
        .filter(|message| {
            matches!(
                message,
                Message::User(_) | Message::Assistant(_) | Message::Tool(_)
            )
        })
        .count();
    (conversation_count == 1).then(|| &messages[..prompt_end])
}

/// 由用量快照与提示词估算计算静态上下文开销。
fn static_usage_of(usage: &ContextUsage, estimated_prompt_tokens: u64) -> u64 {
    usage
        .input_usage
        .saturating_add(usage.cache_usage)
        .saturating_sub(estimated_prompt_tokens)
}

/// 会话元数据用量写入组件。
#[derive(Clone)]
pub struct SessionMetaUsage {
    meta: Arc<SessionMetaService>,
    sessions: Arc<SessionService>,
    meter: Option<Arc<ContextTokenMeterService>>,
    root: Context,
}

impl SessionMetaUsage {
    /// 建立组件；模型与工具开销由根访问视图在调用时解析。
    pub fn new(
        meta: Arc<SessionMetaService>,
        sessions: Arc<SessionService>,
        meter: Option<Arc<ContextTokenMeterService>>,
        root: Context,
    ) -> Self {
        Self {
            meta,
            sessions,
            meter,
            root,
        }
    }

    /// 会话用量更新：仅首轮且尚未记录时写入 `static_usage`。
    pub async fn on_usage_updated(&self, session_id: &SessionId, usage: &ContextUsage) {
        match self
            .meta
            .api
            .get_session_meta(session_id, USAGE_PLUGIN_NAME, STATIC_USAGE)
            .await
        {
            Ok(Some(value)) if !value.is_null() => return,
            Ok(_) => {}
            Err(error) => {
                agent_telemetry::event!(
                    Debug,
                    "session_static_usage_read_failed",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = crate::diagnostics::meta_error_type(&error),
                    "session_static_usage_read_failed"
                );
                return;
            }
        }
        let Ok(view) = self.sessions.api.get_session_messages(session_id, None) else {
            return;
        };
        let Some(prompt) = first_turn_prompt(&view.messages) else {
            return;
        };
        let Some(meter) = &self.meter else {
            agent_telemetry::event!(
                Debug,
                "session_static_usage_skipped",
                session_id = &session_id,
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                reason = "meter_unavailable",
                "session_static_usage_skipped"
            );
            return;
        };
        let Some(model) = model_service::session_model_or_transcript(&self.root, session_id).await
        else {
            agent_telemetry::event!(
                Debug,
                "session_static_usage_skipped",
                session_id = &session_id,
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                reason = "model_unavailable",
                "session_static_usage_skipped"
            );
            return;
        };
        let estimated_prompt = match meter.api.estimate_messages(prompt, &model) {
            Ok(tokens) => tokens,
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "session_static_usage_estimate_failed",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "token_estimate",
                    "session_static_usage_estimate_failed"
                );
                return;
            }
        };
        let static_usage = static_usage_of(usage, estimated_prompt);
        let params = SetSessionMetaParams {
            session_id: session_id.clone(),
            plugin_name: USAGE_PLUGIN_NAME.to_owned(),
            name: STATIC_USAGE.to_owned(),
            value: serde_json::json!(static_usage),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        };
        if let Err(error) = self.meta.api.set_session_meta(params).await {
            agent_telemetry::event!(
                Warn,
                "session_static_usage_write_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "error.type" = crate::diagnostics::meta_error_type(&error),
                "session_static_usage_write_failed"
            );
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_meta_usage/tests.rs"]
mod tests;
