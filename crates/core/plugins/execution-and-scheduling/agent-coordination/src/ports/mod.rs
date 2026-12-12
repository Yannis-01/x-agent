//! 任务运行时端口（`agent_coordination_contracts::ports::TaskRuntimePort`）的实现：真实适配器与
//! 禁用形态。
//!
//! 端口本身属于契约（`agent_coordination_contracts::ports`），本节放**实现**。两个实现按宿主能力
//! 二选一，由装配（[`crate::plugin`]）决定装哪一个：
//!
//! - [`task_jobs`]：把端口逐字段映射到任务注册表（`task_jobs_contracts::TaskJobs`）。注册表服务
//!   在位时用它，后台任务因此真的被登记与结算。端口的 `progress` 目前没有生产调用方（执行层
//!   只登记、结算与终止），适配器仍实现它以免端口形状退化成“只有用到的三个方法”。
//! - [`disabled_task_runtime`]：恒不可用的桩。宿主没有注册表时用它，后台请求按同步执行、团队成员
//!   推进只由插件内的成员台账承担。
//!
//! 两者都不放业务逻辑：适配器只翻译形状，桩只返回稳定的拒绝值，所以它们不属于 [`crate::team`]
//! 或 [`crate::subagent`]。禁用形态是**能力探测**的一部分（`is_available` 为 `false` 即降级信号），
//! 适配器被构造出来本身就是“注册表在位”的证据。

pub mod disabled_task_runtime;
pub mod task_jobs;

pub use disabled_task_runtime::DisabledTaskRuntime;
pub use task_jobs::TaskJobsRuntime;
