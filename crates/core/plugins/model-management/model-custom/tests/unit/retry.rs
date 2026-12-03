use super::*;
use core_contracts::{ModelAction, ModelReply, ModelStreamHeader, ModelUsage};
use futures_util::stream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Attempts {
    calls: AtomicUsize,
    visible_failure: bool,
}

impl ModelAdapter for Attempts {
    fn stream<'a>(
        &'a self,
        _request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        let header = ModelChunk::BlockStart(ModelStreamHeader {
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
            chunks.push(ModelChunk::Finish(Err(ErrorCategory::RateLimited.into())));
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
async fn retry_hides_abandoned_header_and_delivers_one_final_result() {
    let upstream = Arc::new(Attempts {
        calls: AtomicUsize::new(0),
        visible_failure: false,
    });
    let adapter = RetryAdapter::wrap(upstream.clone(), 2);
    let chunks: Vec<_> = adapter.stream(request(), context()).collect().await;
    assert_eq!(upstream.calls.load(Ordering::SeqCst), 2);
    assert!(matches!(
        chunks.as_slice(),
        [
            ModelChunk::BlockStart(_),
            ModelChunk::TextDelta { .. },
            ModelChunk::Finish(Ok(_))
        ]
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
