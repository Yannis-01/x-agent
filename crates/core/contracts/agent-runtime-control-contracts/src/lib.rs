//! Runtime 控制边界：只暴露活动 Run 和运行时本地撤销能力。

use agent_runtime_contracts::execution_and_scheduling::{AgentError, RunId};
use cordis_plugin_sdk::{Event, Service};
use core_contracts::SessionId;
use serde::{Deserialize, Serialize};

/// 运行时当前持有的活动 Run。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeRunView {
    /// 当前会话；用于校验响应归属。
    pub session_id: SessionId,
    /// 当前活动 Run；没有执行时为空。
    pub active_run: Option<RunId>,
}

/// 请求 Runtime 处理一个正在执行或已被本地领取的工作项。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkCancelRequest {
    /// 目标会话。
    pub session_id: SessionId,
    /// 队列工作标识。
    pub work_id: String,
    /// 发起撤销的主体。
    pub principal: String,
}

/// Runtime 对撤销请求的同步判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkCancelDecision {
    /// Runtime 已移除本地未确认资源。
    Removed,
    /// 工作已确认进入模型上下文。
    Consumed,
    /// Runtime 没有该工作项的本地资源。
    NotFound,
}

/// Runtime 控制接口，不包含 Session State 的状态事实。
pub trait RuntimeSessionControlApi: Send + Sync {
    /// 查询当前会话的活动 Run。
    fn active_run(&self, sid: &SessionId) -> Result<RuntimeRunView, AgentError>;
    /// 撤销 Runtime 本地尚未确认的工作资源。
    fn cancel_work(&self, request: WorkCancelRequest) -> Result<WorkCancelDecision, AgentError>;
    /// 结算 State 已确认删除的 Prompt 等待者。
    fn settle_removed_prompt(&self, sid: &SessionId, id: &str) -> Result<(), AgentError>;
}

/// Runtime 控制服务。
pub struct RuntimeSessionControlService {
    /// 当前代次的 Runtime 控制实现。
    pub api: Box<dyn RuntimeSessionControlApi>,
}

impl Service for RuntimeSessionControlService {
    const NAME: &'static str = "agent_runtime.session_control";
}

/// Runtime 处理工作撤销的同步 Waterfall 载荷。
pub struct WorkCancelWaterfall;

impl Event for WorkCancelWaterfall {
    const NAME: &'static str = "agent-runtime/work.cancel";
    type Args = WorkCancelRequest;
    type Output = WorkCancelDecision;
}
