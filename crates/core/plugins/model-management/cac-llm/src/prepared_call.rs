//! Single-dispatch execution for an already bound model route.
use core_contracts::{ErrorCategory, ModelFailure, ModelFailureDetail};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, BlockHeader, CallFailure, Chunk, ChunkStream, INVALID_PREPARED_CALL, ModelInfo,
    PreparedCall, PreparedCallBackend, PreparedCompletion, RetryHint,
};
use std::sync::Mutex;
use uuid::Uuid;

type Dispatch = Box<dyn FnOnce(AdapterCall) -> ChunkStream + Send>;

/// 把已绑定模型的元数据和一次性分发闭包装入准备句柄，并准备缺失流头时的模型标识。
pub(super) fn prepare_dispatch(
    info: ModelInfo,
    retry: RetryHint,
    generation: Option<[u8; 32]>,
    dispatch: impl FnOnce(AdapterCall) -> ChunkStream + Send + 'static,
) -> PreparedCall {
    let fallback_header = BlockHeader {
        attempt_id: 1,
        message_id: None,
        model_request_id: None,
        generation,
        resolved_model_id: info.model.model_id.clone(),
        resolved_model_name: None,
        logical_model_id: None,
        logical_model_name: None,
    };
    PreparedCall::new(
        info,
        retry,
        None,
        SingleDispatch(Mutex::new(Some(Box::new(move |input| {
            identify_replies(dispatch(input), fallback_header)
        })))),
    )
}

/// 在适配器重试后给每个可见尝试分配回复 ID，让对应的流头和成功终态使用同一个 ID。
fn identify_replies(mut source: ChunkStream, mut fallback: BlockHeader) -> ChunkStream {
    Box::pin(async_stream::stream! {
        let mut current: Option<(u32, String)> = None;
        while let Some(chunk) = source.next().await {
            match chunk {
                Chunk::BlockStart(mut header) => {
                    if !matches!(&current, Some((attempt, _)) if *attempt == header.attempt_id) {
                        current = Some((header.attempt_id, Uuid::new_v4().to_string()));
                    }
                    header.message_id = current.as_ref().map(|(_, id)| id.clone());
                    yield Chunk::BlockStart(header);
                }
                Chunk::Finish(mut result) => {
                    if let Ok(reply) = &mut result {
                        reply.message_id = Some(
                            current.take().map_or_else(|| Uuid::new_v4().to_string(), |(_, id)| id),
                        );
                    }
                    yield Chunk::Finish(result);
                    return;
                }
                chunk => {
                    if current.is_none() && matches!(
                        chunk,
                        Chunk::TextDelta { .. } | Chunk::ReasoningDelta { .. }
                            | Chunk::ToolCallDelta { .. } | Chunk::BlockCompleted { .. }
                    ) {
                        let id = Uuid::new_v4().to_string();
                        fallback.message_id = Some(id.clone());
                        current = Some((fallback.attempt_id, id));
                        yield Chunk::BlockStart(fallback.clone());
                    }
                    yield chunk;
                }
            }
        }
    })
}

struct SingleDispatch(Mutex<Option<Dispatch>>);

impl PreparedCallBackend for SingleDispatch {
    /// 取走唯一一次分发机会，首轮轮询时才执行出站。源流提前结束时补发截断终态。
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        let Some(dispatch) = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        else {
            return failed(already_dispatched());
        };
        Box::pin(
            stream::once(async move {
                if input.signal.is_cancelled() {
                    return failed(ErrorCategory::Cancelled.into());
                }
                let source = dispatch(input);
                Box::pin(stream::unfold(Some(source), |source| async {
                    let mut source = source?;
                    match source.next().await {
                        Some(chunk @ Chunk::Finish(_)) => Some((chunk, None)),
                        Some(chunk) => Some((chunk, Some(source))),
                        None => Some((Chunk::Finish(Err(truncated())), None)),
                    }
                })) as ChunkStream
            })
            .flatten(),
        )
    }

    /// 消费同一套分片，只把终态返回给调用方。上游传输方式由准备阶段的控制项决定。
    fn complete(&self, input: AdapterCall) -> PreparedCompletion<'_> {
        Box::pin(async move {
            let mut stream = self.stream(input);
            while let Some(chunk) = stream.next().await {
                if let Chunk::Finish(reply) = chunk {
                    return reply;
                }
            }
            Err(truncated())
        })
    }
}

fn already_dispatched() -> CallFailure {
    let mut failure = CallFailure::from(ErrorCategory::Conflict);
    failure.error_code = Some(INVALID_PREPARED_CALL.to_owned());
    failure
}

fn truncated() -> CallFailure {
    ModelFailure::from_detail(ModelFailureDetail::Truncated).into()
}

fn failed(error: CallFailure) -> ChunkStream {
    Box::pin(stream::iter([Chunk::Finish(Err(error))]))
}

#[cfg(test)]
#[path = "../tests/unit/prepared_call.rs"]
mod tests;
