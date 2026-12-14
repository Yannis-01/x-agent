use super::{ModelHookBus, aborted_failure, failure_from_hook};
use cac_llm_contracts::{
    ModelBlockArgs, ModelBlockEvent, ModelBlockOutput, ModelChunkArgs, ModelChunkEvent,
    ModelChunkOutput, ModelChunkView, ModelUsageArgs, ModelUsageEvent, ModelUsageOutput,
};
use core_contracts::{CancellationToken, ModelRef};
use model_access_contracts::inference::{CallFailure, Chunk, ContentBlock, ModelUsage};

/// 一次尝试开始时快照的分片事件订阅状态，避免逐分片扫描监听清单。
#[derive(Clone, Copy, Default)]
pub(crate) struct ChunkHookFlags {
    pub(crate) chunk: bool,
    pub(crate) block: bool,
    pub(crate) usage: bool,
}

pub(crate) fn chunk_hook_flags(bus: &ModelHookBus) -> ChunkHookFlags {
    ChunkHookFlags {
        chunk: bus.has_listeners::<ModelChunkEvent>(),
        block: bus.has_listeners::<ModelBlockEvent>(),
        usage: bus.has_listeners::<ModelUsageEvent>(),
    }
}

/// 对到达的流式分片依次派发分片、块完成与用量 hook。
pub(crate) async fn filter_chunk(
    bus: Option<&ModelHookBus>,
    flags: ChunkHookFlags,
    model: &ModelRef,
    attempt: u32,
    agent_id: Option<&str>,
    session_id: Option<&str>,
    cancellation: &CancellationToken,
    chunk: Chunk,
) -> Result<Chunk, CallFailure> {
    if !flags.chunk && !flags.block && !flags.usage {
        return Ok(chunk);
    }
    let Some(bus) = bus else {
        return Ok(chunk);
    };
    let Some(mut view) = ModelChunkView::from_chunk(&chunk) else {
        return Ok(chunk);
    };
    if flags.chunk {
        view = bus.chunk(model, attempt, agent_id, session_id, view, cancellation).await?;
    }
    if flags.block
        && let Some((block_index, block)) = view.completed_block()
    {
        let block = bus
            .block(
                model,
                attempt,
                agent_id,
                session_id,
                block_index,
                block.clone(),
                cancellation,
            )
            .await?;
        view = view.with_completed_block(block);
    }
    if flags.usage
        && let Some(usage) = view.usage()
    {
        let usage = bus.usage(model, attempt, agent_id, session_id, usage, cancellation).await?;
        view = view.with_usage(usage);
    }
    Ok(view.into_chunk())
}

impl ModelHookBus {
    async fn chunk(
        &self,
        model: &ModelRef,
        attempt: u32,
        agent_id: Option<&str>,
        session_id: Option<&str>,
        original: ModelChunkView,
        cancellation: &CancellationToken,
    ) -> Result<ModelChunkView, CallFailure> {
        let args = ModelChunkArgs {
            model: model.clone(),
            attempt,
            agent_id: agent_id.map(str::to_owned),
            session_id: session_id.map(str::to_owned),
            chunk: original.clone(),
            cancellation: cancellation.clone(),
        };
        let output = self
            .context
            .waterfall::<ModelChunkEvent, _, _>(args, |args| async move {
                Ok(ModelChunkOutput {
                    abort: false,
                    error: None,
                    chunk: Some(args.chunk),
                })
            })
            .await;
        match output {
            Ok(output) => {
                if let Some(error) = output.error.as_ref() {
                    return Err(failure_from_hook(error));
                }
                if output.abort {
                    return Err(aborted_failure());
                }
                Ok(output.chunk.unwrap_or(original))
            }
            Err(_) => Ok(original),
        }
    }

    async fn block(
        &self,
        model: &ModelRef,
        attempt: u32,
        agent_id: Option<&str>,
        session_id: Option<&str>,
        block_index: u32,
        original: ContentBlock,
        cancellation: &CancellationToken,
    ) -> Result<ContentBlock, CallFailure> {
        let args = ModelBlockArgs {
            model: model.clone(),
            attempt,
            agent_id: agent_id.map(str::to_owned),
            session_id: session_id.map(str::to_owned),
            block_index,
            block: original.clone(),
            cancellation: cancellation.clone(),
        };
        let output = self
            .context
            .waterfall::<ModelBlockEvent, _, _>(args, |args| async move {
                Ok(ModelBlockOutput {
                    abort: false,
                    error: None,
                    block: Some(args.block),
                })
            })
            .await;
        match output {
            Ok(output) => {
                if let Some(error) = output.error.as_ref() {
                    return Err(failure_from_hook(error));
                }
                if output.abort {
                    return Err(aborted_failure());
                }
                Ok(output.block.unwrap_or(original))
            }
            Err(_) => Ok(original),
        }
    }

    async fn usage(
        &self,
        model: &ModelRef,
        attempt: u32,
        agent_id: Option<&str>,
        session_id: Option<&str>,
        original: ModelUsage,
        cancellation: &CancellationToken,
    ) -> Result<ModelUsage, CallFailure> {
        let args = ModelUsageArgs {
            model: model.clone(),
            attempt,
            agent_id: agent_id.map(str::to_owned),
            session_id: session_id.map(str::to_owned),
            usage: original,
            cancellation: cancellation.clone(),
        };
        let output = self
            .context
            .waterfall::<ModelUsageEvent, _, _>(args, |args| async move {
                Ok(ModelUsageOutput {
                    abort: false,
                    error: None,
                    usage: Some(args.usage),
                })
            })
            .await;
        match output {
            Ok(output) => {
                if let Some(error) = output.error.as_ref() {
                    return Err(failure_from_hook(error));
                }
                if output.abort {
                    return Err(aborted_failure());
                }
                Ok(output.usage.unwrap_or(original))
            }
            Err(_) => Ok(original),
        }
    }
}
