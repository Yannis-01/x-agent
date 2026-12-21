//! 工具批次的纯数据部分：单个调用的准备结果、执行方式判定、按调用顺序归并结果。
//!
//! 这里不发起任何工具调用，也不读取取消令牌；何时准备、何时执行由
//! `tool_execution_invoke.rs` 决定。

use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::structured_model::ContentBlock;
use std::collections::BTreeMap;

/// 一个待执行调用必须如何与其他调用相处。
///
/// 取值来自工具运行时对这次调用给出的执行模式；查询执行模式出错时为 [`Self::Unknown`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::v2::loop_runtime) enum CallEffect {
    /// 可以与其他调用同时执行。
    Parallel,
    /// 必须独占执行：它执行期间不能有其他工具运行。
    Exclusive,
    /// 工具运行时没有回答这次调用的执行模式。
    Unknown,
}

/// 一批调用如何执行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::v2::loop_runtime) enum BatchMode {
    /// 全部待执行的调用一起放行，等它们全部返回。
    Parallel,
    /// 按调用顺序逐个准备和执行，前一个返回之后才开始下一个。
    Sequential,
}

/// 本轮一个调用在准备之后的去向：已经有了结果，或者等待执行。
///
/// `T` 是待执行调用在执行阶段需要携带的数据。
pub(in crate::v2::loop_runtime) enum PreparedSlot<T> {
    /// 准备阶段就已经确定了结果，没有待执行的调用，也没有执行模式。
    Settled(ToolResult),
    /// 准备得到了一个待执行的调用。
    Runnable {
        /// 这次调用必须如何与其他调用相处。
        effect: CallEffect,
        /// 待执行的调用，执行时交给工具运行时。
        call: T,
    },
}

impl<T> PreparedSlot<T> {
    /// 返回这个调用是否要求整批逐个执行：必须独占执行，或者执行方式未知。
    ///
    /// 准备阶段已有结果的调用没有执行方式，不参与判定，所以返回假。
    pub(in crate::v2::loop_runtime) fn requires_sequential(&self) -> bool {
        matches!(
            self,
            Self::Runnable {
                effect: CallEffect::Exclusive | CallEffect::Unknown,
                ..
            }
        )
    }
}

/// 判定一批调用如何执行。
///
/// 只要有一个待执行的调用必须独占执行，或者它的执行方式未知，整批就逐个执行；
/// 准备阶段已有结果的调用没有执行模式，不参与判定。
pub(in crate::v2::loop_runtime) fn batch_mode<T>(batch: &[PreparedSlot<T>]) -> BatchMode {
    if batch.iter().any(PreparedSlot::requires_sequential) {
        BatchMode::Sequential
    } else {
        BatchMode::Parallel
    }
}

/// 一批调用的结果槽位：每个调用按它在批次里的位置有一个槽位。
///
/// 等待期间每个任务只写自己的槽位，不持有任何锁。
pub(in crate::v2::loop_runtime) struct ResultSlots<T> {
    /// 按调用顺序排列的槽位；还没有结果的槽位为空。
    slots: Vec<Option<T>>,
}

impl<T> ResultSlots<T> {
    /// 按调用数量建立槽位，初始全部为空。
    pub(in crate::v2::loop_runtime) fn new(len: usize) -> Self {
        // 逐个放入空槽位：`vec![None; len]` 需要元素可克隆，而待执行的调用不需要克隆。
        let mut slots = Vec::new();
        for _ in 0..len {
            slots.push(None);
        }
        Self { slots }
    }

    /// 把一个结果写进它所在位置的槽位。
    pub(in crate::v2::loop_runtime) fn put(&mut self, index: usize, result: T) {
        if let Some(slot) = self.slots.get_mut(index) {
            *slot = Some(result);
        }
    }

    /// 返回槽位的数量，也就是这一批调用的数量。
    pub(in crate::v2::loop_runtime) fn len(&self) -> usize {
        self.slots.len()
    }

    /// 按调用顺序取出全部结果；还有调用没有结果时返回 `None`。
    pub(in crate::v2::loop_runtime) fn collect_in_call_order(self) -> Option<Vec<T>> {
        self.slots.into_iter().collect()
    }
}

/// 本轮的工具调用，按模型给出的顺序排列。
///
/// 它只记录模型给出了哪些调用以及它们最终的结果。准备凭据和执行进度属于执行过程，
/// 由批次执行器在上面的 [`PreparedSlot`] 和 [`ResultSlots`] 里局部持有。
#[derive(Default)]
pub(in crate::v2::loop_runtime) struct ToolBatch {
    /// 按模型回复中的顺序排列的调用。
    pub(in crate::v2::loop_runtime) calls: Vec<ToolCall>,
}

impl ToolBatch {
    /// 从模型正常结束的回复内容构造批次，每个调用记住它在内容块里的下标。
    ///
    /// 同一调用标识只允许出现一次；参数冲突属于协议错误，返回空批次让调用方按
    /// 无效请求结算。
    pub(in crate::v2::loop_runtime) fn from_content(content: &[ContentBlock]) -> Self {
        let mut calls: Vec<ToolCall> = Vec::new();
        for block in content {
            let Some(call) = ToolCall::from_block(block) else {
                continue;
            };
            if let Some(existing) = calls.iter().find(|existing| existing.id == call.id) {
                if existing.name != call.name || existing.arguments != call.arguments {
                    return Self::default();
                }
                continue;
            }
            calls.push(call);
        }
        Self { calls }
    }

    /// 是否每个调用都有了结果。
    pub(in crate::v2::loop_runtime) fn is_settled(&self) -> bool {
        self.calls.iter().all(|call| call.result.is_some())
    }

    /// 按调用顺序返回全部结果；还有调用没有结果时返回空，不返回不完整的列表。
    pub(in crate::v2::loop_runtime) fn results(&self) -> Option<Vec<&ToolResult>> {
        self.calls.iter().map(|call| call.result.as_ref()).collect()
    }

    /// 写入一个调用的结果。
    pub(in crate::v2::loop_runtime) fn set_result(&mut self, index: usize, result: ToolResult) {
        if let Some(call) = self.calls.get_mut(index) {
            call.result = Some(result);
        }
    }

    /// 为每个调用补上它在会话中的内容块位置。位置按回复消息标识记录，
    /// 这里按调用标识对应；没有记录位置的调用保持为空。
    pub(in crate::v2::loop_runtime) fn set_locations(
        &mut self,
        locations: &BTreeMap<String, ev::BlockLocation>,
    ) {
        for call in &mut self.calls {
            call.location = locations.get(&call.id).cloned();
        }
    }
}

/// 一个工具调用：模型给出的原始内容、它在回复中的位置，以及最终结果。
pub(in crate::v2::loop_runtime) struct ToolCall {
    /// 模型给出的调用标识，工具结果用它对应。
    pub(in crate::v2::loop_runtime) id: String,
    /// 被调用的工具名。
    pub(in crate::v2::loop_runtime) name: String,
    /// 模型给出的原始参数。
    pub(in crate::v2::loop_runtime) arguments: serde_json::Value,
    /// 内容块在会话中的位置，工具调用事件用它定位；回复没有正常结束时为空。
    pub(in crate::v2::loop_runtime) location: Option<ev::BlockLocation>,
    /// 最终结果；执行期间为空。
    pub(in crate::v2::loop_runtime) result: Option<ToolResult>,
}

impl ToolCall {
    /// 从模型回复中下标为 `index` 的内容块构造调用；不是工具调用块时返回空。
    pub(in crate::v2::loop_runtime) fn from_block(block: &ContentBlock) -> Option<Self> {
        match block {
            ContentBlock::ToolUse {
                id, name, input, ..
            } => Some(Self {
                id: id.clone(),
                name: name.clone(),
                arguments: input.clone(),
                location: None,
                result: None,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/v2/loop_runtime/tool_batch.rs"]
mod tests;
