//! 任务登记簿的三个接缝：登记信息、进度上报表与取消钩子。
//!
//! 三种执行形态登记的是同一种任务，归属口径完全一致——`task_id` 就是子代理标识，`owner_session_id`
//! 就是父会话，`counts_as_subagent = true`。这三点必须只有一份实现，否则“任务台账里的子代理”会随
//! 执行形态出现字段差异，界面、任务列表与恢复候选都得按形态分支读取。
//!
//! - [`registration`]：构造登记信息（纯函数，同步、后台、继承型各调一次）。
//! - [`round`]：一轮的登记、进度表项与起步失败收尾；三种执行形态与恢复层共用这一份。
//! - [`progress`]：把子会话的轮次与工具调用事件翻译成 `task.progress` 的 [`progress::SubagentProgress`]。
//! - [`cancel`]：通用任务取消接口落到运行侧的中断与派发台账结算。

pub mod cancel;
pub mod progress;
pub mod registration;
pub mod round;
