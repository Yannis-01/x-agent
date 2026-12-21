//! 一次模型调用的数据：请求从装配到提交的状态，以及与流式、非流式无关的最终结果。

use crate::v2::loop_runtime::tools::batch::ToolBatch;
use agent_runtime_contracts::execution_and_scheduling::LoopErrorReason;
use core_contracts::structured_model::{AdapterMessage, ContentBlock, SystemBlock, ToolSchema};
use core_contracts::{ErrorCategory, ModelRef, ModelUsage, RequestId};

/// 一个内容块和它在模型回复中的位置索引。
pub(in crate::v2::loop_runtime) struct ContentSlot {
    /// 内容块在回复中的原始位置。
    pub(in crate::v2::loop_runtime) index: u32,
    /// 该位置已完成的内容块。
    pub(in crate::v2::loop_runtime) block: ContentBlock,
}

/// 一次模型调用：请求的工作状态和调用结束后的结果。
#[derive(Default)]
pub(in crate::v2::loop_runtime) struct LlmCall {
    /// 请求从未装配、已装配到已提交的状态。
    pub(in crate::v2::loop_runtime) request: LlmRequestState,
    /// 调用结束后的结果；调用进行期间为空。
    pub(in crate::v2::loop_runtime) outcome: Option<LlmOutcome>,
}

/// 模型请求的工作状态。
pub(in crate::v2::loop_runtime) enum LlmRequestState {
    /// 本轮还没有完成上下文装配。
    Unprepared,
    /// 已经装配、等待提交的请求，提交前可以整体替换。
    Prepared(LlmRequest),
    /// 请求已经交给模型服务。完整上下文随之交出，这里只保留请求标识。
    Submitted(LlmRequestSummary),
}

impl Default for LlmRequestState {
    /// 新开启的轮次还没有装配请求。
    fn default() -> Self {
        Self::Unprepared
    }
}

/// 已提交的模型请求的摘要。
pub(in crate::v2::loop_runtime) struct LlmRequestSummary {
    /// 已提交请求的标识。
    pub(in crate::v2::loop_runtime) request_id: RequestId,
}

/// 等待提交的模型请求。
pub(in crate::v2::loop_runtime) struct LlmRequest {
    /// 本次请求的标识，由引擎分配。
    pub(in crate::v2::loop_runtime) request_id: RequestId,
    /// 请求来源：主线程为 main，子代理为 subagent。
    pub(in crate::v2::loop_runtime) query_source: String,
    /// 要使用的模型；为空时由模型服务选择。
    pub(in crate::v2::loop_runtime) model: Option<ModelRef>,
    /// 本次请求的系统提示块。
    pub(in crate::v2::loop_runtime) system_prompt: Vec<SystemBlock>,
    /// 本次请求的消息，按顺序排列。
    pub(in crate::v2::loop_runtime) messages: Vec<AdapterMessage>,
    /// 本次请求向模型声明的工具。
    pub(in crate::v2::loop_runtime) tools: Vec<ToolSchema>,
    /// 单次请求的参数，未设置的项使用模型默认值。
    pub(in crate::v2::loop_runtime) options: LlmOptions,
}

/// 单次模型请求的参数。
#[derive(Clone, Default)]
pub(in crate::v2::loop_runtime) struct LlmOptions {
    /// 输出 token 上限。
    pub(in crate::v2::loop_runtime) max_output_tokens: Option<u64>,
}

/// 一次模型调用的最终结果。流式时内容块逐个到达，非流式时一次到达，最终都是这个结构。
pub(in crate::v2::loop_runtime) struct LlmOutcome {
    /// 模型最终返回的内容块，按顺序排列。
    pub(in crate::v2::loop_runtime) content: Vec<ContentBlock>,
    /// 模型报告的用量；为空表示没有报告。
    pub(in crate::v2::loop_runtime) usage: Option<ModelUsage>,
    /// 调用的结束方式。
    pub(in crate::v2::loop_runtime) status: LlmStatus,
}

/// 模型调用的结束方式。
pub(in crate::v2::loop_runtime) enum LlmStatus {
    /// 模型正常结束。
    Completed,
    /// 调用失败，带归一后的错误类别；本轮按它对应的原因结算。
    Failed(ErrorCategory),
    /// 调用被取消。
    Cancelled,
}

impl LlmOutcome {
    /// 模型正常结束时构造结果。
    pub(in crate::v2::loop_runtime) fn completed(
        content: Vec<ContentBlock>,
        usage: ModelUsage,
    ) -> Self {
        Self {
            content,
            usage: Some(usage),
            status: LlmStatus::Completed,
        }
    }

    /// 模型调用失败时构造结果，保留失败前已经完成的内容块。
    pub(in crate::v2::loop_runtime) fn failed(
        content: Vec<ContentBlock>,
        usage: Option<ModelUsage>,
        category: ErrorCategory,
    ) -> Self {
        Self {
            content,
            usage,
            status: LlmStatus::Failed(category),
        }
    }

    /// 调用被取消时构造结果，保留取消前已经完成的内容块。
    pub(in crate::v2::loop_runtime) fn cancelled(
        content: Vec<ContentBlock>,
        usage: Option<ModelUsage>,
    ) -> Self {
        Self {
            content,
            usage,
            status: LlmStatus::Cancelled,
        }
    }

    /// 调用失败时对应的结算原因。上下文是否超限由调用方按模型给出的细节另行判断。
    pub(in crate::v2::loop_runtime) fn failure_reason(&self) -> Option<LoopErrorReason> {
        match &self.status {
            LlmStatus::Failed(category) => Some(match category {
                ErrorCategory::Cancelled => LoopErrorReason::Cancelled,
                ErrorCategory::Validation => LoopErrorReason::InvalidRequest,
                ErrorCategory::Timeout | ErrorCategory::RateLimited => LoopErrorReason::Transient,
                _ => LoopErrorReason::HandlerFailed,
            }),
            LlmStatus::Completed | LlmStatus::Cancelled => None,
        }
    }

    /// 调用是否正常结束。
    pub(in crate::v2::loop_runtime) fn is_completed(&self) -> bool {
        matches!(self.status, LlmStatus::Completed)
    }

    /// 内容里是否有工具调用块。
    pub(in crate::v2::loop_runtime) fn has_tool_calls(&self) -> bool {
        self.content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
    }

    /// 从结果构造本轮的工具批次。只有正常结束的结果才会产生待执行的调用。
    pub(in crate::v2::loop_runtime) fn tool_batch(&self) -> ToolBatch {
        if !self.is_completed() {
            return ToolBatch::default();
        }
        ToolBatch::from_content(&self.content)
    }

    /// 拼接全部正文，块之间不加分隔。
    pub(in crate::v2::loop_runtime) fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

impl LlmRequestState {
    /// 已提交请求的标识；请求尚未提交时为空。
    pub(in crate::v2::loop_runtime) fn request_id(&self) -> Option<&RequestId> {
        match self {
            Self::Submitted(summary) => Some(&summary.request_id),
            Self::Unprepared | Self::Prepared(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/v2/loop_runtime/tool_batch_data.rs"]
mod tool_batch_data_tests;
