//! 子代理：定义解析、派发门控、执行形态、结果台账与恢复。
//!
//! # 分层
//!
//! | 层 | 模块 | 职责 |
//! |---|---|---|
//! | 共享状态 | [`types`] | 进程内的派发记录 [`types::DispatchRecord`]、执行计划 [`types::DispatchPlan`] 与父会话状态容器 |
//! | 定义 | [`definition`] | 按 `agent_type` 从子代理目录取定义，翻译成派发直接可用的 [`definition::ResolvedDefinition`] |
//! | 派发 | [`dispatch`] | 形态判定、深度计算与门控的唯一入口，产出 [`dispatch::PlannedDispatch`] |
//! | 门控 | [`dispatch::gate`] | 深度校验、同会话并发计数与台账读写；三者共用同一把锁，清理只随插件代次退出 |
//! | 执行 | [`execution`] | 按 [`types::DispatchPlan::form`] 落实一次运行 |
//! | 结果 | [`result`] | 派发台账的唯一写入口：登记、终态去重、查询、列表、批量等待与落盘 |
//! | 恢复 | [`recovery`] | 在既有子代理身份上续跑，算出恢复候选并批量恢复 |
//!
//! 执行层再分四组：形态在 [`execution::forms`]（[`execution::forms::sync`] 阻塞到终态，
//! [`execution::forms::background`] 登记任务后立即返回，[`execution::forms::fork`] 从父会话分叉出
//! 子会话后按后台推进）；静默不是第四种形态，只对异步形态有效：后台与继承型两个实现按
//! [`subagent_contracts::subagent::DispatchInput::silent`] 收窄落盘与任务登记，同步请求静默在
//! 派发层被拒绝（`silent_requires_async`）。三种形态共用的
//! 固定步骤在 [`execution::session`]（建子会话）、[`execution::options`]（装配运行选项）、
//! [`execution::isolation`]（工作副本的检查、建立与收尾）、[`execution::submission`]（提交运行并把
//! 回执写回台账）；任务登记簿的三个接缝在 [`execution::task`]（登记信息、进度上报表与取消钩子）；
//! 异步形态受理之后的等待与结算在 [`execution::activation`] 的
//! [`execution::activation::Activations`]——它是这些形态唯一的等待方，等终态并按运行报告结算任务与
//! 派发记录。
//!
//! 结果层把记录落盘：[`result::ledger`] 写 `agent-<id>.ledger.json` 并按父会话淘汰，
//! [`result::metadata`] 写 `agent-<id>.meta.json`（展示用落盘副本），[`result::outcome`] 是
//! “提交报告 → 台账状态/摘要/失败分类”的唯一投影点，后台收场与续命收场都从这里取结论。
//!
//! # 模块边界
//!
//! 按“谁拥有状态”划分：派发层不自己留计数器，终止、结果与恢复也不各自扫一遍记录，而是共用
//! [`dispatch::gate`] 里的容器。定义层不缓存目录，也不决定执行形态；派发层不回查定义目录，也不建
//! 会话。执行层只读计划、不再判断形态；选项装配只由 [`execution::options::agent_options`] 完成，
//! 三种执行实现与续命都调用它，保证运行选项逐字段一致；结果层只管台账。
//!
//! # 协调器
//!
//! [`coordinator::SubagentCoordinator`] 是各层对外的聚合入口（[`Subagent`] 端口）：定义解析 →
//! 形态判定与门控 → 台账登记 → 按形态执行 → 槽位归还 → 台账结算，顺序固定。执行实现按形态各注入
//! 一次（裁决 47），协调器只按 [`types::DispatchPlan::form`] 选择，不判断形态、不回查目录。
//!
//! # 槽位归还时机（裁决 48）
//!
//! - `Sync`：`execute` 返回即归还。同步形态本来就阻塞到子代理终态，返回就是收场。
//! - `Background` / `InheritFork`：`execute` 返回（受理）即归还。运行本身继续在
//!   自己的轮次里推进，直到任务服务接管计数之前都不算进并发上限。
//!
//! 因此当前的并发上限只统计“在途的 `execute` 调用”，而**不是**“正在跑的子代理”：异步形态受理
//! 之后就不再占名额。这是有意的取舍——门控不能借“还在跑”把并发名额长期占住，否则一个长跑
//! 的后台子代理会把父会话的派发额度耗死；真正的并发约束要等任务服务持有计数后再补。
//!
//! # 台账期限（裁决 49）
//!
//! 门控里的两张表（按父会话的计数与记录、按子代理的深度）**从不逐条淘汰**：它们活在进程里，
//! 随插件代次一起销毁——装配任务在代次退出时 `defer` 回收整份门控，那里是唯一的清理点。协调器
//! 因此不做“顺手清理”，也不会在派发、终止或续命的路径上删除别人的记录：一条记录从登记到进程
//! 结束都读得到，恢复候选与结果查询依赖的正是这个不变量。
//!
//! # 异步形态的终态归属（裁决 50）
//!
//! 后台、继承型与静默派发在受理时把记录写成 `Running`（继承型见
//! [`SubagentResults::rekey`] 后的 `attach_submission`；静默派发没有任务编号，因此不经过
//! `attach_task`），此后不再由协调器改写。终态由 [`execution::activation::Activations`] 在运行收场
//! 时结算：它的监控任务等 `wait_submission`，按运行报告结算任务与派发记录。调用方因此不能把
//! “非终态的后台记录”当成卡死：从受理到收场之间它就是 `Running`，只有运行报告到达（或被终止
//! 链路抢先写成 `Terminated`）之后才会出现 `Completed`/`Failed`/`Terminated`。

pub mod coordinator;
pub mod definition;
pub mod dispatch;
pub mod execution;
pub mod recovery;
pub mod result;
pub mod types;

pub use coordinator::{SubagentCoordinator, SubagentPorts};
pub use definition::{DefinitionLayer, ResolvedDefinition, SubagentDefinition};
pub use dispatch::{DispatchGate, DispatchLayer, PlannedDispatch, SubagentDispatch};
pub use execution::task::progress::SubagentProgress;
pub use execution::{
    Activations, BackgroundExecution, ForkExecution, SubagentExecution, SyncExecution,
};
pub use recovery::{DeliverTracking, RecoveryLayer, SubagentRecovery};
pub use result::{
    BackgroundSettlement, MetadataStoreLayer, RESULT_MAX_CHARS, ResultLayer, SubagentResults,
    TerminationClaim, WAKEUP_SUMMARY_MAX_CHARS, truncate_tail,
};

/// 终止时写进台账的固定摘要：说明是谁结束了这次运行。
pub(crate) const TERMINATED_BY_CALLER: &str = "terminated by caller";

/// 投递给尚未开始执行的子代理时的固定说明。
///
/// `Pending` 的记录还没提交过运行，输入没有可以排队的 Run；投递会与派发竞争同一份输入，
/// 因此固定拒绝，让调用方等这一轮开始后再发。
pub(crate) const NOT_STARTED_DETAIL: &str = "the subagent has not started yet";
