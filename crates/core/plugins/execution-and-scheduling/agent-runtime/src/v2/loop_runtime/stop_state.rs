//! 一次运行的停止状态：登记中断、停止和失败，并保存错误重试的记录。

use agent_runtime_contracts::execution_and_scheduling::{LoopErrorReason, LoopOutcome, StopReason};

/// 一次运行的停止状态。三个标记分别记录是否中断、是否停止、是否失败；
/// 运行结束时按中断、停止、失败的顺序取第一个命中的作为运行结果。
///
/// 中断需要覆盖其他原因，而停止和失败登记后不再改变，所以三个标记分开保存。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::v2::loop_runtime) struct StopState {
    /// 运行期间是否收到过外部中断。
    interrupted: bool,
    /// 扩展或预算登记的停止原因，只保留第一个。
    stop_reason: Option<StopReason>,
    /// 是否已经因为出错且没有重试而停止。
    failed: bool,
    /// 下一轮正在重试的错误；引擎决定重试时记下，该轮结算后清空。
    retrying: Option<LoopErrorReason>,
}

impl StopState {
    /// 创建尚未登记任何停止的状态。
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// 登记外部中断；它在运行结束时优先于停止和失败。
    pub(super) fn interrupt(&mut self) {
        self.interrupted = true;
    }

    /// 登记扩展或预算要求的停止；已有停止原因时保留先登记的原因。
    pub(super) fn stop(&mut self, reason: StopReason) {
        self.stop_reason.get_or_insert(reason);
    }

    /// 登记失败：本轮出错且不再重试。
    pub(super) fn fail(&mut self) {
        self.failed = true;
    }

    /// 返回是否不能再开启下一轮或执行下一个阶段。
    pub(super) fn blocked(&self) -> bool {
        self.interrupted || self.stop_reason.is_some() || self.failed
    }

    /// 返回运行期间是否收到过外部中断。
    pub(super) fn interrupted(&self) -> bool {
        self.interrupted
    }

    /// 返回已登记的停止原因。
    pub(super) fn stop_reason(&self) -> Option<&StopReason> {
        self.stop_reason.as_ref()
    }

    /// 返回本次运行的运行结果。
    pub(super) fn outcome(&self) -> LoopOutcome {
        if self.interrupted {
            LoopOutcome::Interrupted
        } else if self.stop_reason.is_some() {
            LoopOutcome::Stopped
        } else if self.failed {
            LoopOutcome::Failed
        } else {
            LoopOutcome::Completed
        }
    }

    /// 记录引擎决定重试某个错误；随后的一轮是对该错误的重试。
    pub(super) fn retrying(&mut self, reason: LoopErrorReason) {
        self.retrying = Some(reason);
    }

    /// 返回本轮的错误是否是对同一个错误的重试：同一个错误最多重试一次。
    pub(super) fn already_retried(&self, reason: LoopErrorReason) -> bool {
        self.retrying == Some(reason)
    }

    /// 一轮结算后调用：无论这一轮结果如何，重试到此结束，之后不再视为重复重试。
    pub(super) fn turn_settled(&mut self) {
        self.retrying = None;
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/stop_state.rs"]
mod tests;
