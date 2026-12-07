//! 同一实例的两条输入队列：排队（followup）与插队（steer）。
//!
//! 两条队列都只保存**已受理、未开始**的输入；容量、调度与终态结算由实例负责，
//! 这里只定义插入、出队与转移规则。

use agent_runtime_contracts::execution_and_scheduling::{Prompt, SubmissionId};
use std::collections::VecDeque;

#[cfg(test)]
#[path = "../../../tests/unit/v2/steering/queue.rs"]
mod tests;

/// 输入被受理时的调度语义。
///
/// `Steer` 不等待当前 Run 结束，而是在下一轮上下文装配时一次性注入；`Followup` 排入
/// FIFO，当前 Run 结束后按顺序作为新的 Run 执行。实例空闲时两种语义都以新 Run 执行。
/// 输入在两条队列之间转移时（Run 结束后残留的 `Steer` 转入排队队列）该字段随之更新为
/// 新的调度语义，回执身份由 `submission_id` 保持不变。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::v2) enum QueueKind {
    /// 插队：注入当前 Run 的下一轮上下文。
    Steer,
    /// 排队：当前 Run 结束后按 FIFO 执行。
    Followup,
}

impl QueueKind {
    /// 把请求的 `steer` 开关映射成调度语义；缺省开关为真。
    pub(in crate::v2) fn from_steer(steer: bool) -> Self {
        if steer { Self::Steer } else { Self::Followup }
    }
}

/// 输入受理时即可获得 SubmissionId，排队期间尚未分配 RunId。
pub(in crate::v2) struct AcceptedInput {
    pub submission_id: SubmissionId,
    /// 当前调度语义；在两条队列之间转移时更新。
    pub kind: QueueKind,
    /// 受理序号；把两条队列合并成一条 FIFO 时按它保持受理顺序。
    pub sequence: u64,
    pub prompt: Prompt,
}

/// 一个实例的两条输入队列。
///
/// 排队输入在当前 Run 结束后按受理顺序作为新的 Run 执行；插队输入在当前 Run 的下一轮
/// 上下文装配时一次性出队注入。两条队列各自独立计算容量。
#[derive(Default)]
pub(in crate::v2) struct InputQueues {
    followup: VecDeque<AcceptedInput>,
    steer: VecDeque<AcceptedInput>,
}

impl InputQueues {
    /// 按调度语义写入对应队列，返回入队后的队列位置（1 起）。
    pub(in crate::v2) fn push(&mut self, input: AcceptedInput) -> usize {
        let queue = match input.kind {
            QueueKind::Steer => &mut self.steer,
            QueueKind::Followup => &mut self.followup,
        };
        queue.push_back(input);
        queue.len()
    }

    /// 指定队列的排队长度，用于容量判断。
    pub(in crate::v2) fn len(&self, kind: QueueKind) -> usize {
        match kind {
            QueueKind::Steer => self.steer.len(),
            QueueKind::Followup => self.followup.len(),
        }
    }

    /// 取出排队队列的队首；队列为空时返回 `None`。
    pub(in crate::v2) fn pop_followup(&mut self) -> Option<AcceptedInput> {
        self.followup.pop_front()
    }

    /// 排队队列是否为空。
    pub(in crate::v2) fn followup_is_empty(&self) -> bool {
        self.followup.is_empty()
    }

    /// 一次性取出全部插队输入，返回顺序为受理顺序。
    pub(in crate::v2) fn take_steer(&mut self) -> Vec<AcceptedInput> {
        self.steer.drain(..).collect()
    }

    /// 把队首的插队输入转入排队队列，作为当前 Run 结束后下一轮 Run 的输入。
    ///
    /// 只转移第一条：它负责触发下一轮 Run，其余插队输入留在这条 Run 的上下文装配
    /// 阶段由附件收集 waterfall 一次性注入。插入位置按受理序号确定，与已有排队输入
    /// 保持同一条 FIFO。
    pub(in crate::v2) fn requeue_first_steer(&mut self) {
        let Some(mut input) = self.steer.pop_front() else {
            return;
        };
        input.kind = QueueKind::Followup;
        let at = self
            .followup
            .iter()
            .position(|queued| queued.sequence > input.sequence)
            .unwrap_or(self.followup.len());
        self.followup.insert(at, input);
    }

    /// 取出两条队列的全部输入，按受理顺序排列。
    ///
    /// 用于关闭或故障时逐条结算：每条输入各自得到一个终态。
    pub(in crate::v2) fn drain_all(&mut self) -> Vec<AcceptedInput> {
        let mut merged = Vec::with_capacity(self.followup.len() + self.steer.len());
        merged.extend(self.followup.drain(..));
        merged.extend(self.steer.drain(..));
        merged.sort_by_key(|input| input.sequence);
        merged
    }

    /// 是否还有该提交标识的未开始输入。
    pub(in crate::v2) fn contains(&self, submission_id: &SubmissionId) -> bool {
        self.followup
            .iter()
            .chain(self.steer.iter())
            .any(|input| &input.submission_id == submission_id)
    }
}
