use crate::control::{ModelHookControl, ModelHookError};
use cordis_rs::Event;
use core_contracts::{CancellationToken, ModelRef};
use model_access_contracts::inference::{
    BlockHeader, Chunk, ContentBlock, ContentBlockType, ModelUsage, ReasoningDelta, ToolCallDelta,
};
use serde_json::Value;

/// 流式模型分片的可改写视图。
///
/// [`Chunk::Finish`] 不属于分片事件，成功与失败终态分别走 `post/model-request`
/// 与 `model-request/failed`。
#[derive(Clone, Debug, PartialEq)]
pub enum ModelChunkView {
    /// 试次头。
    Start(BlockHeader),
    /// 内容块开始。
    BlockStart {
        /// 内容块索引。
        block_index: u32,
        /// 内容块类型。
        block_type: ContentBlockType,
    },
    /// 可见文本增量。
    TextDelta {
        /// 内容块索引。
        block_index: u32,
        /// 新增文本。
        text: String,
    },
    /// 推理内容增量。
    ReasoningDelta {
        /// 内容块索引。
        block_index: u32,
        /// 推理增量。
        delta: ReasoningDelta,
    },
    /// 工具调用参数增量。
    ToolCallDelta {
        /// 内容块索引。
        block_index: u32,
        /// 工具调用增量。
        delta: ToolCallDelta,
    },
    /// 已完成的内容块。
    BlockCompleted {
        /// 内容块索引。
        block_index: u32,
        /// 完成的内容块。
        block: ContentBlock,
    },
    /// 用量更新。
    Usage(ModelUsage),
    /// 命名扩展事件。
    Extension {
        /// 关联的内容块索引。
        block_index: Option<u32>,
        /// 扩展类型。
        kind: String,
        /// 扩展载荷。
        payload: Value,
    },
}

impl ModelChunkView {
    /// 把适配器分片转成可改写视图；终态分片返回 `None`。
    pub fn from_chunk(chunk: &Chunk) -> Option<Self> {
        match chunk {
            Chunk::Start(header) => Some(Self::Start(header.clone())),
            Chunk::BlockStart {
                block_index,
                r#type,
            } => Some(Self::BlockStart {
                block_index: *block_index,
                block_type: r#type.clone(),
            }),
            Chunk::TextDelta { block_index, text } => Some(Self::TextDelta {
                block_index: *block_index,
                text: text.clone(),
            }),
            Chunk::ReasoningDelta { block_index, delta } => Some(Self::ReasoningDelta {
                block_index: *block_index,
                delta: delta.clone(),
            }),
            Chunk::ToolCallDelta { block_index, delta } => Some(Self::ToolCallDelta {
                block_index: *block_index,
                delta: delta.clone(),
            }),
            Chunk::BlockCompleted { block_index, block } => Some(Self::BlockCompleted {
                block_index: *block_index,
                block: block.clone(),
            }),
            Chunk::Usage(usage) => Some(Self::Usage(*usage)),
            Chunk::Extension {
                block_index,
                kind,
                payload,
            } => Some(Self::Extension {
                block_index: *block_index,
                kind: kind.clone(),
                payload: payload.clone(),
            }),
            Chunk::Finish(_) => None,
            _ => None,
        }
    }

    /// 转回适配器分片。
    pub fn into_chunk(self) -> Chunk {
        match self {
            Self::Start(header) => Chunk::Start(header),
            Self::BlockStart {
                block_index,
                block_type,
            } => Chunk::BlockStart {
                block_index,
                r#type: block_type,
            },
            Self::TextDelta { block_index, text } => Chunk::TextDelta { block_index, text },
            Self::ReasoningDelta { block_index, delta } => {
                Chunk::ReasoningDelta { block_index, delta }
            }
            Self::ToolCallDelta { block_index, delta } => {
                Chunk::ToolCallDelta { block_index, delta }
            }
            Self::BlockCompleted { block_index, block } => {
                Chunk::BlockCompleted { block_index, block }
            }
            Self::Usage(usage) => Chunk::Usage(usage),
            Self::Extension {
                block_index,
                kind,
                payload,
            } => Chunk::Extension {
                block_index,
                kind,
                payload,
            },
        }
    }

    /// 若当前分片是完成的内容块，返回索引与块。
    pub fn completed_block(&self) -> Option<(u32, &ContentBlock)> {
        match self {
            Self::BlockCompleted { block_index, block } => Some((*block_index, block)),
            _ => None,
        }
    }

    /// 替换完成的内容块。
    pub fn with_completed_block(mut self, replacement: ContentBlock) -> Self {
        if let Self::BlockCompleted { block, .. } = &mut self {
            *block = replacement;
        }
        self
    }

    /// 若当前分片是用量更新，返回用量。
    pub fn usage(&self) -> Option<ModelUsage> {
        match self {
            Self::Usage(usage) => Some(*usage),
            _ => None,
        }
    }

    /// 替换用量。
    pub fn with_usage(mut self, replacement: ModelUsage) -> Self {
        if let Self::Usage(usage) = &mut self {
            *usage = replacement;
        }
        self
    }
}

/// 流式分片到达时发布的 `model-chunk/received` waterfall。
pub struct ModelChunkEvent;

impl Event for ModelChunkEvent {
    const NAME: &'static str = "model-chunk/received";
    type Args = ModelChunkArgs;
    type Output = ModelChunkOutput;
}

/// `model-chunk/received` 的入参。
#[derive(Clone, Debug)]
pub struct ModelChunkArgs {
    /// 已解析的模型标识。
    pub model: ModelRef,
    /// 本次逻辑调用的尝试序号。
    pub attempt: u32,
    /// 发起本次调用的 Agent 标识；调用方未声明时为空。
    pub agent_id: Option<String>,
    /// 本次调用所属会话；调用方未绑定会话时为空。
    pub session_id: Option<String>,
    /// 到达的分片。
    pub chunk: ModelChunkView,
    /// 本次模型请求的取消令牌。
    pub cancellation: CancellationToken,
}

/// `model-chunk/received` 的决策。
#[derive(Clone, Debug, Default)]
pub struct ModelChunkOutput {
    /// 是否中止请求。
    pub abort: bool,
    /// 以自定义错误结束请求。
    pub error: Option<ModelHookError>,
    /// 改写后的分片。
    pub chunk: Option<ModelChunkView>,
}

impl ModelHookControl for ModelChunkOutput {
    fn abort(&self) -> bool {
        self.abort
    }

    fn error(&self) -> Option<&ModelHookError> {
        self.error.as_ref()
    }
}

/// 内容块完成时发布的 `model-block/completed` waterfall。
pub struct ModelBlockEvent;

impl Event for ModelBlockEvent {
    const NAME: &'static str = "model-block/completed";
    type Args = ModelBlockArgs;
    type Output = ModelBlockOutput;
}

/// `model-block/completed` 的入参。
#[derive(Clone, Debug)]
pub struct ModelBlockArgs {
    /// 已解析的模型标识。
    pub model: ModelRef,
    /// 本次逻辑调用的尝试序号。
    pub attempt: u32,
    /// 发起本次调用的 Agent 标识；调用方未声明时为空。
    pub agent_id: Option<String>,
    /// 本次调用所属会话；调用方未绑定会话时为空。
    pub session_id: Option<String>,
    /// 内容块索引。
    pub block_index: u32,
    /// 完成的正文、思考或工具调用块。
    pub block: ContentBlock,
    /// 本次模型请求的取消令牌。
    pub cancellation: CancellationToken,
}

/// `model-block/completed` 的决策。
#[derive(Clone, Debug, Default)]
pub struct ModelBlockOutput {
    /// 是否中止请求。
    pub abort: bool,
    /// 以自定义错误结束请求。
    pub error: Option<ModelHookError>,
    /// 改写后的内容块。
    pub block: Option<ContentBlock>,
}

impl ModelHookControl for ModelBlockOutput {
    fn abort(&self) -> bool {
        self.abort
    }

    fn error(&self) -> Option<&ModelHookError> {
        self.error.as_ref()
    }
}

/// 用量更新到达时发布的 `model-usage/updated` waterfall。
pub struct ModelUsageEvent;

impl Event for ModelUsageEvent {
    const NAME: &'static str = "model-usage/updated";
    type Args = ModelUsageArgs;
    type Output = ModelUsageOutput;
}

/// `model-usage/updated` 的入参。
#[derive(Clone, Debug)]
pub struct ModelUsageArgs {
    /// 已解析的模型标识。
    pub model: ModelRef,
    /// 本次逻辑调用的尝试序号。
    pub attempt: u32,
    /// 发起本次调用的 Agent 标识；调用方未声明时为空。
    pub agent_id: Option<String>,
    /// 本次调用所属会话；调用方未绑定会话时为空。
    pub session_id: Option<String>,
    /// 本次上报的用量。
    pub usage: ModelUsage,
    /// 本次模型请求的取消令牌。
    pub cancellation: CancellationToken,
}

/// `model-usage/updated` 的决策。
#[derive(Clone, Debug, Default)]
pub struct ModelUsageOutput {
    /// 是否中止请求。
    pub abort: bool,
    /// 以自定义错误结束请求。
    pub error: Option<ModelHookError>,
    /// 改写后的用量。
    pub usage: Option<ModelUsage>,
}

impl ModelHookControl for ModelUsageOutput {
    fn abort(&self) -> bool {
        self.abort
    }

    fn error(&self) -> Option<&ModelHookError> {
        self.error.as_ref()
    }
}
