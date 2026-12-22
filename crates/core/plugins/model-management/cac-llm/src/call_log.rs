//! 一次模型调用的结构化摘要，包含最终回执和调用方提前结束消费的情况。

use agent_model_inference_support::observation::{ObserveWire, diagnostic_id};
use core_contracts::{CallContext, CancellationToken, ErrorCategory, ModelRef, ModelUsage};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    CallPurpose, Chunk, ChunkStream, ReasoningDelta, StopReason,
};
use std::time::Instant;

/// 用于在 Core 统一日志中识别模型调用摘要的 tracing target。
pub use agent_model_inference_support::observation::MODEL_API_CALL_LOG_TARGET;

/// 在首次消费时开始计时，在交付终态前写摘要。调用方丢弃流时由守卫收尾。
pub(super) fn observe_stream(
    mut source: ChunkStream,
    model: ModelRef,
    context: CallContext,
    purpose: CallPurpose,
    signal: CancellationToken,
    request_id: uuid::Uuid,
) -> ChunkStream {
    Box::pin(async_stream::stream! {
        let mut log = CallLog::start(&model, &context, purpose, request_id);
        log.signal = Some(&signal);
        let mut attempt = None;
        while let Some(mut chunk) = log.wire.scope(source.next()).await {
            if let Chunk::Finish(Err(error)) = &mut chunk {
                let mut diagnostics = error.diagnostics().copied().unwrap_or_default();
                diagnostics.request_id = Some(log.request_id.as_u128());
                diagnostics.attempt = diagnostics.attempt
                    .or_else(|| attempt.and_then(std::num::NonZeroU32::new))
                    .or(Some(std::num::NonZeroU32::MIN));
                error.set_diagnostics(diagnostics);
                log.diagnostics = Some(diagnostics);
                log.mapped_status = Some(error.public_http_status());
            }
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
                        Err(error) => log.failure(error.category, error.usage.as_ref(), error.to_public_error()),
                    }
                    yield chunk;
                    return;
                }
                _ => {}
            }
            yield chunk;
        }
        let error = agent_model_inference_support::observation::Truncation::InternalStream.failure();
        log.model_failure(&error);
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

// AgentLoop binds the model before submitting the request. Its trace ID is
// the run identifier, not a turn ID. Never log arbitrary external trace values.
fn runtime_run_id(context: &CallContext) -> Option<&str> {
    let id = context.trace_id.as_str();
    if id.len() > 80 {
        return None;
    }
    let (runtime, rest) = id.strip_prefix("runtime-")?.split_once("-i")?;
    let (instance, run) = rest.split_once("-r")?;
    [runtime, instance, run]
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        .then_some(id)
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
    request_id: uuid::Uuid,
    diagnostics: Option<core_contracts::ModelFailureDiagnostics>,
    mapped_status: Option<u16>,
    finished: bool,
}

impl<'a> CallLog<'a> {
    pub(super) fn start(
        model: &'a ModelRef,
        context: &'a CallContext,
        purpose: CallPurpose,
        request_id: uuid::Uuid,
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
            request_id,
            diagnostics: None,
            mapped_status: None,
            finished: false,
        }
    }

    pub(super) fn response_model(&mut self, model_id: Option<&str>) {
        self.response_model_id = model_id
            .filter(|id| !id.is_empty() && *id != self.model.model_id)
            .map(|id| diagnostic_id(id).to_owned());
    }

    pub(super) fn first_token(&mut self) {
        self.first_token.get_or_insert_with(Instant::now);
    }

    pub(super) fn success(&mut self, usage: &ModelUsage, stop_reason: Option<&StopReason>) {
        self.usage = Some(usage.clone());
        self.stop_reason = stop_reason.map(stop_label);
        self.finish("success", None, None);
    }

    pub(super) fn model_failure(&mut self, error: &core_contracts::ModelFailure) {
        self.diagnostics = error.diagnostics().copied();
        self.mapped_status = Some(error.public_http_status());
        let public = error.to_public_error();
        self.failure(error.category, error.usage.as_ref(), public);
    }

    fn failure(
        &mut self,
        category: ErrorCategory,
        usage: Option<&ModelUsage>,
        error: core_contracts::PublicModelError,
    ) {
        if let Some(usage) = usage {
            self.usage = Some(usage.clone());
        }
        let outcome = match category {
            ErrorCategory::Cancelled => "cancelled",
            ErrorCategory::Timeout => "timeout",
            _ => "failed",
        };
        self.finish(outcome, Some(category.code()), Some(error));
    }

    fn finish(
        &mut self,
        outcome: &str,
        error_type: Option<&str>,
        error: Option<core_contracts::PublicModelError>,
    ) {
        self.finished = true;
        let usage = self.usage.as_ref();
        let source = query_source(self.context, self.purpose);
        let wire = self.wire.snapshot();
        let diagnostics = (outcome == "failed").then_some(wire.diagnostics);
        let stage = self
            .diagnostics
            .and_then(|d| d.stage)
            .and_then(|s| serde_json::to_value(s).ok());
        let failure_stage = stage
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .or_else(|| diagnostics.and_then(|d| d.failure_stage));
        let error = error.filter(|_| outcome == "failed");
        let ttft = wire
            .first_token
            .into_iter()
            .chain(self.first_token)
            .min()
            .filter(|_| wire.streaming != Some(false))
            .map(|first| millis(first.saturating_duration_since(self.started)));
        let cause = self
            .diagnostics
            .and_then(|p| p.cause)
            .and_then(|cause| serde_json::to_value(cause).ok());
        agent_telemetry::event!(
            Info,
            "model_api_call",
            optional_run_id = runtime_run_id(self.context),
            optional_session_id = self.context.session_id.as_ref().map(|id| id.as_str()),
            optional_turn_id = self.context.turn_id.as_ref().map(|id| id.as_str()),
            model = true,
            duration_ms = millis(self.started.elapsed()),
            first_token_ms = ttft,
            input_tokens = usage.map(|u| u.input_tokens),
            output_tokens = usage.map(|u| u.output_tokens),
            cache_read = usage.map(|u| u.cached_input_tokens),
            cache_create = wire.cache_create,
        );
        tracing::info!(
            target: MODEL_API_CALL_LOG_TARGET,
            request_id = self.request_id.to_string().as_str(),
            run_id = runtime_run_id(self.context),
            attempt = self.diagnostics.and_then(|d| d.attempt).map(|n| u64::from(n.get())),
            mapped_status = self.mapped_status.map(u64::from),
            cause = cause.as_ref().and_then(serde_json::Value::as_str),
            mapping_source = error.map(|_| {
                if self.diagnostics.is_some_and(|d| d.provider_mapped) { "provider" } else { "common" }
            }),
            source,
            model = diagnostic_id(wire.model.as_deref().unwrap_or(&self.model.model_id)),
            provider_id = self.model.provider_id.as_deref().map(diagnostic_id),
            response_model_id = self.response_model_id.as_deref(),
            session_id = self.context.session_id.as_ref().map(|id| id.as_str()),
            turn_id = self.context.turn_id.as_ref().map(|id| id.as_str()),
            caller_plugin_id = self.context.plugin_id.as_ref().map(|id| diagnostic_id(id.as_str())),
            agentId = self.agent_id.as_deref().map(diagnostic_id),
            duration = millis(self.started.elapsed()),
            ttft,
            stopReason = wire.stop_reason.or(self.stop_reason),
            enable_thinking = wire.enable_thinking,
            outcome,
            error_type,
            error_detail = error.map(|e| e.code),
            failure_stage,
            http_status = diagnostics.and_then(|d| d.http_status.or(error.and_then(|e| e.status))).map(u64::from),
            io_error_kind = diagnostics.and_then(|d| d.io_error_kind),
            received_sse_frames = diagnostics.and_then(|d| d.sse_frames),
            last_frame_elapsed_ms = diagnostics.and_then(|d| d.last_frame).map(|last| millis(last.elapsed())),
            terminal_received = diagnostics.and_then(|d| d.terminal_received),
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
            self.finish("cancelled", Some(ErrorCategory::Cancelled.code()), None);
        } else if Instant::now() >= self.context.deadline {
            self.finish("timeout", Some(ErrorCategory::Timeout.code()), None);
        } else {
            self.finish("abandoned", None, None);
        }
    }
}
