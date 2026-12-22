//! 排队工作由 State 持有，Runtime 仅保存已领取的输入和本轮直投。
use session_state_contracts::{WorkSource, WorkToken};
use std::sync::Arc;

/// 插队输入的队列、收集监听器与 `Steer` 附件序列化。
pub(in crate::v2) mod steering;

use agent_runtime_contracts::execution_and_scheduling::{
    InputOrigin, LoopLimits, Prompt, SubmissionId,
};

/// 输入被受理时的调度语义。
///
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
    /// 受理时的不可变输入。
    pub data: Arc<PromptData>,
    /// 只有向当前 Run 直接投递的内部输入没有令牌。
    pub work_token: Option<WorkToken>,
}

impl std::ops::Deref for AcceptedInput {
    type Target = PromptData;
    /// 读取冻结的输入，令牌始终留在本地。
    fn deref(&self) -> &PromptData {
        &self.data
    }
}

/// 首项与插队输入共用的受理快照。
pub(in crate::v2) struct PromptData {
    /// 受理时冻结的提交上下文。仅成为 Run 首项时使用，不随插队覆盖活动 Run。
    pub incoming: Option<agent_observation::Incoming>,
    /// 受理来源，仅由可信入口赋值。
    pub source: WorkSource,
    /// 实际生效的配置，不能被后续请求覆盖。
    pub options: agent_runtime_contracts::execution_and_scheduling::AgentOptions,
    /// 工作标识。
    pub submission_id: SubmissionId,
    /// 首次投递的调度方式。
    pub kind: QueueKind,
    /// 实例内受理序号。
    pub sequence: u64,
    /// 由 Runtime 自己产生的输入（任务通知），不是用户发起的对话输入。
    /// 写入会话时放进 `Message.is_mute`：消息照常落盘，但不广播消息事件。
    pub is_mute: bool,
    /// 完整的输入片段和正文。
    pub prompt: Prompt,
    /// 本条输入的来源：用户提交，还是插件生成。
    pub origin: InputOrigin,
    /// 输入出队并启动 Run 时复制到该 Run 的限额；未设置的项不施加对应上限。
    ///
    /// 只有启动 Run 的输入才会用到它。被上下文装配消费的插队输入不启动 Run，
    /// 它的来源和限额不会被读取。
    pub limits: LoopLimits,
    /// 受信请求身份。
    pub principal: Option<core_runtime_services::http_server::RequestPrincipal>,
}
