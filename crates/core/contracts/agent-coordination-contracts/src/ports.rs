//! 任务运行时的领域端口与任务值类型。
//!
//! 本模块只声明“后台任务运行时对协同层提供什么”。真正的任务运行时（`TaskService`）
//! 目前还没有落地：Task 插件实现 [`TaskRuntimePort`]，agent_coordination 插件在装配时
//! 注入实现，Task 落地之前注入一个恒返回 [`TaskError::Unavailable`] 的桩。
//!
//! 端口是同步的：这里的每个方法只是一次台账写入或状态推进，不做执行等待，也就不需要
//! `BoxFuture`。任务的推进由执行层负责（后台子代理跑在自己的轮次里，团队成员跑在
//! [`crate::Subagent`] 派发出来的后台轮次里），本端口只记录与结算。
//!
//! 两个调用方使用同一个端口但关注点不同：
//! - `Subagent` 用它登记后台子代理与继承型 fork，并在端口不可用时把后台请求降级为
//!   同步执行（[`TaskRuntimePort::is_available`] 返回 `false` 即降级信号）；
//! - `AgentTeam` 用它登记成员轮次，并在关闭、删除团队或终止成员时请求终止；端口不可用
//!   时团队不登记任务、不发 `task.*` 通知，成员推进改由插件内的成员台账承担。
//!
//! 任务编号与子代理标识不是一回事：[`TaskId`] 是任务运行时分配的任务编号，`AgentId`
//! 是子会话标识；未登记任务时任务编号一律为 `None`，不得用 `AgentId` 冒充。

use std::path::PathBuf;

use agent_runtime_contracts::UsageSummary;
use core_contracts::SessionId;

/// 任务编号：由任务运行时分配，插件只持有。
///
/// 与 `AgentId`（子会话标识）不是一回事：`AgentId` 由执行层按子会话分配，`TaskId`
/// 由任务运行时在登记受理后返回。子代理与团队两处都只把它当作不透明凭据——持久化、
/// 查询和终止时原样带回，不解析、不拼接、不假设格式。
#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize,
)]
pub struct TaskId(String);

impl TaskId {
    /// 用给定字符串构造任务编号。
    ///
    /// 正常路径不手工构造：插件用 [`TaskRuntimePort::register`] 返回的编号。这个方法
    /// 只用于从持久化记录、恢复候选或测试夹具里还原编号。
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// 以字符串借用任务编号。
    ///
    /// 供持久化、日志与跨进程记录使用；返回的切片不能反过来当作任务编号的来源。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TaskId {
    /// 输出裸编号，不含引号或前缀；错误文案与持久化记录都按这个形式书写。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<&str> for TaskId {
    /// 从借用的编号还原任务编号。
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for TaskId {
    /// 从拥有的编号还原任务编号，不复制字符串。
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// 任务的种类。
///
/// 用来告诉任务运行时“这条任务由谁推进”：本地代理任务由执行层的轮次推进，本地工作流
/// 任务由工作流运行时推进。协同层目前只产生 [`TaskKind::LocalAgent`]；
/// [`TaskKind::LocalWorkflow`] 是预留取值，工作流侧接入前不会出现。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// 单个本地代理轮次：后台子代理、继承型 fork 与团队成员都属于这一类。
    #[default]
    LocalAgent,
    /// 本地工作流任务；协同层当前不产生，预留给工作流侧复用同一端口。
    LocalWorkflow,
}

/// 登记一次任务所需的全部上下文。
///
/// 由调用方在任务被受理之后、开始执行之前构造：后台子代理与继承型 fork 由
/// [`crate::Subagent`] 的派发链路填写，团队成员由 `AgentTeam` 的派生链路填写。
/// 运行时据这些字段把任务归到会话名下，后续按会话清理与统计。
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TaskRegistration {
    /// 任务种类；协同层只填 [`TaskKind::LocalAgent`]。
    pub kind: TaskKind,
    /// 任务描述：任务列表展示与结果通知用的简短说明。
    pub description: String,
    /// 根会话标识：用户直接面对的会话，任务清理与配额统计按它汇总。
    pub root_session_id: SessionId,
    /// 任务拥有者会话：后台子代理是父会话，团队成员是 leader 会话。
    pub owner_session_id: SessionId,
    /// 直接父会话标识；由主会话直接派发时为 `None`。
    pub parent_session_id: Option<SessionId>,
}

/// 一次任务登记成功后返回的凭据。
///
/// 调用方必须保留它：后续的 [`TaskRuntimePort::mark_running`]、
/// [`TaskRuntimePort::output_ref`]、[`TaskRuntimePort::progress`] 与
/// [`TaskRuntimePort::finish`] 都以它为入参，只按任务编号无法区分同一任务的多次尝试。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TaskHandle {
    /// 任务编号，由运行时在登记时分配。
    pub task_id: TaskId,
    /// 尝试序号：同一任务每次登记递增，用来区分续命前后的多次尝试。
    pub attempt: u64,
}

/// 任务执行进度。
///
/// 执行层每完成一轮就把这一轮的观测值报到运行时；运行时据此判定任务是否停滞
/// （[`TaskStatus::Stalled`]），并把进度透给关注列表展示的调用方。它不是终态数据，
/// 不携带内容或输出。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TaskProgress {
    /// 已完成的轮次数；从 0 开始，每完成一轮加一。
    pub round: u32,
    /// 最后一轮里最后一次调用的工具名；没有工具调用时为 `None`。
    pub last_tool: Option<String>,
}

/// 任务的运行状态。
///
/// 与 [`TaskTerminalStatus`] 的区别：这里包含未终态的 `Pending`、`Running`、
/// `Stalled`，用于任务列表与进程重启后的恢复判定；终态结算只用 [`TaskTerminalStatus`]。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// 已登记、尚未开始执行。
    Pending,
    /// 正在执行。
    Running,
    /// 长时间没有进度，判定为停滞；仍可恢复，不是终态。
    Stalled,
    /// 正常完成（终态）。
    Completed,
    /// 执行失败（终态）。
    Failed,
    /// 被父级、用户、宿主关闭或崩溃恢复结束（终态）。
    Stopped,
}

/// 任务的终态。
///
/// 由 [`TaskRuntimePort::finish`] 传入。取值与任务通知里的 `completed`/`failed`/
/// `stopped` 一一对应，消费方不要再从 [`TaskStatus`] 里自行推导终态。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskTerminalStatus {
    /// 正常完成。
    Completed,
    /// 执行失败。
    Failed,
    /// 被终止：父级、用户、宿主关闭或崩溃恢复；对应子代理状态的
    /// [`crate::subagent::SubagentStatus::Terminated`]。
    Stopped,
}

/// 一次任务的终态结算数据。
///
/// 由执行层在任务结束时构造，交给 [`TaskRuntimePort::finish`]；运行时把它写成任务的
/// 终态结果，供列表、查询与结果通知读取。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TaskTerminalResult {
    /// 终态。
    pub status: TaskTerminalStatus,
    /// 结果摘要；没有输出时为 `None`，渲染时按“无输出”处理。
    pub summary: Option<String>,
    /// 本次运行的用量汇总；执行失败或宿主拿不到用量时为 `None`。
    pub usage: Option<UsageSummary>,
}

/// 一次状态推进之后的观察快照。
///
/// 推进与结算方法（[`TaskRuntimePort::mark_running`]、[`TaskRuntimePort::progress`]、
/// [`TaskRuntimePort::finish`] 与 [`TaskRuntimePort::stop`]）都返回它，调用方不必再查询
/// 一次；登记不走这里——[`TaskRuntimePort::register`] 只返回 [`TaskHandle`]。`revision`
/// 是任务状态的版本号，每次状态变化递增；调用方用它比较两次观察之间有没有别的推进，
/// 它不是带条件的写入令牌。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TaskSnapshot {
    /// 推进之后的状态。
    pub status: TaskStatus,
    /// 状态版本号，随状态变化单调递增。
    pub revision: u64,
}

/// 请求终止任务的来源。
///
/// 运行时按来源决定如何结算：前三种有可中断的执行，最后一种是进程重启后的记账。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelOrigin {
    /// 父级（父代理或 leader）发起终止。
    Parent,
    /// 用户直接发起终止。
    User,
    /// 宿主关闭，所有在途任务随代次退出而结束。
    Shutdown,
    /// 进程重启后发现遗留任务，只在台账上补记停止，没有可中断的执行。
    Crash,
}

/// 任务运行时的配额计量。
///
/// `slots` 是这次登记占用的并发槽位数。本轮端口不暴露显式预留方法：任务运行时在
/// [`TaskRuntimePort::register`] 内部结算配额，协同层的派发门控仍自持计数（裁决 5）；
/// 保留这个类型供 Task 落地后把门控计数换成运行时的配额预留。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QuotaReservation {
    /// 这次登记占用的并发槽位数。
    pub slots: u32,
}

/// 后台任务输出文件的引用。
///
/// 任务运行时在登记后创建输出文件，任务结束时写入终态结果；派发链路把同一个位置
/// 写进后台结果与继承型结果的输出字段，供父级或用户读取。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OutputRef {
    /// 输出文件路径，由运行时决定，插件只转发。
    pub path: PathBuf,
}

/// 任务运行时拒绝或无法完成请求的原因。
///
/// 标记为 `#[non_exhaustive]`：任务运行时落地后可能补出更细的失败原因，消费方必须
/// 写通配分支。`Display` 只写人能读的说明，不包含文件内容、提示词或绝对路径。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum TaskError {
    /// 宿主没有可用的任务运行时（Task 插件缺席，或本代次已退出）。
    ///
    /// 它不是异常，语义取决于出现的位置：在能力探测阶段看到它（
    /// [`TaskRuntimePort::is_available`] 返回 `false`）是降级信号，后台派发按同步执行、团队不
    /// 登记任务、只走成员台账；在已经看到可用、甚至已经登记之后看到它是拒绝信号，调用方不回退
    /// 降级，按任务侧真实失败报出。
    #[error("the task runtime is unavailable")]
    Unavailable,
    /// 任务编号在运行时里不存在：进程重启后遗留的编号，或来自另一个运行时实例。
    ///
    /// 调用方按“已经结束”处理，不重试；`task_id` 是请求的编号。
    #[error("task {task_id} was not found")]
    NotFound {
        /// 请求的任务编号。
        task_id: String,
    },
    /// 任务状态在此期间被别的调用方改过（例如已终态又被要求推进）。
    ///
    /// 调用方重新观察一次快照再决定动作，不要原样重试。
    #[error("the task state changed concurrently")]
    Conflict,
    /// 配额已满：同一父会话下并发运行的任务达到上限。
    ///
    /// 派发层把它映射为“并发超限”，提示父级等待或减少并发；失败不占用配额。
    #[error("the task quota is exhausted")]
    QuotaExhausted,
    /// 请求本身不合法：必填字段缺失、编号为空或状态与动作不匹配。
    ///
    /// 由调用方修正入参；`detail` 是具体原因，只写人能读的短句。
    #[error("invalid task request: {detail}")]
    InvalidInput {
        /// 请求不合法的具体原因。
        detail: String,
    },
}

/// 任务运行时端口：登记、推进、结算与终止后台任务。
///
/// 实现方是未来的 Task 插件；Task 落地之前由插件注入一个恒不可用的桩，因此调用方
/// 必须先看 [`TaskRuntimePort::is_available`] 再决定是否降级，不能假设方法可用。
///
/// 端口是同步的，只做台账写入与状态推进：任务本身的执行由调用方（后台子代理轮次、
/// 团队成员轮次）推进，运行时不会反过来启动或等待执行。
///
/// 对象安全：方法都不带泛型，`Self` 不出现在签名里，因此可以放进 `Arc<dyn
/// TaskRuntimePort>` 由插件持有、由服务槽转发。
pub trait TaskRuntimePort: Send + Sync {
    /// 后台任务运行时是否可用。
    ///
    /// 谁在何时调用：`Subagent` 在派发后台子代理或继承型 fork 之前、`AgentTeam` 在
    /// 派生成员轮次之前各调用一次。只读探测，不改变任何任务状态。
    ///
    /// 返回 `false` 表示本宿主不提供后台任务：后台派发按同步执行（`actual_form` 为
    /// `Sync`，不发 `task.*`），继承型在建立分叉之前就被拒绝；团队降级为不登记任务，
    /// 成员推进只由插件内的成员台账承担。
    fn is_available(&self) -> bool;

    /// 登记一次任务并占用配额。
    ///
    /// 谁在何时调用：`Subagent` 在后台/继承型派发被受理之后、开始执行之前调用；
    /// `AgentTeam` 在成员轮次被受理之后调用。一次尝试登记一次，续命后重新登记。
    ///
    /// 成功返回 [`TaskHandle`]，调用方必须保留它来推进与结算。失败时不留下任务记录、
    /// 不占用配额：`QuotaExhausted` 让派发层提示并发已满，`InvalidInput` 说明登记上下文不完整。
    ///
    /// `Unavailable` 的语义取决于调用点在哪个阶段看到它。能力探测已经说了“不可用”时根本不该
    /// 走到登记，后台派发在那之前就降级同步；已经看到可用、登记却被拒时，端口是在同一次派发里
    /// 反悔，调用方**不回退降级**（回退会重走一遍已完成的准备步骤，把真实故障伪装成别的错误），
    /// 而是按任务侧真实失败报出。
    fn register(&self, registration: TaskRegistration) -> Result<TaskHandle, TaskError>;

    /// 把已登记的任务标记为正在执行。
    ///
    /// 谁在何时调用：执行层在任务真正开始执行时调用一次。`Subagent` 的后台轮次与
    /// `AgentTeam` 的成员轮次都在其起点调用，用于区分“已登记但还没跑起来”的
    /// [`TaskStatus::Pending`] 与 [`TaskStatus::Running`]。
    ///
    /// 成功返回推进后的快照；`NotFound` 说明任务已随进程重启消失，调用方可以继续执行
    /// 但不再期待通知；`Conflict` 说明状态已被别处改过（例如登记后立即被终止），调用方
    /// 应停止推进。
    fn mark_running(&self, handle: &TaskHandle) -> Result<TaskSnapshot, TaskError>;

    /// 该任务尝试的输出引用。
    ///
    /// 谁在何时调用：`Subagent` 在后台子代理与继承型 fork 登记成功之后、提交运行之前各调用
    /// 一次。后台子代理把位置写进 [`crate::subagent::BackgroundResult::output_path`]；继承型
    /// fork 的结果载荷没有输出字段，只校验这次引用取得回来，位置由关注方按任务台账查询。
    ///
    /// 只转发运行时给出的位置：不在插件里拼接路径，也不要求文件此刻已经存在——运行时在任务
    /// 结束时写入。
    ///
    /// 成功返回该任务的输出引用。只在任务已经登记之后调用，因此它的错误都按“这次尝试没能
    /// 启动”处理，**不是**降级信号：`Unavailable` 说明端口在登记之后反悔（调用方不回退、不重试，
    /// 按任务侧真实失败报出），`NotFound` 说明任务已随进程重启消失（按“已经结束”处理）。
    fn output_ref(&self, handle: &TaskHandle) -> Result<OutputRef, TaskError>;

    /// 回报一次进度。
    ///
    /// 谁在何时调用：执行层每完成一轮调用一次，`Subagent` 的后台轮次与 `AgentTeam` 的
    /// 成员轮次共用同一入口。运行时据此判定 [`TaskStatus::Stalled`] 并刷新列表展示。
    ///
    /// 进度不会把任务推进到终态，但可能让运行时把任务标记为 [`TaskStatus::Stalled`]；
    /// `NotFound` 或 `Conflict` 时调用方忽略即可，不必中止执行。
    fn progress(
        &self,
        handle: &TaskHandle,
        progress: TaskProgress,
    ) -> Result<TaskSnapshot, TaskError>;

    /// 以终态结束任务并结算配额。
    ///
    /// 谁在何时调用：执行层在任务结束时调用一次——完成、失败或已被终止都走这里，
    /// 由 `Subagent` 的后台轮次与 `AgentTeam` 的成员轮次分别调用。终态之后不得再回到
    /// `Running`。
    ///
    /// 成功返回终态快照并释放这次登记占用的配额；`Conflict` 说明任务已被
    /// [`TaskRuntimePort::stop`] 提前结算，此时保留被终止的终态，覆盖为“完成”不合法。
    fn finish(
        &self,
        handle: &TaskHandle,
        result: TaskTerminalResult,
    ) -> Result<TaskSnapshot, TaskError>;

    /// 请求终止任务。
    ///
    /// 谁在何时调用：`Subagent` 的终止工具、父会话或父回合的中止级联、
    /// `AgentTeam` 的 `terminate_member`/`shutdown`/删除团队，以及进程重启后的遗留任务
    /// 补记（`CancelOrigin::Crash`）。按 [`CancelOrigin`] 区分来源，便于通知里说明是谁
    /// 结束的任务。
    ///
    /// 成功返回 [`TaskStatus::Stopped`] 的快照；`NotFound` 按“已经结束”处理；`Conflict`
    /// 说明任务已进入其他终态，调用方读取快照而不是重试。
    fn stop(&self, task_id: &TaskId, origin: CancelOrigin) -> Result<TaskSnapshot, TaskError>;
}
