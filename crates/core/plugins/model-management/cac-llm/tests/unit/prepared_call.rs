use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, BlockHeader, CallPurpose, CancellationToken, Chunk, ChunkStream,
    INVALID_PREPARED_CALL, ModelCapabilities, ModelInfo, ModelRef, ModelReply, ModelRequest,
    ModelUsage, PreparedCall, RetryHint, StopReason,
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
        None,
        dispatch,
    )
}

fn success() -> Chunk {
    Chunk::Finish(Ok(ModelReply {
        message_id: None,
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
        let left = scope.spawn(|| {
            prepared.stream_request(ModelRequest::new(Vec::new(), CancellationToken::new()))
        });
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
    let input = ModelRequest::new(Vec::new(), CancellationToken::new());
    input.signal.cancel();
    assert_eq!(
        prepared
            .complete_request(input)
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

#[tokio::test]
async fn first_content_has_a_header_and_success_reuses_its_message_id() {
    let call = prepared(|_| {
        Box::pin(stream::iter([
            Chunk::TextDelta {
                block_index: 0,
                text: "hello".into(),
            },
            success(),
        ]))
    });
    let chunks = call
        .stream_request(ModelRequest::new(Vec::new(), CancellationToken::new()))
        .collect::<Vec<_>>()
        .await;
    let [
        Chunk::BlockStart(header),
        Chunk::TextDelta { block_index: 0, .. },
        Chunk::Finish(Ok(reply)),
    ] = chunks.as_slice()
    else {
        panic!("expected a synthesized header before the first delta and a successful finish")
    };
    assert!(uuid::Uuid::parse_str(header.message_id.as_deref().unwrap()).is_ok());
    assert_eq!(reply.message_id, header.message_id);
}

#[tokio::test]
async fn complete_assigns_a_fresh_message_id_to_each_terminal_only_reply() {
    let dispatch = |_| -> ChunkStream { Box::pin(stream::iter([success()])) };
    let request = || ModelRequest::new(Vec::new(), CancellationToken::new());
    let first = prepared(dispatch)
        .complete_request(request())
        .await
        .unwrap()
        .message_id
        .unwrap();
    let second = prepared(dispatch)
        .complete_request(request())
        .await
        .unwrap()
        .message_id
        .unwrap();
    assert!(uuid::Uuid::parse_str(&first).is_ok());
    assert!(uuid::Uuid::parse_str(&second).is_ok());
    assert_ne!(first, second);
}

#[tokio::test]
async fn visible_attempts_with_the_same_upstream_id_keep_distinct_local_ids() {
    let call = prepared(|_| {
        let header = |attempt_id| {
            Chunk::BlockStart(BlockHeader {
                attempt_id,
                message_id: None,
                model_request_id: Some("same-upstream-id".into()),
                generation: None,
                resolved_model_id: "test".into(),
                resolved_model_name: None,
                logical_model_id: None,
                logical_model_name: None,
            })
        };
        Box::pin(stream::iter([header(1), header(2), success()]))
    });
    let chunks = call.stream(input()).collect::<Vec<_>>().await;
    let [
        Chunk::BlockStart(first),
        Chunk::BlockStart(second),
        Chunk::Finish(Ok(reply)),
    ] = chunks.as_slice()
    else {
        panic!("expected two visible attempt headers and a successful finish")
    };
    assert_eq!(first.model_request_id, second.model_request_id);
    assert!(first.message_id.is_some());
    assert_ne!(first.message_id, second.message_id);
    assert_eq!(second.message_id, reply.message_id);
}
