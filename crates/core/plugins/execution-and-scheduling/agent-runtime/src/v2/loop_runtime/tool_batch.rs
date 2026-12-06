//! 工具批次的纯数据部分：单个调用的准备结果、执行方式判定、按调用顺序归并结果。
//!
//! 这里不发起任何工具调用，也不读取取消令牌；何时准备、何时执行由
//! `tool_execution_invoke.rs` 决定。

use agent_runtime_contracts::execution_and_scheduling::ToolResult;

/// 一个待执行调用必须如何与其他调用相处。
///
/// 取值来自工具运行时对这次调用给出的执行模式；查询执行模式出错时为 [`Self::Unknown`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CallEffect {
    /// 可以与其他调用同时执行。
    Parallel,
    /// 必须独占执行：它执行期间不能有其他工具运行。
    Exclusive,
    /// 工具运行时没有回答这次调用的执行模式。
    Unknown,
}

/// 一批调用如何执行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BatchMode {
    /// 全部待执行的调用一起放行，等它们全部返回。
    Parallel,
    /// 按调用顺序逐个准备和执行，前一个返回之后才开始下一个。
    Sequential,
}

/// 本轮一个调用在准备之后的去向：已经有了结果，或者等待执行。
///
/// `T` 是待执行调用在执行阶段需要携带的数据。
pub(super) enum PreparedSlot<T> {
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
    pub(super) fn requires_sequential(&self) -> bool {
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
pub(super) fn batch_mode<T>(batch: &[PreparedSlot<T>]) -> BatchMode {
    if batch.iter().any(PreparedSlot::requires_sequential) {
        BatchMode::Sequential
    } else {
        BatchMode::Parallel
    }
}

/// 一批调用的结果槽位：每个调用按它在批次里的位置有一个槽位。
///
/// 等待期间每个任务只写自己的槽位，不持有任何锁。
pub(super) struct ResultSlots<T> {
    /// 按调用顺序排列的槽位；还没有结果的槽位为空。
    slots: Vec<Option<T>>,
}

impl<T> ResultSlots<T> {
    /// 按调用数量建立槽位，初始全部为空。
    pub(super) fn new(len: usize) -> Self {
        // 逐个放入空槽位：`vec![None; len]` 需要元素可克隆，而待执行的调用不需要克隆。
        let mut slots = Vec::new();
        for _ in 0..len {
            slots.push(None);
        }
        Self { slots }
    }

    /// 把一个结果写进它所在位置的槽位。
    pub(super) fn put(&mut self, index: usize, result: T) {
        if let Some(slot) = self.slots.get_mut(index) {
            *slot = Some(result);
        }
    }

    /// 返回槽位的数量，也就是这一批调用的数量。
    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    /// 按调用顺序取出全部结果；还有调用没有结果时返回 `None`。
    pub(super) fn collect_in_call_order(self) -> Option<Vec<T>> {
        self.slots.into_iter().collect()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/tool_batch.rs"]
mod tests;
