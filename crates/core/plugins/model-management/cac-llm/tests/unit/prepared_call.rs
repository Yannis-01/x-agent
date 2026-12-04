use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, CallPurpose, CancellationToken, Chunk, ChunkStream, INVALID_PREPARED_CALL,
    ModelCapabilities, ModelInfo, ModelRef, ModelReply, ModelUsage, PreparedCall, RetryHint,
    StopReason,
};
use std::{
    num::NonZeroU32,
    sync::atomic::{AtomicUsize, Ordering},
};

fn input() -> AdapterCall {
    AdapterCall {
        messages: Vec::new(),
        system: Vec::new(),
        tools: Vec::new(),
        params: Default::default(),
        metadata: Default::default(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: CancellationToken::new(),
    }
}

fn prepared(dispatch: impl FnOnce(AdapterCall) -> ChunkStream + Send + 'static) -> PreparedCall {
    super::prepare_dispatch(
        ModelInfo {
            model: ModelRef {
                provider_id: "test".to_owned(),
                model_id: "test".to_owned(),
            },
            capabilities: ModelCapabilities::default(),
        },
        RetryHint {
            max_attempts: NonZeroU32::MIN,
        },
        dispatch,
    )
}

fn success() -> Chunk {
    Chunk::Finish(Ok(ModelReply {
        content: Vec::new(),
        usage: ModelUsage::default(),
        finish: StopReason::EndTurn,
    }))
}

#[tokio::test]
async fn concurrent_dispatch_attempts_share_one_use() {
    let dispatched = std::sync::Arc::new(AtomicUsize::new(0));
    let prepared = prepared({
        let dispatched = dispatched.clone();
        move |_| {
            dispatched.fetch_add(1, Ordering::SeqCst);
            Box::pin(stream::iter([success()]))
        }
    });
    let (left, right) = std::thread::scope(|scope| {
        let left = scope.spawn(|| prepared.stream(input()));
        let right = scope.spawn(|| prepared.stream(input()));
        (left.join().unwrap(), right.join().unwrap())
    });
    assert_eq!(dispatched.load(Ordering::SeqCst), 0);
    let results = [
        left.collect::<Vec<_>>().await,
        right.collect::<Vec<_>>().await,
    ];
    assert!(
        results
            .iter()
            .any(|chunks| matches!(chunks.as_slice(), [Chunk::Finish(Ok(_))]))
    );
    assert!(results.iter().any(|chunks| matches!(
        chunks.as_slice(),
        [Chunk::Finish(Err(failure))] if failure.error_code.as_deref() == Some(INVALID_PREPARED_CALL)
    )));
    assert_eq!(dispatched.load(Ordering::SeqCst), 1);
    assert_eq!(
        prepared
            .complete(input())
            .await
            .unwrap_err()
            .to_public_error()
            .code,
        INVALID_PREPARED_CALL
    );
}

#[tokio::test]
async fn cancelled_request_cannot_reach_dispatch() {
    let prepared = prepared(|_| panic!("cancelled call must not dispatch"));
    let input = input();
    input.signal.cancel();
    assert_eq!(
        prepared
            .complete(input)
            .await
            .unwrap_err()
            .to_public_error()
            .code,
        "cancelled"
    );
}

#[tokio::test]
async fn missing_terminal_chunk_is_truncated() {
    let prepared = prepared(|_| Box::pin(stream::empty()));
    assert_eq!(
        prepared
            .complete(input())
            .await
            .unwrap_err()
            .to_public_error()
            .code,
        "truncated"
    );
}

#[tokio::test]
async fn the_first_terminal_chunk_ends_the_stream() {
    let prepared = prepared(|_| Box::pin(stream::iter([success(), success()])));
    let chunks = prepared.stream(input()).collect::<Vec<_>>().await;
    assert!(matches!(chunks.as_slice(), [Chunk::Finish(Ok(_))]));
}
