//! 排队（followup）输入队列。
//!
//! 当前 Run 结束后，队首输入以新的 Run 继续执行；插队队列残留的输入在 Run 结算时
//! 转入本队列，负责触发下一轮。

use super::{AcceptedInput, QueueKind};
use agent_runtime_contracts::execution_and_scheduling::SubmissionId;
use std::collections::VecDeque;

#[cfg(test)]
#[path = "../../../../tests/unit/v2/queue/followup/tests.rs"]
mod tests;

/// 排队输入：当前 Run 结束后按受理顺序依次作为新的 Run 执行。
#[derive(Default)]
pub(in crate::v2) struct FollowupQueue {
    /// 已受理、尚未开始的输入；队首最先执行。
    queue: VecDeque<AcceptedInput>,
}

impl FollowupQueue {
    /// 入队，返回入队后的队列位置（1 起）。
    pub(in crate::v2) fn push(&mut self, input: AcceptedInput) -> usize {
        self.queue.push_back(input);
        self.queue.len()
    }

    /// 按受理序号插入：转入的插队输入与已有排队输入保持同一条 FIFO。
    pub(in crate::v2) fn insert_ordered(&mut self, mut input: AcceptedInput) {
        input.kind = QueueKind::Followup;
        let at = self
            .queue
            .iter()
            .position(|queued| queued.sequence > input.sequence)
            .unwrap_or(self.queue.len());
        self.queue.insert(at, input);
    }

    /// 取出队首；队列为空时返回 `None`。
    pub(in crate::v2) fn pop(&mut self) -> Option<AcceptedInput> {
        self.queue.pop_front()
    }

    /// 排队长度，用于容量判断。
    pub(in crate::v2) fn len(&self) -> usize {
        self.queue.len()
    }

    /// 是否为空。
    pub(in crate::v2) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// 取出全部输入，按受理顺序排列。
    pub(in crate::v2) fn take_all(&mut self) -> Vec<AcceptedInput> {
        self.queue.drain(..).collect()
    }

    /// 按受理顺序遍历尚未开始的输入；只读快照用。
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
