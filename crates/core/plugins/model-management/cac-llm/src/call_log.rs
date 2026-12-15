//! 一次模型调用的结构化摘要，包含最终回执和调用方提前结束消费的情况。

use agent_model_inference_support::observation::ObserveWire;
use core_contracts::{CallContext, CancellationToken, ErrorCategory, ModelRef, ModelUsage};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    CallPurpose, Chunk, ChunkStream, ReasoningDelta, StopReason,
};
use std::time::Instant;

/// 用于将模型调用摘要路由到 `model-management.log` 的 tracing target。
pub const MODEL_API_CALL_LOG_TARGET: &str = "codeagent_model_management";

/// 在首次消费时开始计时，在交付终态前写摘要。调用方丢弃流时由守卫收尾。
pub(super) fn observe_stream(
    mut source: ChunkStream,
    model: ModelRef,
    context: CallContext,
    purpose: CallPurpose,
    signal: CancellationToken,
) -> ChunkStream {
    Box::pin(async_stream::stream! {
        let mut log = CallLog::start(&model, &context, purpose);
        log.signal = Some(&signal);
        let mut attempt = None;
        while let Some(chunk) = log.wire.scope(source.next()).await {
            match &chunk {
                Chunk::Start(header) => {
                    if attempt != Some(header.attempt_id) {
                        attempt = Some(header.attempt_id);
                        log.usage = None;
                    }
                    log.response_model(Some(&header.resolved_model_id));
                }
                Chunk::TextDelta { text, .. }
                | Chunk::ReasoningDelta { delta: ReasoningDelta::Thinking { text, .. }, .. }
                    if !text.is_empty() => log.first_token(),
                Chunk::ToolCallDelta { delta, .. } if !delta.partial_json.is_empty() => log.first_token(),
                Chunk::Usage(usage) => log.usage = Some(usage.clone()),
                Chunk::Finish(result) => {
                    match result {
                        Ok(reply) => log.success(&reply.usage, Some(&reply.finish)),
                        Err(error) => log.failure(error.category, error.usage.as_ref()),
                    }
                    yield chunk;
                    return;
                }
                _ => {}
            }
            yield chunk;
        }
        log.finish("failed", Some("truncated"));
    })
}

pub(super) fn query_source(context: &CallContext, purpose: CallPurpose) -> &'static str {
    let plugin = context.plugin_id.as_ref().map(|id| id.as_str());
    match purpose {
        CallPurpose::Primary => "sdk",
        CallPurpose::Compaction => "compact",
        CallPurpose::Title => "title",
        CallPurpose::Auxiliary => match plugin {
            Some("session-meta-title") => "title",
            Some("context-recap") => "recap",
            Some("context-prompt-suggestion") => "prompt_suggestion",
            Some("context-prompt-optimize") => "prompt_optimize",
            _ => "auxiliary",
        },
        CallPurpose::AutoClassifier => "auto_classifier",
        CallPurpose::Probe => "probe",
        _ => "unknown",
    }
}

pub(super) struct CallLog<'a> {
    model: &'a ModelRef,
    context: &'a CallContext,
    purpose: CallPurpose,
    signal: Option<&'a CancellationToken>,
    started: Instant,
    first_token: Option<Instant>,
    stop_reason: Option<&'static str>,
    agent_id: Option<String>,
    pub(super) wire: ObserveWire,
    response_model_id: Option<String>,
    usage: Option<ModelUsage>,
    finished: bool,
}

impl<'a> CallLog<'a> {
    pub(super) fn start(
        model: &'a ModelRef,
        context: &'a CallContext,
        purpose: CallPurpose,
    ) -> Self {
        Self {
            model,
            context,
            purpose,
            signal: None,
            started: Instant::now(),
            first_token: None,
            stop_reason: None,
            agent_id: core_runtime_services::llm::model_call_subagent(),
            wire: ObserveWire::default(),
            response_model_id: None,
            usage: None,
            finished: false,
        }
    }

    pub(super) fn response_model(&mut self, model_id: Option<&str>) {
        self.response_model_id = model_id
            .filter(|id| !id.is_empty() && *id != self.model.model_id)
            .map(str::to_owned);
    }

    pub(super) fn first_token(&mut self) {
        self.first_token.get_or_insert_with(Instant::now);
    }

    pub(super) fn success(&mut self, usage: &ModelUsage, stop_reason: Option<&StopReason>) {
        self.usage = Some(usage.clone());
        self.stop_reason = stop_reason.map(stop_label);
        self.finish("success", None);
    }

    pub(super) fn failure(&mut self, category: ErrorCategory, usage: Option<&ModelUsage>) {
        if let Some(usage) = usage {
            self.usage = Some(usage.clone());
        }
        let outcome = match category {
            ErrorCategory::Cancelled => "cancelled",
            ErrorCategory::Timeout => "timeout",
            _ => "failed",
        };
        self.finish(outcome, Some(category.code()));
    }

    fn finish(&mut self, outcome: &str, error_type: Option<&str>) {
        self.finished = true;
        let usage = self.usage.as_ref();
        let source = query_source(self.context, self.purpose);
        let wire = self.wire.snapshot();
        let ttft = (wire.streaming != Some(false))
            .then(|| {
                [wire.first_token, self.first_token]
                    .into_iter()
                    .flatten()
                    .min()
            })
            .flatten()
            .map(|first| millis(first.saturating_duration_since(self.started)));
        tracing::info!(
            target: MODEL_API_CALL_LOG_TARGET,
            source,
            model = wire.model.as_deref().unwrap_or(&self.model.model_id),
            provider_id = self.model.provider_id.as_deref(),
            response_model_id = self.response_model_id.as_deref(),
            session_id = self.context.session_id.as_ref().map(|id| id.as_str()),
            turn_id = self.context.turn_id.as_ref().map(|id| id.as_str()),
            caller_plugin_id = self.context.plugin_id.as_ref().map(|id| id.as_str()),
            agentId = self.agent_id.as_deref(),
            duration = millis(self.started.elapsed()),
            ttft,
            stopReason = wire.stop_reason.or(self.stop_reason),
            enable_thinking = wire.enable_thinking,
            outcome,
            error_type,
            token_in = usage.map(|usage| usage.input_tokens),
            token_out = usage.map(|usage| usage.output_tokens),
            token_cache_read = usage.map(|usage| usage.cached_input_tokens),
            token_cache_create = wire.cache_create,
            "model_api_call"
        );
    }
}

fn stop_label(reason: &StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "stop",
        StopReason::MaxTokens => "length",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ToolUse => "tool_calls",
        StopReason::PauseTurn => "pause_turn",
        StopReason::Compaction => "compaction",
        StopReason::Refusal => "refusal",
        StopReason::ContextWindowExceeded => "context_window_exceeded",
        _ => "other",
    }
}

fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl Drop for CallLog<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if self.context.is_cancelled() || self.signal.is_some_and(CancellationToken::is_cancelled) {
            self.failure(ErrorCategory::Cancelled, None);
        } else if Instant::now() >= self.context.deadline {
            self.failure(ErrorCategory::Timeout, None);
        } else {
            self.finish("abandoned", None);
        }
    }
}
