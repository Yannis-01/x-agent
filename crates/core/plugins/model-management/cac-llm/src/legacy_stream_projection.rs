//! 将适配器解码后的内容增量和完整块投影为旧 SDK 可消费的有序事件。

use core_contracts::ModelRef;
use core_contracts::{
    CallContext, ErrorCategory, LegacyModelEvent, LegacyModelEventSink, ModelAction, ModelChunk,
    ModelChunkStream, ModelContentBlock, ModelFailure, ModelReply, ModelStreamHeader,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tool_execution_contracts::services::text_tool_name;

const CANCELLATION_POLL: Duration = Duration::from_millis(10);
static NEXT_MESSAGE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn project<'a>(
    source: ModelChunkStream<'a>,
    model: ModelRef,
    context: CallContext,
    sink: Arc<dyn LegacyModelEventSink>,
) -> ModelChunkStream<'a> {
    let state = Projection {
        source,
        model_id: model.model_id,
        context,
        sink,
        message_header: None,
        message_started: false,
        pending_empty_blocks: Vec::new(),
        blocks: BTreeMap::new(),
    };
    Box::pin(stream::unfold(Some(state), |state| async move {
        let mut state = state?;
        let chunk = state.source.next().await?;
        if let Err(mut failure) = state.publish_chunk(&chunk).await {
            let validated_usage = match &chunk {
                ModelChunk::BlockCompleted {
                    validated_usage, ..
                } => *validated_usage,
                ModelChunk::Finish(Ok(reply)) => Some(reply.usage),
                _ => None,
            };
            failure.usage = validated_usage.or(failure.usage);
            return Some((ModelChunk::Finish(Err(failure)), None));
        }
        let next = (!matches!(chunk, ModelChunk::Finish(_))).then_some(state);
        Some((chunk, next))
    }))
}

enum BlockState {
    TextStarted(String),
    CompletedText(String),
    CompletedTool,
}

struct Projection<'a> {
    source: ModelChunkStream<'a>,
    model_id: String,
    context: CallContext,
    sink: Arc<dyn LegacyModelEventSink>,
    message_header: Option<Value>,
    message_started: bool,
    pending_empty_blocks: Vec<LegacyModelEvent>,
    blocks: BTreeMap<u32, BlockState>,
}

impl Projection<'_> {
    async fn publish_chunk(&mut self, chunk: &ModelChunk) -> Result<(), ModelFailure> {
        let mut events = Vec::new();
        match chunk {
            ModelChunk::BlockStart(header) => {
                // 只有尝试元数据时，兼容出口仍没有接纳任何可见输出。
                self.message_header(Some(header));
                return Ok(());
            }
            ModelChunk::TextDelta { block_index, text } if !text.is_empty() => {
                self.text_delta(*block_index, text, &mut events)?;
            }
            ModelChunk::BlockCompleted {
                block_index, block, ..
            } => {
                self.complete_block(*block_index, block, &mut events)?;
                if !self.message_started
                    && matches!(block, ModelContentBlock::Text { text } if text.is_empty())
                {
                    self.pending_empty_blocks.append(&mut events);
                    return Ok(());
                }
            }
            ModelChunk::Finish(Ok(reply)) => {
                if self.blocks.is_empty() {
                    let block = match &reply.action {
                        ModelAction::Final(text) => ModelContentBlock::Text { text: text.clone() },
                        ModelAction::TextTool(call) => ModelContentBlock::ToolUse {
                            id: call.call_id.clone(),
                            name: text_tool_name(call.operation).into(),
                            input: json!({ "text": call.text }),
                        },
                    };
                    self.complete_block(0, &block, &mut events)?;
                } else {
                    self.complete_pending_text(&reply.action, &mut events)?;
                }
                self.finish_message(reply, &mut events);
            }
            ModelChunk::Finish(Err(failure)) => {
                if failure.category != ErrorCategory::Cancelled {
                    let message = self.message_header(None).clone();
                    // 兼容出口拒绝错误通知时，仍保留原始终态和已确认用量。
                    let _ = publish_batch(
                        &self.context,
                        self.sink.as_ref(),
                        vec![LegacyModelEvent::Assistant {
                            message,
                            error: Some(failure.public_code().into()),
                        }],
                    )
                    .await;
                }
                return Ok(());
            }
            _ => {}
        }
        if events.is_empty() {
            return Ok(());
        }
        if !self.message_started {
            let message = self.message_header(None).clone();
            let mut first_batch = vec![stream_event(json!({
                "type": "message_start",
                "message": message
            }))];
            first_batch.append(&mut self.pending_empty_blocks);
            first_batch.append(&mut events);
            events = first_batch;
            self.message_started = true;
        }
        publish_batch(&self.context, self.sink.as_ref(), events).await
    }

    fn message_header(&mut self, header: Option<&ModelStreamHeader>) -> &Value {
        self.message_header.get_or_insert_with(|| {
            let id = header
                .and_then(|header| header.message_id.as_deref())
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let sequence = NEXT_MESSAGE_ID.fetch_add(1, Ordering::Relaxed);
                    format!("msg_{}_{}", self.context.request_id, sequence)
                });
            let model = header
                .and_then(|header| header.model_id.as_deref())
                .filter(|id| !id.is_empty())
                .unwrap_or(&self.model_id);
            json!({
                "id": id,
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": { "input_tokens": 0, "output_tokens": 0 }
            })
        })
    }

    fn text_delta(
        &mut self,
        index: u32,
        text: &str,
        events: &mut Vec<LegacyModelEvent>,
    ) -> Result<(), ErrorCategory> {
        match self.blocks.entry(index) {
            Entry::Vacant(entry) => {
                entry.insert(BlockState::TextStarted(text.into()));
                events.push(block_start(index, json!({ "type": "text", "text": "" })));
            }
            Entry::Occupied(mut entry) => match entry.get_mut() {
                BlockState::TextStarted(started) => started.push_str(text),
                _ => return Err(ErrorCategory::Validation),
            },
        }
        events.push(block_delta(
            index,
            json!({ "type": "text_delta", "text": text }),
        ));
        Ok(())
    }

    fn complete_block(
        &mut self,
        index: u32,
        block: &ModelContentBlock,
        events: &mut Vec<LegacyModelEvent>,
    ) -> Result<(), ErrorCategory> {
        let previous = self.blocks.get(&index);
        if matches!(
            previous,
            Some(BlockState::CompletedText(_) | BlockState::CompletedTool)
        ) {
            return Err(ErrorCategory::Validation);
        }
        let (snapshot, nonempty) = match block {
            ModelContentBlock::Text { text } => {
                if previous.is_none() {
                    events.push(block_start(index, json!({ "type": "text", "text": "" })));
                    if !text.is_empty() {
                        events.push(block_delta(
                            index,
                            json!({ "type": "text_delta", "text": text }),
                        ));
                    }
                }
                self.blocks
                    .insert(index, BlockState::CompletedText(text.clone()));
                (json!({ "type": "text", "text": text }), !text.is_empty())
            }
            ModelContentBlock::ToolUse { id, name, input } => {
                if previous.is_some() || id.is_empty() || name.is_empty() || !input.is_object() {
                    return Err(ErrorCategory::Validation);
                }
                events.push(block_start(
                    index,
                    json!({ "type": "tool_use", "id": id, "name": name, "input": {} }),
                ));
                events.push(block_delta(
                    index,
                    json!({ "type": "input_json_delta", "partial_json": input.to_string() }),
                ));
                self.blocks.insert(index, BlockState::CompletedTool);
                (
                    json!({ "type": "tool_use", "id": id, "name": name, "input": input }),
                    true,
                )
            }
        };
        if nonempty {
            let mut message = self.message_header(None).clone();
            message["content"] = json!([snapshot.clone()]);
            events.push(LegacyModelEvent::Assistant {
                message,
                error: None,
            });
        }
        events.push(stream_event(json!({
            "type": "content_block_stop",
            "index": index,
            "content_block": snapshot
        })));
        Ok(())
    }

    fn complete_pending_text(
        &mut self,
        action: &ModelAction,
        events: &mut Vec<LegacyModelEvent>,
    ) -> Result<(), ErrorCategory> {
        if !self
            .blocks
            .values()
            .any(|state| matches!(state, BlockState::TextStarted(_)))
        {
            return Ok(());
        }
        let ModelAction::Final(final_text) = action else {
            return Err(ErrorCategory::Validation);
        };
        let mut remaining = final_text.as_str();
        let mut pending = Vec::new();
        for (&index, state) in &self.blocks {
            let text = match state {
                BlockState::TextStarted(text) => {
                    pending.push((index, text.clone()));
                    text
                }
                BlockState::CompletedText(text) => text,
                BlockState::CompletedTool => return Err(ErrorCategory::Validation),
            };
            remaining = remaining
                .strip_prefix(text.as_str())
                .ok_or(ErrorCategory::Validation)?;
        }
        if !remaining.is_empty() {
            // A terminal-only suffix belongs to the last block if it is still open.
            let (index, text) = pending
                .last_mut()
                .filter(|(index, _)| {
                    self.blocks
                        .last_key_value()
                        .is_some_and(|(last, _)| last == index)
                })
                .ok_or(ErrorCategory::Validation)?;
            events.push(block_delta(
                *index,
                json!({ "type": "text_delta", "text": remaining }),
            ));
            text.push_str(remaining);
        }
        for (index, text) in pending {
            self.complete_block(index, &ModelContentBlock::Text { text }, events)?;
        }
        Ok(())
    }

    fn finish_message(&self, reply: &ModelReply, events: &mut Vec<LegacyModelEvent>) {
        let reason = match &reply.action {
            ModelAction::Final(_) => "end_turn",
            ModelAction::TextTool(_) => "tool_use",
        };
        let usage = reply.usage;
        let uncached_input = usage.input_tokens.saturating_sub(usage.cached_input_tokens);
        events.extend([
            stream_event(json!({
                "type": "message_delta",
                "delta": { "stop_reason": reason, "stop_sequence": null },
                "usage": {
                    "input_tokens": uncached_input,
                    "output_tokens": usage.output_tokens,
                    "cache_read_input_tokens": usage.cached_input_tokens,
                    "cache_creation_input_tokens": 0
                }
            })),
            stream_event(json!({ "type": "message_stop" })),
        ]);
    }
}

fn stream_event(event: Value) -> LegacyModelEvent {
    LegacyModelEvent::StreamEvent { event }
}

fn block_start(index: u32, block: Value) -> LegacyModelEvent {
    stream_event(json!({
        "type": "content_block_start",
        "index": index,
        "content_block": block
    }))
}

fn block_delta(index: u32, delta: Value) -> LegacyModelEvent {
    stream_event(json!({
        "type": "content_block_delta",
        "index": index,
        "delta": delta
    }))
}

async fn publish_batch(
    context: &CallContext,
    sink: &dyn LegacyModelEventSink,
    events: Vec<LegacyModelEvent>,
) -> Result<(), ModelFailure> {
    if context.is_cancelled() {
        return Err(ErrorCategory::Cancelled.into());
    }
    if Instant::now() >= context.deadline {
        return Err(ErrorCategory::Timeout.into());
    }
    let wait_for_cancel = async {
        while !context.is_cancelled() {
            tokio::time::sleep(CANCELLATION_POLL).await;
        }
    };
    let deadline = tokio::time::Instant::from_std(context.deadline);
    tokio::select! {
        biased;
        _ = wait_for_cancel => Err(ErrorCategory::Cancelled.into()),
        result = tokio::time::timeout_at(deadline, sink.publish_batch(events)) => {
            result.map_err(|_| ErrorCategory::Timeout)?
        }
    }
}
