//! 任务运行时端口的桩：Task 插件还没落地，装配注入它，而不是伪造一个"可用"的后台能力。
//!
//! # 为什么是桩而不是空实现
//!
//! 端口在契约里分两个阶段回答（见 `TaskRuntimePort` 的文档）：
//!
//! - **能力探测**（[`TaskRuntimePort::is_available`]）返回 `false` 是**降级信号**：后台派发按同步
//!   执行，团队不登记任务、成员推进只由成员台账承担。这是本宿主当前唯一正确的答案。
//! - **已经登记之后**的调用只能返回 [`TaskError::Unavailable`]：端口自相矛盾时调用方**不回退
//!   降级**，按任务侧真实失败报出。桩永远走不到这一支（探测先说了不可用），但如果上游调用顺序
//!   变了，返回值仍然是稳定的拒绝，而不是一个看起来成功的假终态。
//!
//! 因此这里不给 `register` 返回伪造的任务编号：伪造编号会让任务列表、终止请求与代次清理都指向
//! 一个不存在的任务，比"不可用"更难诊断。

use agent_coordination_contracts::ports::TaskTerminalResult;
use agent_coordination_contracts::ports::{
    CancelOrigin, OutputRef, TaskError, TaskHandle, TaskId, TaskProgress, TaskRegistration,
    TaskRuntimePort, TaskSnapshot,
};

/// 恒不可用的任务运行时桩：宿主没有后台任务能力时由装配注入。
///
/// 它没有状态，可以按任意次数克隆/共享；所有方法都返回同一个稳定拒绝值，因此调用方可以把它当成
/// `Arc<dyn TaskRuntimePort>` 交给任意一层而不必判空。
#[derive(Clone, Copy, Debug, Default)]
pub struct DisabledTaskRuntime;

impl DisabledTaskRuntime {
    /// 构造桩；与 [`DisabledTaskRuntime`] 的字面量等价，供装配按构造器风格书写。
    pub fn new() -> Self {
        Self
    }
}

impl TaskRuntimePort for DisabledTaskRuntime {
    /// 恒为 `false`：本宿主没有后台任务运行时，这就是降级信号。
    fn is_available(&self) -> bool {
        false
    }

    /// 不可用即拒绝；不返回伪造的任务编号。
    fn register(&self, _registration: TaskRegistration) -> Result<TaskHandle, TaskError> {
        Err(TaskError::Unavailable)
    }

    /// 不可用即拒绝；没有可推进的任务。
    fn mark_running(&self, _handle: &TaskHandle) -> Result<TaskSnapshot, TaskError> {
        Err(TaskError::Unavailable)
    }

    /// 不可用即拒绝；桩不提供输出位置。
    fn output_ref(&self, _handle: &TaskHandle) -> Result<OutputRef, TaskError> {
        Err(TaskError::Unavailable)
    }

    /// 不可用即拒绝；桩不记录进度。
    fn progress(
        &self,
        _handle: &TaskHandle,
        _progress: TaskProgress,
    ) -> Result<TaskSnapshot, TaskError> {
        Err(TaskError::Unavailable)
    }

    /// 不可用即拒绝；没有可结算的任务。
    fn finish(
        &self,
        _handle: &TaskHandle,
        _result: TaskTerminalResult,
    ) -> Result<TaskSnapshot, TaskError> {
        Err(TaskError::Unavailable)
    }

    /// 不可用即拒绝；调用方按"无法请求终止"处理（团队收敛把这一项记成未收敛）。
    fn stop(&self, _task_id: &TaskId, _origin: CancelOrigin) -> Result<TaskSnapshot, TaskError> {
        Err(TaskError::Unavailable)
    }
}
