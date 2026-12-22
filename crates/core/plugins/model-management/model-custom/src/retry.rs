use crate::settings::ModelSettingsCapabilities;
use agent_model_inference_support::RetryBudget;
use cac_llm_contracts::request_log::{AttemptEvent, observe_attempt};
use core_contracts::structured_model::{AdapterCall, Chunk, ChunkStream};
use core_contracts::{
    CallContext, ErrorCategory, KernelModelRequest, ModelAdapter, ModelAdapterIdentity,
    ModelCapabilities, ModelChunk, ModelChunkStream, ModelRole,
};
use futures_util::{Stream, StreamExt};
use sha2::{Digest, Sha256};
use std::{
    hash::RandomState,
    num::NonZeroU32,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(test)]
#[path = "../tests/unit/retry.rs"]
mod tests;

const DEFAULT_RETRIES: u32 = 10;
const STREAM_RETRIES: u32 = 5;

type AttemptStream<'a, T> = Pin<Box<dyn Stream<Item = T> + Send + 'a>>;

enum AttemptItem {
    Header,
    Delta,
    Visible,
    Terminal(Option<RetryReason>),
}

#[derive(Clone, Copy)]
struct RetryReason {
    category: ErrorCategory,
    stream_interrupted: bool,
}

pub(super) struct RetryAdapter {
    inner: Arc<dyn ModelAdapter>,
    configured_retries: Option<u32>,
    capabilities: ModelSettingsCapabilities,
    roles: Vec<ModelRole>,
    publication_revision: Option<[u8; 32]>,
}

impl RetryAdapter {
    #[cfg(test)]
    pub(super) fn wrap(inner: Arc<dyn ModelAdapter>, max_retries: u32) -> Arc<dyn ModelAdapter> {
        Self::configured(
            inner,
            Some(max_retries),
            Default::default(),
            Vec::new(),
            None,
        )
    }

    pub(super) fn configured(
        inner: Arc<dyn ModelAdapter>,
        configured_retries: Option<u32>,
        capabilities: ModelSettingsCapabilities,
        roles: Vec<ModelRole>,
        publication_revision: Option<[u8; 32]>,
    ) -> Arc<dyn ModelAdapter> {
        Arc::new(Self {
            inner,
            configured_retries,
            capabilities,
            roles,
            publication_revision,
        })
    }

    fn limit<'a>(&self, request: &KernelModelRequest<'a>) -> KernelModelRequest<'a> {
        KernelModelRequest {
            messages: request.messages,
            remaining_tokens: self
                .capabilities
                .max_output_tokens()
                .map_or(request.remaining_tokens, |max| {
                    request.remaining_tokens.min(max)
                }),
            remaining_cost_micros: request.remaining_cost_micros,
        }
    }

    fn stream_attempts<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        let request = self.limit(&request);
        self.retry_stream(
            context,
            move |context| {
                Ok(self.inner.stream(
                    KernelModelRequest {
                        messages: request.messages,
                        remaining_tokens: request.remaining_tokens,
                        remaining_cost_micros: request.remaining_cost_micros,
                    },
                    context,
                ))
            },
            |chunk| match chunk {
                ModelChunk::Start(_) => AttemptItem::Header,
                ModelChunk::Finish(result) => AttemptItem::Terminal(
                    result
                        .as_ref()
                        .err()
                        .filter(|error| error.usage.is_none())
                        .and_then(|error| {
                            retry_reason(
                                error.category,
                                error.upstream_status(),
                                error.diagnostics(),
                            )
                        }),
                ),
                _ => AttemptItem::Visible,
            },
            |error| ModelChunk::Finish(Err(error.into())),
        )
        .expect("legacy stream construction is infallible")
    }

    /// 只有支持尝试边界的结构化流允许在增量后恢复；完成块和用量禁止重放。
    fn retry_stream<'a, T: Send + 'a>(
        &self,
        mut context: CallContext,
        open: impl Fn(CallContext) -> Result<AttemptStream<'a, T>, ErrorCategory> + Send + 'a,
        classify: impl Fn(&T) -> AttemptItem + Send + 'a,
        terminal_error: impl Fn(ErrorCategory) -> T + Send + 'a,
    ) -> Result<AttemptStream<'a, T>, ErrorCategory> {
        // 子代理也使用 Primary。未配置时保留原有的参数回退，不继承主对话的网络重试。
        let protocol_only = self.configured_retries.is_none()
            && core_runtime_services::llm::model_call_subagent().is_some();
        let limit = if protocol_only {
            self.inner.retry_max_attempts()
        } else {
            self.retry_max_attempts()
        };
        let max_retries = context
            .model_max_attempts()
            .unwrap_or(limit)
            .min(limit)
            .get()
            - 1;
        let max_retries = if context.model_single_shot() {
            0
        } else {
            max_retries
        };
        context.set_model_max_attempts(NonZeroU32::new(max_retries + 1).unwrap());
        let budget = RetryBudget::new(max_retries);
        if max_retries == 0 || protocol_only {
            return budget.open(|| open(context));
        }
        let mut attempt_context = context.clone();
        let mut retry_after = attempt_context.capture_model_retry_after();
        let mut source = budget.open(|| open(attempt_context))?;
        Ok(Box::pin(async_stream::stream! {
            loop {
                let mut header = None;
                let mut visible = false;
                let mut committed = false;
                let (terminal, retry_reason) = loop {
                    match source.next().await {
                        Some(chunk) => match classify(&chunk) {
                            AttemptItem::Header if !visible && header.is_none() => header = Some(chunk),
                            AttemptItem::Terminal(reason) => break (chunk, reason),
                            item => {
                                committed |= !matches!(item, AttemptItem::Delta);
                                if let Some(header) = header.take() {
                                    yield header;
                                }
                                visible = true;
                                yield chunk;
                            }
                        },
                        None => break (terminal_error(ErrorCategory::Validation), None),
                    }
                };
                let retries = budget.attempt() - 1;
                // 流中断复用物理尝试预算，不能延长调用方的绝对截止时间。
                let interrupted = retry_reason.is_some_and(|r| r.stream_interrupted);
                let retry_limit = if interrupted { max_retries.min(STREAM_RETRIES) } else { max_retries };
                let may_retry = retry_reason.is_some() && retries < retry_limit
                    && !committed && (interrupted || (!visible && budget.can_replay()))
                    && context.model_route_still_current();
                drop(source);
                if !may_retry {
                    if let Some(header) = header {
                        yield header;
                    }
                    yield terminal;
                    return;
                }
                let wait = retry_after.get().copied().unwrap_or_else(|| backoff(retries));
                let Some(next) = Instant::now().checked_add(wait).filter(|next| *next < context.deadline) else {
                    yield terminal;
                    return;
                };
                if let Some(RetryReason { category: error_category, .. }) = retry_reason.filter(|_| !context.is_cancelled()) {
                    observe_attempt(AttemptEvent::RetryScheduled(
                        cac_llm_contracts::request_log::RetryDecision {
                            retry_number: retries + 1, max_retries: retry_limit, delay: wait, error_category,
                        },
                    ));
                }
                if retry_reason.is_some_and(|r| r.category == ErrorCategory::Timeout) {
                    observe_attempt(AttemptEvent::RetryTimeout);
                }
                while Instant::now() < next && !context.is_cancelled() && context.model_route_still_current() {
                    let check = next.min(Instant::now() + Duration::from_millis(25));
                    tokio::select! {
                        _ = context.cancellation_token.cancelled() => break,
                        _ = tokio::time::sleep_until(check.into()) => {}
                    }
                }
                let stopped = if context.is_cancelled() {
                    Some(ErrorCategory::Cancelled)
                } else if Instant::now() >= context.deadline {
                    Some(ErrorCategory::Timeout)
                } else if !context.model_route_still_current() {
                    Some(ErrorCategory::Unavailable)
                } else {
                    None
                };
                if let Some(reason) = stopped {
                    yield terminal_error(reason);
                    return;
                }
                if !budget.take_retry() {
                    yield terminal;
                    return;
                }
                let mut attempt_context = context.clone();
                retry_after = attempt_context.capture_model_retry_after();
                observe_attempt(AttemptEvent::Start);
                source = match budget.open(|| open(attempt_context)) {
                    Ok(source) => source,
                    Err(error) => {
                        yield terminal_error(error);
                        return;
                    }
                };
            }
        }))
    }
}

impl ModelAdapter for RetryAdapter {
    fn identity(&self) -> ModelAdapterIdentity {
        let mut identity = self.inner.identity();
        let max_output_tokens = self.capabilities.max_output_tokens();
        if self.configured_retries.is_some() || max_output_tokens.is_some() {
            for identity in [identity.text.as_mut(), identity.approval.as_mut()]
                .into_iter()
                .flatten()
            {
                let mut digest = Sha256::new();
                digest.update(b"codeagent.settings-model.policy.v1\0");
                digest.update(identity.config_digest);
                digest.update(self.configured_retries.unwrap_or_default().to_le_bytes());
                digest.update(max_output_tokens.unwrap_or(0).to_le_bytes());
                identity.config_digest = digest.finalize().into();
            }
        }
        identity
    }

    fn is_active(&self) -> bool {
        self.inner.is_active()
    }

    fn model_roles(&self) -> &[ModelRole] {
        &self.roles
    }

    fn model_capabilities(&self) -> ModelCapabilities {
        self.capabilities.apply(self.inner.model_capabilities())
    }

    fn retry_max_attempts(&self) -> NonZeroU32 {
        NonZeroU32::new(
            self.configured_retries
                .unwrap_or(DEFAULT_RETRIES)
                .saturating_add(1),
        )
        .unwrap()
    }

    fn protocol_profile(&self) -> Option<&str> {
        self.inner.protocol_profile()
    }

    fn supports_stop_sequences(&self) -> bool {
        self.inner.supports_stop_sequences()
    }

    fn publication_revision(&self) -> Option<[u8; 32]> {
        self.publication_revision
    }

    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.inner.preflight(&self.limit(request), context)
    }

    fn stream_structured(
        &self,
        call: AdapterCall,
        context: CallContext,
        remaining_tokens: u64,
    ) -> Result<ChunkStream, ErrorCategory> {
        let limit = self
            .limit(&KernelModelRequest {
                messages: &[],
                remaining_tokens,
                remaining_cost_micros: 0,
            })
            .remaining_tokens;
        let inner = self.inner.clone();
        let mut context = context;
        if call.purpose != core_contracts::structured_model::CallPurpose::Primary {
            context.enforce_model_single_shot();
        }
        if let Some(budget) = &call.budget {
            let limit = context.model_max_attempts().unwrap_or(budget.max_attempts);
            context.set_model_max_attempts(limit.min(budget.max_attempts));
            context.deadline = context.deadline.min(budget.deadline);
        }
        self.retry_stream(
            context,
            move |context| inner.stream_structured(call.clone(), context, limit),
            |chunk| match chunk {
                Chunk::Start(_) => AttemptItem::Header,
                Chunk::BlockStart { .. }
                | Chunk::TextDelta { .. }
                | Chunk::ReasoningDelta { .. }
                | Chunk::ToolCallDelta { .. } => AttemptItem::Delta,
                Chunk::Finish(result) => AttemptItem::Terminal(
                    result
                        .as_ref()
                        .err()
                        .filter(|error| {
                            error.usage.is_none()
                                && error.retry_advice != Some(false)
                                && !error.switch_requested
                                && error.recovery_hint.is_none()
                        })
                        .and_then(|error| {
                            retry_reason(error.category, error.status_code, error.diagnostics())
                        }),
                ),
                _ => AttemptItem::Visible,
            },
            |error| Chunk::Finish(Err(error.into())),
        )
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        self.stream_attempts(request, context)
    }
}

fn retry_reason(
    category: ErrorCategory,
    status: Option<u16>,
    diagnostics: Option<&core_contracts::ModelFailureDiagnostics>,
) -> Option<RetryReason> {
    use core_contracts::{ModelFailureCause as Cause, ModelFailureStage as Stage};
    let cause = diagnostics.and_then(|d| d.cause);
    let stream_interrupted = status.is_none_or(|code| (200..300).contains(&code))
        && match category {
            ErrorCategory::Timeout => matches!(
                cause,
                Some(Cause::FirstTokenTimeout | Cause::StreamIdleTimeout)
            ),
            ErrorCategory::Unavailable => {
                cause == Some(Cause::UnexpectedEof)
                    && diagnostics.and_then(|d| d.stage) == Some(Stage::ResponseBody)
            }
            _ => false,
        };
    // 仅明确的流中断允许丢弃未完成的增量。其他瞬态失败仍限于输出前恢复。
    let transient = matches!(
        category,
        ErrorCategory::RateLimited | ErrorCategory::Unavailable
    ) && match status {
        Some(429 | 500 | 502 | 503 | 529) => true,
        Some(code) if !(200..300).contains(&code) => false,
        _ => {
            category == ErrorCategory::RateLimited
                || matches!(
                    cause,
                    Some(
                        Cause::ConnectionReset
                            | Cause::ConnectionRefused
                            | Cause::ConnectionAborted
                            | Cause::BrokenPipe
                    )
                )
        }
    };
    (stream_interrupted || transient).then_some(RetryReason {
        category,
        stream_interrupted,
    })
}

fn backoff(attempt: u32) -> Duration {
    use std::hash::BuildHasher;

    let base = (500u64 << attempt.min(5)).min(10_000);
    let variation = base / 10;
    let jitter = RandomState::new().hash_one(attempt) % (2 * variation + 1);
    Duration::from_millis((base - variation + jitter).min(10_000))
}
