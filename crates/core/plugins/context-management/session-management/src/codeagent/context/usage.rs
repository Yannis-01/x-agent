//! 轮尾用量：本轮出现新的 API usage 时，把它与包含新消息的上下文估算发布成 `session-management/context/usage`。

use agent_runtime_contracts::TurnAdmissionScope;
use context_management_contracts::context::context_usage::{ContextUsage, ContextUsageEvent};
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{Message, MessageId};
use model_access_contracts::ModelSelectionBackend;
use model_selection_contracts::services::ModelSelector;

use super::*;
use crate::codeagent::context_token_meter::ContextTokenMeter;
use crate::codeagent::event_envelope::public_envelope_for;

impl Context {
    /// 当前上下文里最新的 usage 锚点，口径与计量服务的回溯一致：压缩边界之前的历史不属于
    /// 当前上下文，回溯到边界即停止。会话消息不可读时没有锚点。
    pub fn usage_anchor(&self, session_id: &SessionId) -> Option<MessageId> {
        let view = self.inner.messages(session_id, None).ok()?;
        latest_usage_anchor(&view.messages)
    }

    /// 轮次结束处理器：读取会话消息、最近一次 API usage、上下文估算与模型窗口后发布
    /// `session-management/context/usage`。
    ///
    /// `anchor_at_start` 是本轮开始时的用量锚点（开始时没有锚点就是 `None`）。只发布本轮新
    /// 出现的锚点：最新锚点与开始时相同，说明本轮没有新的模型用量，不把上一轮的用量再发
    /// 一次。计量服务缺席或压缩之后还没有 API usage 时不发布：没有真实用量就没有可对外
    /// 表达的数值，不发全零通知。模型解析失败时 `estimate_total_usage` 退回最近一次 API
    /// usage 的合计，不伪造新增消息的估算；窗口上限也按会话当前模型解析，客户端要两者都
    /// 有才能算出占用比例。
    pub async fn publish_usage(&self, session_id: &SessionId, anchor_at_start: Option<MessageId>) {
        let inner = &self.inner;
        let Some(meter) = inner.meter() else {
            return;
        };
        let view = match inner.messages(session_id, None) {
            Ok(view) => view,
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "context_usage_messages_unavailable",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "session_read",
                    "context_usage_messages_unavailable"
                );
                return;
            }
        };
        if latest_usage_anchor(&view.messages) == anchor_at_start {
            return;
        }
        let usage = match meter.api.get_last_api_usage(session_id, &view.messages) {
            Ok(Some(usage)) => usage,
            Ok(None) => return,
            Err(_) => {
                log_meter_error("context_usage_unavailable", session_id);
                return;
            }
        };
        let model = inner.run.get::<ModelSelector>().ok().and_then(|selector| {
            selector
                .call(|selector, _| {
                    selector.current(session_id.as_str(), TurnAdmissionScope::Launcher)
                })
                .ok()
                .and_then(Result::ok)
                .map(|choice| choice.model)
        });
        // 真实用量合计：没有可用模型时无法估算新增消息，取最近一次 API usage 的总和作为兜底。
        let total_usage = usage
            .input_tokens
            .saturating_add(usage.output_tokens)
            .saturating_add(usage.cache_creation_input_tokens)
            .saturating_add(usage.cache_read_input_tokens);
        // 目录读取是异步的：先解析出模型再取清单，闭包里不能等待。
        let estimate_total_usage = match model.as_ref() {
            Some(model) => {
                let tools = inner.tools(session_id, None, model).await;
                meter
                    .api
                    .get_token(session_id, &view.messages, &tools, model, false)
                    .ok()
            }
            None => None,
        }
        .unwrap_or(total_usage);
        // 窗口上限与会话当前模型绑定：模型没解析出来时交给窗口查询自己按会话解析。
        let window_model = model.clone().unwrap_or(ModelRef {
            provider_id: None,
            model_id: String::new(),
        });
        let context_window =
            crate::codeagent::model_service::window_limits(&inner.run, session_id, &window_model)
                .await
                .context_window;
        let payload = ContextUsage {
            input_usage: usage.input_tokens,
            output_usage: usage.output_tokens,
            cache_usage: usage
                .cache_creation_input_tokens
                .saturating_add(usage.cache_read_input_tokens),
            estimate_total_usage,
            context_window,
        };
        // 会话的目录与父子关系在构造信封前取好写进外层标签：客户端把用量测量绑定到工作区
        // 需要目录，父会话事实让合并这条 `session.updated` 的客户端不把父子关系覆盖成未知。
        // 会话没登记过事实时标签为空，读侧按无目录输出（客户端丢弃这条测量，与旧投影一致）。
        let tags = self
            .public_facts(session_id)
            .map(|facts| {
                context_management_contracts::build_session_facts_tags(
                    Some(facts.directory.as_str()),
                    None,
                    facts.parent_session_id.as_deref(),
                    facts.parent_type.as_deref(),
                )
            })
            .unwrap_or_default();
        if let Err(_publish) = inner.run.context().emit::<ContextUsageEvent>(
            public_envelope_for::<ContextUsageEvent, _>(session_id, payload).with_tags(tags),
        ) {
            agent_telemetry::event!(
                Warn,
                "context_usage_publish_failed",
                session_id = &session_id
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "error.type" = "publish",
                "context_usage_publish_failed"
            );
        }
    }
}

/// 最新的 usage 锚点。
fn latest_usage_anchor(messages: &[Message]) -> Option<MessageId> {
    for message in messages.iter().rev() {
        if matches!(message, Message::CompactBoundary(_)) {
            return None;
        }
        if ContextTokenMeter::is_usage_anchor(message) {
            return Some(message.head().id.clone());
        }
    }
    None
}
