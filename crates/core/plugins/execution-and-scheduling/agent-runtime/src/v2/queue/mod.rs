//! 实例的两条输入队列。
//!
//! 排队（followup）输入在当前 Run 结束后按受理顺序执行；插队（steer）输入在当前
//! Run 的下一轮上下文装配时一次性出队注入。两条队列各自独立计算容量，共享同一个
//! 已受理输入类型。

/// 排队区变化的内部事件：入队快照与出队消费事实。
pub(in crate::v2) mod events;
/// 排队输入的 FIFO 队列。
pub(in crate::v2) mod followup;
/// 插队输入的队列、收集监听器与 `Steer` 附件序列化。
pub(in crate::v2) mod steering;

use agent_runtime_contracts::execution_and_scheduling::{
    InputOrigin, LoopLimits, Prompt, SubmissionId,
};
use std::time::{SystemTime, UNIX_EPOCH};

/// 输入被受理时的调度语义。
///
/// 两条队列各自只保存对应语义的输入；`kind` 记录输入当前的调度语义，在两条队列之间
/// 转移时（Run 结束后残留的 `Steer` 转入排队队列）随之更新。回执身份由
/// `submission_id` 保持不变。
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
    /// 由 Runtime 自己产生的输入（任务通知），不是用户发起的对话输入。
    /// 写入会话时放进 `Message.is_mute`：消息照常落盘，但不广播消息事件。
    pub is_mute: bool,
    pub prompt: Prompt,
    /// 本条输入的来源：用户提交，还是插件生成。
    pub origin: InputOrigin,
    /// 输入出队并启动 Run 时复制到该 Run 的限额；未设置的项不施加对应上限。
    ///
    /// 只有启动 Run 的输入才会用到它。被上下文装配消费的插队输入不启动 Run，
    /// 它的来源和限额不会被读取。
    pub limits: LoopLimits,
    pub principal: Option<core_runtime_services::http_server::RequestPrincipal>,
    /// 受理时刻（Unix 毫秒）；排队事件的 `queuedAt` 用它，跨队列转移时保持不变。
    pub queued_at_ms: u64,
}

/// 当前时刻（Unix 毫秒）。排队事件用它记录受理时间。
pub(in crate::v2) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|passed| u64::try_from(passed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 合并两条队列取出的输入，按受理序号排列。
///
/// 结算时两条队列都清空，每条输入各自得到一个终态；顺序只影响报告的写入次序。
pub(in crate::v2) fn merge_in_acceptance_order(
    mut followup: Vec<AcceptedInput>,
    steer: Vec<AcceptedInput>,
) -> Vec<AcceptedInput> {
    followup.extend(steer);
    followup.sort_by_key(|input| input.sequence);
    followup
}
