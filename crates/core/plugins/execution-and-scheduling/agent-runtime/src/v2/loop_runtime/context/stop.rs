//! 一次运行的停止状态：登记中断、停止和失败。

use agent_runtime_contracts::execution_and_scheduling::{LoopOutcome, StopReason};

/// 一次运行的停止状态。三个标记分别记录是否中断、是否停止、是否失败；
/// 运行结束时按中断、停止、失败的顺序取第一个命中的作为运行结果。
///
/// 中断需要覆盖其他原因，而停止和失败登记后不再改变，所以三个标记分开保存。
/// 这里不记录“上一轮重试的是哪个错误”：是否重试完全由续推扩展决定，
/// 限次只来自轮数和续推次数预算。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::v2::loop_runtime) struct StopState {
    /// 运行期间是否收到过外部中断。
    interrupted: bool,
    /// 扩展或预算登记的停止原因，只保留第一个。
    stop_reason: Option<StopReason>,
    /// 是否已经因为出错且没有重试而停止。
    failed: bool,
}

impl StopState {
    /// 创建尚未登记任何停止的状态。
    pub(in crate::v2::loop_runtime) fn new() -> Self {
        Self::default()
    }

    /// 登记外部中断；它在运行结束时优先于停止和失败。
    pub(in crate::v2::loop_runtime) fn interrupt(&mut self) {
        self.interrupted = true;
    }

    /// 登记扩展或预算要求的停止；已有停止原因时保留先登记的原因。
    pub(in crate::v2::loop_runtime) fn stop(&mut self, reason: StopReason) {
        self.stop_reason.get_or_insert(reason);
    }

    /// 登记失败：本轮出错且不再重试。
    pub(in crate::v2::loop_runtime) fn fail(&mut self) {
        self.failed = true;
    }

    /// 返回是否不能再开启下一轮或执行下一个阶段。
    pub(in crate::v2::loop_runtime) fn blocked(&self) -> bool {
        self.interrupted || self.stop_reason.is_some() || self.failed
    }

    /// 返回运行期间是否收到过外部中断。
    pub(in crate::v2::loop_runtime) fn interrupted(&self) -> bool {
        self.interrupted
    }

    /// 返回已登记的停止原因。
    pub(in crate::v2::loop_runtime) fn stop_reason(&self) -> Option<&StopReason> {
        self.stop_reason.as_ref()
    }

    /// 返回本次运行的运行结果。
    pub(in crate::v2::loop_runtime) fn outcome(&self) -> LoopOutcome {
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
}

#[cfg(test)]
#[path = "../../../../tests/unit/v2/loop_runtime/stop_state.rs"]
mod tests;
