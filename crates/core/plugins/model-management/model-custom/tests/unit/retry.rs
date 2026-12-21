use super::*;
use core_contracts::{
    ModelAction, ModelFailure, ModelFailureDetail, ModelReply, ModelStreamHeader, ModelUsage,
};
use futures_util::stream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Attempts {
    calls: AtomicUsize,
    visible_failure: bool,
    first_failure: fn() -> ModelFailure,
}

impl ModelAdapter for Attempts {
    fn stream_structured(
        &self,
        _: AdapterCall,
        context: CallContext,
        _: u64,
    ) -> Result<ChunkStream, ErrorCategory> {
        use core_contracts::structured_model::{BlockHeader, ReasoningDelta};

        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        let mut chunks = vec![Chunk::Start(BlockHeader {
            attempt_id: attempt as u32,
            message_id: None,
            model_request_id: None,
            generation: None,
            resolved_model_id: "fixture".into(),
            resolved_model_name: None,
            logical_model_id: None,
            logical_model_name: None,
        })];
        if self.visible_failure {
            chunks.push(Chunk::ReasoningDelta {
                block_index: 1,
                delta: ReasoningDelta::Thinking {
                    text: "visible".into(),
                    signature: None,
                },
            });
        }
        context.report_model_retry_after(Duration::ZERO);
        let error = if attempt == 0 {
            (self.first_failure)()
        } else {
            ErrorCategory::Validation.into()
        };
        chunks.push(Chunk::Finish(Err(error.into())));
        Ok(Box::pin(stream::iter(chunks)))
    }

    fn stream<'a>(
        &'a self,
        _request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        let header = ModelChunk::Start(ModelStreamHeader {
            message_id: None,
            model_id: None,
        });
        let mut chunks = vec![header];
        if attempt == 0 {
            if self.visible_failure {
                chunks.push(ModelChunk::TextDelta {
                    block_index: 0,
                    text: "visible".into(),
                });
            }
            context.report_model_retry_after(Duration::ZERO);
            chunks.push(ModelChunk::Finish(Err((self.first_failure)())));
        } else {
            chunks.push(ModelChunk::TextDelta {
                block_index: 0,
                text: "hello".into(),
            });
            chunks.push(ModelChunk::Finish(Ok(ModelReply {
                action: ModelAction::Final("hello".into()),
                usage: ModelUsage::default(),
            })));
        }
        Box::pin(stream::iter(chunks))
    }
}

fn request() -> KernelModelRequest<'static> {
    KernelModelRequest {
        messages: &[],
        remaining_tokens: 20,
        remaining_cost_micros: 0,
    }
}

fn context() -> CallContext {
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(2),
        "local-user".into(),
    );
    context.set_model_route_check(|| true);
    context
}

#[tokio::test]
async fn retry_reports_hidden_timeout_before_reopening() {
    use cac_llm_contracts::request_log::{AttemptEvent, with_attempt_observer};
    let upstream = Arc::new(Attempts {
        calls: AtomicUsize::new(0),
        visible_failure: false,
        first_failure: || ErrorCategory::Timeout.into(),
    });
    let adapter = RetryAdapter::wrap(upstream, 1);
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = events.clone();
    let chunks: Vec<_> = with_attempt_observer(
        Arc::new(move |event| {
            captured.lock().unwrap().push(match event {
                AttemptEvent::RetryScheduled(_) => "scheduled",
                AttemptEvent::RetryTimeout => "timeout",
                AttemptEvent::Start => "start",
                _ => "unexpected",
            });
        }),
        adapter.stream(request(), context()).collect(),
    )
    .await;
    assert!(matches!(chunks.last(), Some(ModelChunk::Finish(Ok(_)))));
    assert_eq!(*events.lock().unwrap(), ["scheduled", "timeout", "start"]);
}

#[tokio::test]
async fn retry_hides_abandoned_header_and_delivers_one_final_result() {
    let upstream = Arc::new(Attempts {
        calls: AtomicUsize::new(0),
        visible_failure: false,
        first_failure: || ErrorCategory::RateLimited.into(),
    });
    let adapter = RetryAdapter::wrap(upstream.clone(), 2);
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let capture = observed.clone();
    let calls = upstream.clone();
    use cac_llm_contracts::request_log::{AttemptEvent, with_attempt_observer};
    let reopened = Arc::new(AtomicUsize::new(0));
    let observed_reopen = reopened.clone();
    let chunks: Vec<_> = with_attempt_observer(
        Arc::new(move |event| match event {
            AttemptEvent::Start => {
                observed_reopen.fetch_add(1, Ordering::SeqCst);
            }
            AttemptEvent::RetryScheduled(decision) => {
                assert_eq!(
                    calls.calls.load(Ordering::SeqCst),
                    1,
                    "notify before opening the retry"
                );
                capture.lock().unwrap().push(decision);
            }
            _ => {}
        }),
        adapter.stream(request(), context()).collect(),
    )
    .await;
    assert_eq!(reopened.load(Ordering::SeqCst), 1);
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 2);
    let observed = observed.lock().unwrap();
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].retry_number, 1);
    assert_eq!(observed[0].max_retries, 2);
    assert_eq!(observed[0].delay, Duration::ZERO);
    assert_eq!(observed[0].error_category, ErrorCategory::RateLimited);
    assert!(matches!(
        chunks.as_slice(),
        [
            ModelChunk::Start(_),
            ModelChunk::TextDelta { .. },
            ModelChunk::Finish(Ok(_))
        ]
    ));
}

#[tokio::test]
async fn quota_exhaustion_stops_retry_even_with_an_upstream_wait_hint() {
    let upstream = Arc::new(Attempts {
        calls: AtomicUsize::new(0),
        visible_failure: false,
        first_failure: || {
            ModelFailure::from_detail(ModelFailureDetail::QuotaExhausted).with_upstream_status(429)
        },
    });
    let adapter = RetryAdapter::wrap(upstream.clone(), 2);
    let chunks: Vec<_> = adapter.stream(request(), context()).collect().await;
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        chunks.as_slice(),
        [ModelChunk::Start(_), ModelChunk::Finish(Err(failure))]
            if failure.public_code() == "quota_exhausted" && failure.upstream_status() == Some(429)
    ));
}

#[tokio::test]
async fn probe_caller_budget_visible_output_and_retirement_prevent_retry() {
    for (probe, one_attempt, visible, active) in [
        (true, false, false, true),
        (false, true, false, true),
        (false, false, true, true),
        (false, false, false, false),
    ] {
        let upstream = Arc::new(Attempts {
            calls: AtomicUsize::new(0),
            visible_failure: visible,
            first_failure: || ErrorCategory::RateLimited.into(),
        });
        let adapter = RetryAdapter::wrap(upstream.clone(), 2);
        let lease = Arc::new(AtomicBool::new(active));
        let mut context = context();
        context.set_model_route_check(move || lease.load(Ordering::SeqCst));
        if probe {
            context.enforce_model_single_shot();
        }
        if one_attempt {
            context.set_model_max_attempts(NonZeroU32::MIN);
        }
        let chunks: Vec<_> = adapter.stream(request(), context).collect().await;
        assert_eq!(upstream.calls.load(Ordering::SeqCst), 1);
        assert!(
            matches!(chunks.last(), Some(ModelChunk::Finish(Err(failure))) if failure.category == ErrorCategory::RateLimited)
        );
    }
}

#[tokio::test]
async fn structured_retry_stops_after_reasoning_is_visible() {
    use core_contracts::structured_model::CallPurpose;

    for visible in [false, true] {
        let upstream = Arc::new(Attempts {
            calls: AtomicUsize::new(0),
            visible_failure: visible,
            first_failure: || ErrorCategory::RateLimited.into(),
        });
        let adapter = RetryAdapter::wrap(upstream.clone(), 1);
        let context = context();
        let call = AdapterCall {
            messages: Vec::new(),
            system: Vec::new(),
            tools: Vec::new(),
            metadata: Default::default(),
            purpose: CallPurpose::Primary,
            budget: None,
            task_budget: None,
            signal: context.cancellation_token.clone(),
        };
        let chunks: Vec<_> = adapter
            .stream_structured(call, context, 20)
            .unwrap()
            .collect()
            .await;
        if visible {
            assert_eq!(upstream.calls.load(Ordering::SeqCst), 1);
            assert!(matches!(&chunks[..], [
                Chunk::Start(header), Chunk::ReasoningDelta { .. }, Chunk::Finish(Err(error)),
            ] if header.attempt_id == 0 && error.category == ErrorCategory::RateLimited));
        } else {
            assert_eq!(upstream.calls.load(Ordering::SeqCst), 2);
            assert!(matches!(&chunks[..], [
                Chunk::Start(header), Chunk::Finish(Err(error)),
            ] if header.attempt_id == 1 && error.category == ErrorCategory::Validation));
        }
    }
}

#[path = "retry/gateway.rs"]
mod gateway;

#[tokio::test]
async fn known_usage_prevents_replaying_a_rate_limited_attempt() {
    let upstream = Arc::new(Attempts {
        calls: AtomicUsize::new(0),
        visible_failure: false,
        first_failure: || {
            ModelFailure::from(ErrorCategory::RateLimited).with_usage(Some(ModelUsage {
                input_tokens: 5,
                ..Default::default()
            }))
        },
    });
    let adapter = RetryAdapter::wrap(upstream.clone(), 10);
    let chunks: Vec<_> = adapter.stream(request(), context()).collect().await;
    assert!(matches!(chunks.last(),Some(ModelChunk::Finish(Err(error))) if error.usage.is_some()));
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 1);
}
