//! 插队（steer）输入队列。
//!
//! 插队输入不等待当前 Run 结束：它在当前 Run 的下一轮上下文装配时一次性出队注入；
//! Run 结束后残留的第一条转入排队队列，负责触发下一轮 Run。

use super::super::AcceptedInput;
use agent_runtime_contracts::execution_and_scheduling::SubmissionId;
use std::collections::VecDeque;

#[cfg(test)]
#[path = "../../../../tests/unit/v2/queue/steering/queue.rs"]
mod tests;

/// 插队输入：当前 Run 的下一轮上下文装配时一次性出队注入。
#[derive(Default)]
pub(in crate::v2) struct SteerQueue {
    /// 已受理、尚未注入的输入；队首负责触发下一轮 Run。
    queue: VecDeque<AcceptedInput>,
}

impl SteerQueue {
    /// 入队，返回入队后的队列位置（1 起）。
    pub(in crate::v2) fn push(&mut self, input: AcceptedInput) -> usize {
        self.queue.push_back(input);
        self.queue.len()
    }

    /// 排队长度，用于容量判断。
    pub(in crate::v2) fn len(&self) -> usize {
        self.queue.len()
    }

    /// 取出队首的插队输入；它负责触发下一轮 Run。
    pub(in crate::v2) fn take_first(&mut self) -> Option<AcceptedInput> {
        self.queue.pop_front()
    }

    pub(in crate::v2) fn take_prefix(&mut self, count: usize) -> Vec<AcceptedInput> {
        self.queue.drain(..count).collect()
    }

    /// 一次性取出全部插队输入，返回顺序为受理顺序。
    pub(in crate::v2) fn take_all(&mut self) -> Vec<AcceptedInput> {
        self.queue.drain(..).collect()
    }

    /// 按受理顺序遍历尚未注入的输入；只读快照用。
    pub(in crate::v2) fn iter(&self) -> impl Iterator<Item = &AcceptedInput> {
        self.queue.iter()
    }

    /// 是否还有该提交标识的未开始输入。
    pub(in crate::v2) fn contains(&self, submission_id: &SubmissionId) -> bool {
        self.queue
            .iter()
            .any(|input| &input.submission_id == submission_id)
    }
}
