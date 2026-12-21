use crate::settings::ModelSettingsCapabilities;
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

type AttemptStream<'a, T> = Pin<Box<dyn Stream<Item = T> + Send + 'a>>;

enum AttemptItem {
    Header,
    Visible,
    Terminal(Option<ErrorCategory>),
}

pub(super) struct RetryAdapter {
    inner: Arc<dyn ModelAdapter>,
    max_retries: u32,
    max_attempts: NonZeroU32,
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
        // 省略 retry 时保留内层的协议回退预算，但不启用网络错误重试。显式禁用则只发一次。
        let max_retries = configured_retries.unwrap_or(0);
        let max_attempts = match configured_retries {
            None => inner.retry_max_attempts(),
            Some(count) => NonZeroU32::new(count.saturating_add(1)).expect("at least one attempt"),
        };
        if max_retries == 0
            && max_attempts == inner.retry_max_attempts()
            && capabilities == ModelSettingsCapabilities::default()
            && roles.is_empty()
            && publication_revision.is_none()
        {
            inner
        } else {
            Arc::new(Self {
                inner,
                max_retries,
                max_attempts,
                capabilities,
                roles,
                publication_revision,
            })
        }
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
        Self::retry_stream(
            context,
            self.max_retries,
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
                        .filter(|error| retryable(error.category, error.usage.is_some()))
                        .map(|error| error.category),
                ),
                _ => AttemptItem::Visible,
            },
            |error| ModelChunk::Finish(Err(error.into())),
        )
        .expect("legacy stream construction is infallible")
    }

    /// Retry before publishing content. Hold the header until the attempt becomes visible.
    fn retry_stream<'a, T: Send + 'a>(
        context: CallContext,
        max_retries: u32,
        open: impl Fn(CallContext) -> Result<AttemptStream<'a, T>, ErrorCategory> + Send + 'a,
        classify: impl Fn(&T) -> AttemptItem + Send + 'a,
        terminal_error: impl Fn(ErrorCategory) -> T + Send + 'a,
    ) -> Result<AttemptStream<'a, T>, ErrorCategory> {
        let max_retries = context
            .model_max_attempts()
            .map_or(max_retries, |limit| max_retries.min(limit.get() - 1));
        if max_retries == 0 || context.model_single_shot() {
            return open(context);
        }
        let mut attempt_context = context.clone();
        let mut retry_after = attempt_context.capture_model_retry_after();
        let mut source = open(attempt_context)?;
        Ok(Box::pin(async_stream::stream! {
            let mut retries = 0;
            loop {
                let mut header = None;
                let mut visible = false;
                let (terminal, retry_reason) = loop {
                    match source.next().await {
                        Some(chunk) => match classify(&chunk) {
                            AttemptItem::Header if !visible && header.is_none() => header = Some(chunk),
                            AttemptItem::Terminal(reason) => break (chunk, reason),
                            _ => {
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
                let may_retry = retry_reason.is_some() && !visible
                    && retries < max_retries && context.model_route_still_current();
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
                if let Some(error_category) = retry_reason.filter(|_| !context.is_cancelled()) {
                    observe_attempt(AttemptEvent::RetryScheduled(
                        cac_llm_contracts::request_log::RetryDecision {
                            retry_number: retries + 1, max_retries, delay: wait, error_category,
                        },
                    ));
                }
                if retry_reason == Some(ErrorCategory::Timeout) {
                    observe_attempt(AttemptEvent::RetryTimeout);
                }
                while Instant::now() < next && !context.is_cancelled() && context.model_route_still_current() {
                    tokio::time::sleep_until(
                        next.min(Instant::now() + Duration::from_millis(25)).into(),
                    ).await;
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
                retries += 1;
                let mut attempt_context = context.clone();
                retry_after = attempt_context.capture_model_retry_after();
                observe_attempt(AttemptEvent::Start);
                source = match open(attempt_context) {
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
        if self.max_retries != 0 || max_output_tokens.is_some() {
            for identity in [identity.text.as_mut(), identity.approval.as_mut()]
                .into_iter()
                .flatten()
            {
                let mut digest = Sha256::new();
                digest.update(b"codeagent.settings-model.policy.v1\0");
                digest.update(identity.config_digest);
                digest.update(self.max_retries.to_le_bytes());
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
        self.max_attempts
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
        Self::retry_stream(
            context,
            self.max_retries,
            move |context| inner.stream_structured(call.clone(), context, limit),
            |chunk| match chunk {
                Chunk::Start(_) => AttemptItem::Header,
                Chunk::Finish(result) => AttemptItem::Terminal(
                    result
                        .as_ref()
                        .err()
                        .filter(|error| retryable(error.category, error.usage.is_some()))
                        .map(|error| error.category),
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

fn retryable(category: ErrorCategory, has_usage: bool) -> bool {
    !has_usage
        && matches!(
            category,
            ErrorCategory::RateLimited | ErrorCategory::Unavailable | ErrorCategory::Timeout
        )
}

fn backoff(attempt: u32) -> Duration {
    use std::hash::BuildHasher;

    let base = (500u64 << attempt.min(5)).min(10_000);
    let variation = base / 10;
    let jitter = RandomState::new().hash_one(attempt) % (2 * variation + 1);
    Duration::from_millis((base - variation + jitter).min(10_000))
}
