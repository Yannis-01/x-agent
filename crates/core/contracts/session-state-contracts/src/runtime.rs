//! V2 组合状态与撤销结算。中断仍走原有 Runtime 入口。
use crate::SessionStatus;
use agent_runtime_contracts::execution_and_scheduling::{AgentError, RunId};
use cordis_plugin_sdk::Service;
use core_contracts::SessionId;

/// 同一时刻的会话状态和运行标识。
pub struct RuntimeStatusView {
    /// 由队列服务维护的运行状态。
    pub status: SessionStatus,
    /// 由当前实例持有的运行标识。
    pub active_run: Option<RunId>,
}

/// Runtime 对尚未确认进入模型上下文的输入执行撤回后的判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeCancelPromptResult {
    /// Runtime 已移除本地缓冲项，或已请求取消尚未启动的首项。
    Removed,
    /// 输入已经确认进入模型上下文。
    Consumed,
    /// Runtime 没有该输入的本地占用，由 State 继续处理 Pending 项。
    NotFound,
}

/// 由 Runtime 提供，避免 Controller 直接读取或修改运行实例。
pub trait RuntimeQueueApi: Send + Sync {
    /// 读取同一代次的状态和活动运行。
    fn runtime_status(&self, sid: &SessionId) -> Result<RuntimeStatusView, AgentError>;
    /// 撤回 Runtime 已领取但尚未确认进入模型上下文的输入。
    fn cancel_unconfirmed_prompt(
        &self,
        sid: &SessionId,
        id: &str,
        principal: &str,
    ) -> Result<RuntimeCancelPromptResult, AgentError>;
    /// 结算已被原子删除的等待项，重复调用不产生第二次报告。
    fn settle_removed_prompt(&self, sid: &SessionId, id: &str) -> Result<(), AgentError>;
}

/// Runtime V2 提供的会话控制服务。
pub struct RuntimeQueueService {
    /// 当前插件代次内有效的控制入口。
    pub api: Box<dyn RuntimeQueueApi>,
}

impl Service for RuntimeQueueService {
    const NAME: &'static str = "agent_runtime.session_queue";
}
