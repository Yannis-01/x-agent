//! 一个 Agent Run 独占一份恢复状态。只保存请求标识、计数和预算，不缓存消息或工具参数。
//! pre 绑定本轮请求，主调用终态登记恢复建议，continuation 消费一次后由 Loop 开下一轮。

use agent_runtime_contracts::{
    execution_and_scheduling::Continuation,
    services::execution_and_scheduling::events::LoopLlmRequestView,
};
use core_contracts::{
    CallContext, ErrorCategory, ModelCapabilities, ModelFailure, RequestId, TurnId,
};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    CallControls, Chunk, ChunkStream, ContentBlock, EffortValue, ModelReply, StopReason,
    ThinkingConfig,
};
use std::sync::{Arc, Mutex};

const ESCALATED_MAX_TOKENS: u64 = 64_000;
const MAX_CONTINUATIONS: u8 = 3;
const MAX_EMPTY_RETRIES: u8 = 2;
const MAX_THINKING_RETRIES: u8 = 2;

#[cfg(test)]
#[path = "../tests/unit/output_recovery.rs"]
mod tests;

#[derive(Default)]
pub(crate) struct OutputRecovery(Mutex<State>);

#[derive(Default)]
struct State {
    current: Option<Request>,
    next: Option<Budget>,
}

struct Request {
    turn: TurnId,
    id: RequestId,
    budget: Budget,
    pending: Option<Action>,
}

pub(crate) struct BoundRecovery {
    recovery: Arc<OutputRecovery>,
    turn: TurnId,
    request: RequestId,
    reduce_effort: bool,
}

#[derive(Default)]
struct Budget {
    retries: u8,
    continuations: u8,
    thinking_retries: u8,
    reduce_effort: bool,
    output_limit: Option<u64>,
}

enum Action {
    RetryEmpty,
    ContinueText,
    RegenerateTool,
    RequestAnswer,
}

impl OutputRecovery {
    pub(crate) fn begin(&self, turn: TurnId, request: &mut LoopLlmRequestView) {
        let mut state = self.0.lock().unwrap();
        let mut budget = state.next.take().unwrap_or_default();
        // 显式覆盖优先；仅让上一轮已请求的恢复改变本次调用的上限。
        budget.output_limit = request.options.max_output_tokens.or(budget.output_limit);
        request.options.max_output_tokens = budget.output_limit;
        state.current = Some(Request {
            turn,
            id: request.request_id.clone(),
            budget,
            pending: None,
        });
    }

    // Runtime 在 pre 之前 bind。此时请求仍是 Prepared，CallContext 的请求号暂用 RunId。
    // 在 prepare_call（pre 之后）冻结本轮的真实标识，迟到的流不能借用后续轮次的状态。
    pub(crate) fn bind(self: &Arc<Self>, context: &CallContext) -> Option<BoundRecovery> {
        let state = self.0.lock().unwrap();
        let current = state.current.as_ref()?;
        let runtime_fallback = context.subject_id.as_str() == "agent_runtime"
            && context.request_id.as_str() == context.trace_id.as_str()
            && context.run_id.is_none();
        if !runtime_fallback && current.id != context.request_id {
            return None;
        }
        Some(BoundRecovery {
            recovery: self.clone(),
            turn: current.turn.clone(),
            request: current.id.clone(),
            reduce_effort: current.budget.reduce_effort,
        })
    }
}

impl BoundRecovery {
    /// 只调整本次支持推理档位的请求。关闭思考或没有可降低的档位时保留原参数。
    pub(crate) fn adjust_effort(
        &self,
        caps: &ModelCapabilities,
        controls: &mut CallControls,
        preference: &mut Option<EffortValue>,
    ) {
        if self.reduce_effort
            && caps.protocol.thinking == core_contracts::ThinkingSupport::Adaptive
            && controls.thinking != Some(ThinkingConfig::Disabled)
            && let Some(effort) = preference.as_mut().or(controls.effort_value.as_mut())
            && matches!(effort.0.as_str(), "medium" | "high" | "xhigh")
        {
            effort.0 = "low".into();
        }
    }

    pub(crate) fn observe(
        self,
        capabilities: &ModelCapabilities,
        source: ChunkStream,
    ) -> ChunkStream {
        let maximum = capabilities
            .max_output_tokens
            .map(u64::from)
            .unwrap_or(u64::MAX);
        let window = capabilities.context_window.map(u64::from);
        let mut tool = false;
        Box::pin(source.map(move |chunk| {
            match &chunk {
                Chunk::Start(_) => tool = false,
                Chunk::ToolCallDelta { .. } => tool = true,
                Chunk::Extension { kind, .. }
                    if kind == agent_model_inference_support::tools::TRUNCATED_TOOL_CALL =>
                {
                    tool = true
                }
                Chunk::Finish(Ok(reply)) if reply.finish == StopReason::MaxTokens => {
                    let retry_empty = !crate::env_access::empty_retry_disabled();
                    let mut state = self.recovery.0.lock().unwrap();
                    if let Some(current) = state
                        .current
                        .as_mut()
                        .filter(|c| c.id == self.request && c.turn == self.turn)
                        && !current.plan(reply, tool, maximum, window, retry_empty)
                    {
                        // 不再有恢复机会时必须让 Loop 失败，避免把截断标成正常完成。
                        let failure = ModelFailure::from(ErrorCategory::ResourceExhausted)
                            .with_usage(Some(reply.usage));
                        return Chunk::Finish(Err(failure.into()));
                    }
                }
                _ => {}
            }
            chunk
        }))
    }
}

impl OutputRecovery {
    pub(crate) fn continuation(&self, turn: &TurnId) -> Option<Continuation> {
        let mut state = self.0.lock().unwrap();
        let current = state.current.as_ref()?;
        if current.turn != *turn {
            return None;
        }
        let (reason, input) = match current.pending.as_ref()? {
            Action::RetryEmpty => ("empty_output", None),
            Action::ContinueText => (
                "output_token_limit",
                Some("请从上次中断处继续，不要重复已经完成的内容。"),
            ),
            Action::RegenerateTool => (
                "truncated_tool_call",
                Some(
                    "上一轮工具调用因输出长度限制未执行。请重新生成完整的工具调用，将较大的操作拆分到多轮，不要重复已执行的操作。",
                ),
            ),
            Action::RequestAnswer => (
                "thinking_only",
                Some("请直接给出回答或完整的工具调用，不要重复思考过程。"),
            ),
        };
        state.next = state.current.take().map(|request| request.budget);
        Some(Continuation {
            is_continue: true,
            source: "cac-llm".into(),
            reason: reason.into(),
            input: input.map(str::to_owned),
        })
    }
}

impl Request {
    fn plan(
        &mut self,
        reply: &ModelReply,
        tool: bool,
        maximum: u64,
        window: Option<u64>,
        retry_empty: bool,
    ) -> bool {
        // 完整工具块由 Loop 调度，禁止自动重放已有副作用的调用。
        if reply
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
        {
            return false;
        }
        let has_text = reply.content.iter().any(
            |block| matches!(block, ContentBlock::Text { text, .. } if !text.trim().is_empty()),
        );
        let thinking_only = !tool
            && !has_text
            && reply.content.iter().any(|block| {
                matches!(block, ContentBlock::Thinking { thinking, .. } if !thinking.is_empty())
                    || matches!(block, ContentBlock::RedactedThinking { .. })
            });
        if !tool && !has_text && !thinking_only {
            if self.budget.retries >= MAX_EMPTY_RETRIES || !retry_empty {
                return false;
            }
            self.budget.retries += 1;
            self.pending = Some(Action::RetryEmpty);
            return true;
        }
        // 上一轮已用量是续写上下文的估计值。确切的调用限制仍由接入层校验。
        let remaining = window.map_or(u64::MAX, |size| {
            size.saturating_sub(reply.usage.input_tokens)
                .saturating_sub(reply.usage.output_tokens)
        });
        let limit = self
            .budget
            .output_limit
            .unwrap_or(ESCALATED_MAX_TOKENS)
            .min(maximum)
            .min(remaining);
        if limit == 0 {
            return false;
        }
        self.budget.output_limit = Some(limit);
        self.budget.reduce_effort = thinking_only;
        self.pending = Some(if thinking_only {
            if self.budget.thinking_retries >= MAX_THINKING_RETRIES {
                return false;
            }
            self.budget.thinking_retries += 1;
            Action::RequestAnswer
        } else {
            if self.budget.continuations >= MAX_CONTINUATIONS {
                return false;
            }
            self.budget.continuations += 1;
            if tool {
                Action::RegenerateTool
            } else {
                Action::ContinueText
            }
        });
        true
    }
}
