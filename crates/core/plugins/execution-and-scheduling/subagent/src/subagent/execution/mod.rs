//! 执行层：把一份派发计划落实成一次运行。
//!
//! # 组织
//!
//! - [`forms`]：一种 [`SubagentForm`](subagent_contracts::subagent::SubagentForm) 一个
//!   文件（裁决 47）。协调器只按
//!   [`DispatchPlan::form`](crate::subagent::types::DispatchPlan::form) 选实现；实现只读计划，不回查
//!   定义目录、不改写形态（降级由派发层决定并在结果里标注）。
//! - 形态共用的几步：[`session`] 建子会话、[`options`] 装配运行选项、[`isolation`] 检查/建立/收尾
//!   工作副本、[`submission`] 提交运行并把受理回执写回台账。这几步被多个形态重复调用，收在这里是
//!   为了让“同一件事只有一份实现”，而不是因为它们构成一条流水线。
//! - [`task`]：任务登记簿的三个接缝——登记信息、进度上报表与取消钩子。
//! - [`failure`]：从提交报告提取可外传的稳定失败原因；同步投影与异步结算共用同一份。
//! - [`activation`]：异步形态受理之后的等待与结算。[`Activations`] 在 `execute` 返回之后才接管，
//!   是这些运行唯一的等待方；同步形态没有这个窗口，它的结算就在 [`forms::sync`] 里原位完成。
//!
//! 对外再导出各形态实现与 [`SubagentProgress`](task::progress::SubagentProgress)，装配方按形态各注入
//! 一次。

use subagent_contracts::SubagentError;
use subagent_contracts::subagent::{BoxFuture, DispatchResult};

use crate::subagent::types::DispatchPlan;

pub mod activation;
pub mod failure;
pub mod forms;
pub mod isolation;
pub mod options;
pub mod session;
pub mod submission;
pub mod task;

pub use activation::Activations;
pub use forms::background::BackgroundExecution;
pub use forms::fork::ForkExecution;
pub use forms::sync::SyncExecution;

/// 执行层接口：把计划落实成一次运行。
///
/// 各执行形态共用这一签名，由协调器按 [`DispatchPlan::form`] 选择实现；实现只读计划，
/// 不回查定义目录、不改写形态（降级由派发层决定并在结果里标注）。
///
/// 失败约定：上游调用失败按 `crate::error` 映射；执行结果侧的取消映射为
/// [`SubagentError::Cancelled`]，失败映射为 [`SubagentError::Runtime`]。
pub trait SubagentExecution: Send + Sync {
    /// 执行一份派发计划，返回该形态的结果。
    ///
    /// 同步实现阻塞到子代理终态；后台与继承型实现会在受理后立即返回，由后续任务补上。
    fn execute<'a>(
        &'a self,
        plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>>;
}
