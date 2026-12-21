//! Single-dispatch execution for an already bound model route.
use crate::model_events::SessionModelEvents;
use core_contracts::ErrorCategory;
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, BlockHeader, CallFailure, CallPurpose, Chunk, ChunkStream, ContentBlock,
    ContentBlockType, INVALID_PREPARED_CALL, ModelInfo, PreparedCall, PreparedCallBackend,
    PreparedCompletion, RetryHint,
};
use std::collections::HashSet;
use std::sync::Mutex;
use uuid::Uuid;

type Dispatch = Box<dyn FnOnce(AdapterCall) -> ChunkStream + Send>;

/// 把已绑定模型的元数据和一次性分发闭包装入准备句柄，并准备缺失流头时的模型标识。
pub(super) fn prepare_dispatch(
    info: ModelInfo,
    retry: RetryHint,
    generation: Option<[u8; 32]>,
    events: Option<SessionModelEvents>,
    dispatch: impl FnOnce(AdapterCall, Option<&SessionModelEvents>) -> ChunkStream + Send + 'static,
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
            let events = events.filter(|_| input.purpose == CallPurpose::Primary);
            let replies = identify_replies(dispatch(input, events.as_ref()), fallback_header);
            let replies = terminate_truncated_stream(replies);
            match events {
                Some(events) => events.observe_result(replies),
                None => replies,
            }
        })))),
    )
}

/// 为每次可见尝试分配回复 ID，并在每个内容块首次交付时发出开始分片。
fn identify_replies(mut source: ChunkStream, mut fallback: BlockHeader) -> ChunkStream {
    Box::pin(async_stream::stream! {
        let mut current: Option<(u32, String)> = None;
        let mut started_blocks = HashSet::new();
        while let Some(chunk) = source.next().await {
            match chunk {
                Chunk::Start(mut header) => {
                    if matches!(&current, Some((attempt, _)) if *attempt == header.attempt_id) {
                        continue;
                    }
                    let id = Uuid::new_v4().to_string();
                    header.message_id = Some(id.clone());
                    current = Some((header.attempt_id, id));
                    started_blocks.clear();
                    yield Chunk::Start(header);
                }
                Chunk::Finish(mut result) => {
                    if let Ok(reply) = &mut result {
                        let id = match current.take() {
                            Some((_, id)) => id,
                            None => {
                                let id = Uuid::new_v4().to_string();
                                fallback.message_id = Some(id.clone());
                                yield Chunk::Start(fallback);
                                id
                            }
                        };
                        reply.message_id = Some(id);
                        if started_blocks.is_empty() {
                            for (index, block) in reply.content.iter().enumerate() {
                                let block_index = index as u32;
                                yield Chunk::BlockStart {
                                    block_index,
                                    r#type: completed_block_type(block),
                                };
                                yield Chunk::BlockCompleted { block_index, block: block.clone() };
                            }
                        }
                    }
                    yield Chunk::Finish(result);
                    return;
                }
                chunk => {
                    let block_index = match &chunk {
                        Chunk::BlockStart { block_index, .. }
                        | Chunk::TextDelta { block_index, .. }
                        | Chunk::ReasoningDelta { block_index, .. }
                        | Chunk::ToolCallDelta { block_index, .. }
                        | Chunk::BlockCompleted { block_index, .. } => Some(*block_index),
                        Chunk::Usage(_) => None,
                        _ => {
                            yield chunk;
                            continue;
                        }
                    };
                    if current.is_none() {
                        let id = Uuid::new_v4().to_string();
                        fallback.message_id = Some(id.clone());
                        current = Some((fallback.attempt_id, id));
                        yield Chunk::Start(fallback.clone());
                    }
                    if let Some(block_index) = block_index {
                        let first = started_blocks.insert(block_index);
                        if matches!(chunk, Chunk::BlockStart { .. }) {
                            if !first {
                                continue;
                            }
                        } else if first {
                            yield Chunk::BlockStart {
                                block_index,
                                r#type: initial_block_type(&chunk),
                            };
                        }
                    }
                    yield chunk;
                }
            }
        }
    })
}

fn initial_block_type(chunk: &Chunk) -> ContentBlockType {
    match chunk {
        Chunk::TextDelta { .. } => ContentBlockType::Text,
        Chunk::ReasoningDelta { .. } => ContentBlockType::Reasoning,
        Chunk::ToolCallDelta { delta, .. } => ContentBlockType::ToolUse {
            id: delta.id.clone(),
            name: delta.name.clone(),
        },
        Chunk::BlockCompleted { block, .. } => completed_block_type(block),
        _ => unreachable!("only content chunks start blocks"),
    }
}

fn completed_block_type(block: &ContentBlock) -> ContentBlockType {
    match block {
        ContentBlock::Text { .. } => ContentBlockType::Text,
        ContentBlock::Thinking { .. } => ContentBlockType::Reasoning,
        ContentBlock::RedactedThinking { .. } => ContentBlockType::RedactedThinking,
        ContentBlock::ToolUse { id, name, .. } => ContentBlockType::ToolUse {
            id: Some(id.clone()),
            name: Some(name.clone()),
        },
        ContentBlock::Image { .. } => ContentBlockType::Image,
        ContentBlock::ToolResult { .. } => ContentBlockType::ToolResult,
        _ => ContentBlockType::Extension,
    }
}

fn terminate_truncated_stream(source: ChunkStream) -> ChunkStream {
    Box::pin(stream::unfold(Some(source), |source| async {
        let mut source = source?;
        match source.next().await {
            Some(chunk @ Chunk::Finish(_)) => Some((chunk, None)),
            Some(chunk) => Some((chunk, Some(source))),
            None => Some((Chunk::Finish(Err(truncated())), None)),
        }
    }))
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
                dispatch(input)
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
    agent_model_inference_support::observation::Truncation::InternalStream
        .failure()
        .into()
}

fn failed(error: CallFailure) -> ChunkStream {
    Box::pin(stream::iter([Chunk::Finish(Err(error))]))
}

#[cfg(test)]
#[path = "../tests/unit/prepared_call.rs"]
mod tests;
