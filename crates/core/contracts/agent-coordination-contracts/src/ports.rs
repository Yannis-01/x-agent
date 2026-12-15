//! 任务运行时的领域端口与任务值类型。
//!
//! 本模块只声明“后台任务对协同层提供什么”。真实的登记簿是 `task-jobs` 的
//! `TaskJobs`：它持有任务状态、输出文件与终止闭包，但不执行任务；协同层经本端口登记、
//! 回报进度、结算与终止，端口的实现（适配器）由插件提供。注册表服务是协同插件的**必需
//! 依赖**，因此生产实现恒报可用（[`TaskRuntimePort::is_available`] 为 `true`）；端口仍保留
//! 这个自述能力，供 provider 在其它宿主里如实回答。
//!
//! 端口是同步的：这里的每个方法只是一次台账写入或状态推进，不做执行等待，也就不需要
//! `BoxFuture`。任务的推进由执行层负责（后台子代理跑在自己的轮次里，团队成员跑在
//! [`crate::Subagent`] 派发出来的后台轮次里），本端口只记录与结算。
//!
//! # 形状是登记簿的子集，不是它的投影
//!
//! 端口的形状按“注册表真的能表达什么”裁剪（设计 §7.3）：登记簿在受理时就把任务置为
//! `Running`，因此没有 `mark_running`（登记即运行中）；输出文件由登记时的启动上下文
//! 一并给出，因此没有独立的 `output_ref`，输出位置随 [`TaskRegistrationReceipt`] 返回；
//! 登记簿没有状态版本号，因此 `progress` 与 `finish` 直接返回 [`TaskStatus`]，不返回带
//! `revision` 的快照；
//! 终止只经 [`TaskRuntimePort::stop`] 表达，因此 [`TaskTerminalStatus`] 没有 `Stopped`；
//! 状态被并发改动不是可区分的错误，因此 [`TaskError`] 没有 `Conflict`。
//!
//! 两个调用方使用同一个端口但关注点不同：
//! - `Subagent` 用它登记后台子代理与继承型 fork，并在端口不可用时把后台请求降级为
//!   同步执行（[`TaskRuntimePort::is_available`] 返回 `false` 即降级信号）；
//! - `AgentTeam` 用它登记成员轮次，并在关闭、删除团队或终止成员时请求终止；端口不可用
//!   时团队不登记任务、不发 `task.*` 通知，成员推进改由插件内的成员台账承担。
//!
//! 任务编号与子代理标识在这里是**同一个值**：协同层登记时把子代理标识（= 子会话标识）作为
//! 生产方指定的编号传下去，任务台账、`task.*` 事件与子会话因此共用同一个键；未登记任务时
//! 任务编号一律为 `None`。

use std::path::PathBuf;
use std::sync::Arc;

use agent_runtime_contracts::UsageSummary;
use core_contracts::SessionId;

/// 任务编号：由任务登记簿分配，插件只持有。
///
/// 与 `AgentId`（子会话标识）不是一回事：`AgentId` 由执行层按子会话分配，`TaskId`
/// 由任务登记簿在登记受理后返回。子代理与团队两处都只把它当作不透明凭据——持久化、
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
/// 用来告诉任务登记簿“这条任务由谁推进”：本地代理任务由执行层的轮次推进，本地工作流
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

/// 创建该任务的工具调用标识。
///
/// 只保留“事件里能说明是谁派生的”这一段最小信息：工具调用编号、任务类型、轮次与工具
/// 自定义字段。它是协同层的领域形状，不是登记簿的类型——适配器逐字段映射到
/// `task_jobs_contracts::ToolCallRef`，两边字段同名，映射一眼可核对。
///
/// 由工具发起的派发会整份填上：调用编号与轮次来自工具执行上下文，`task_type` 由工具自报
/// （`Agent` 工具固定 `local_agent`）。内部派发（hook、恢复）没有工具调用，填 `None`。
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ToolCallRef {
    /// 工具调用编号：同一次父回合内唯一。
    pub tool_use_id: String,
    /// 工具声明的任务类型；未声明时为 `None`。
    pub task_type: Option<String>,
    /// 发起该任务的轮次；由工具调用上下文带出，供事件关联。
    pub turn_id: Option<core_contracts::TurnId>,
    /// 工具自定义字段；原样透传到任务事件属性。
    pub attributes: serde_json::Map<String, serde_json::Value>,
}

/// 登记一次任务所需的全部上下文。
///
/// 由调用方在任务被受理之后、开始执行之前构造：后台子代理与继承型 fork 由
/// [`crate::Subagent`] 的派发链路填写，团队成员由 `AgentTeam` 的派生链路填写。
/// 登记簿据这些字段把任务归到会话名下，后续按会话清理与统计。
///
/// # 归属字段的口径（与旧端口相反，不要改回去）
///
/// [`TaskRegistration::owner_session_id`] 是**父/leader 会话**，也就是登记簿的
/// `owner`：`task.*` 事件的 `sessionID`、按会话清理与并发计数都记在这个会话名下，因此
/// 父级界面能看到自己派生的子代理任务，配额口径也与派发门控一致。
///
/// 旧端口把“拥有者”理解成**子会话**，并要求它必须是一个真实存在的会话。那个口径会让
/// 父会话看不到自己的子代理任务、关闭子会话才清理任务，而且登记簿的 `owner` 本来就不是
/// 这个意思——这是刻意纠正的行为差异（设计 §7.3），不是笔误。
///
/// [`TaskRegistration::parent_session_id`] 是**直接父会话**（嵌套派发时仍然是父级，
/// 不是顶层会话）；[`TaskRegistration::root_session_id`] 只作诊断与未来分组用，不参与
/// 归属、清理与鉴权。
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TaskRegistration {
    /// 任务种类；协同层只填 [`TaskKind::LocalAgent`]。
    pub kind: TaskKind,
    /// 任务描述：任务列表展示与结果通知用的简短说明。
    pub description: String,
    /// 生产方指定的任务编号；`None` 表示由登记簿分配。
    ///
    /// 协同层把子代理标识（= 子会话标识）作为编号传下去，任务台账、`task.*` 事件与子会话因此
    /// 共用同一个标识，界面不必再维护一张“任务 → 子代理”的对照表。编号必须满足登记簿的形态
    /// 要求（1-128 位 ASCII 字母、数字、`-` 或 `_`），且不能与在册任务重复，否则整次登记被拒。
    pub task_id: Option<TaskId>,
    /// 根会话标识：**只作诊断与未来分组**，不参与归属、清理或鉴权。
    ///
    /// 取调用方所在的会话（当前派发链路拿不到真正的顶层会话，因此它是“派发起点”而非
    /// 用户直接面对的那个会话）。
    pub root_session_id: SessionId,
    /// 任务拥有者会话：**父会话 / leader 会话**，即登记簿的 `owner`。
    ///
    /// 见类型文档的“归属字段的口径”：这里**不是**子会话，不要恢复旧读法。
    pub owner_session_id: SessionId,
    /// 直接父会话标识；由主会话直接派发时它是调用方会话，嵌套派发时仍是直接父会话。
    pub parent_session_id: Option<SessionId>,
    /// 创建该任务的工具调用：由工具发起的派发整份填入（见 [`ToolCallRef`]），内部派发为 `None`。
    ///
    /// 适配器把它连同轮次一起映射到登记簿：`owning_turn` 取这里的 `turn_id`，`tool_call` 整体
    /// 透传，因此 `task.*` 事件能带上调用编号、任务类型与轮次。
    pub tool_call: Option<ToolCallRef>,
    /// 生产方自定义属性：原样并入 `task.started` 与 `task.notification` 的事件属性。
    ///
    /// 这是协同层向 `task.*` 事件透传领域事实的主通道（[`ToolCallRef::attributes`] 也能透传，但那
    /// 条路要求有工具调用标识，内部派发没有）。适配器把这里的条目整体并入登记簿的
    /// `task_jobs_contracts::JobSpec::attributes`，注册表不解释、不改写，只校验键：空键与登记簿
    /// 保留键（`sessionID`、`task_id`、`status` 等）会让整次登记被判 `InvalidSpec`。
    ///
    /// 当前的生产者是子代理类型（`agent_type`，值为解析后的定义名，请求未声明类型时是内置的
    /// `general-purpose`）与父代理标识（`parent_agent_id`）。消费方是模型侧的任务通知文本与对外
    /// 事件载荷，两者都按工具自定义字段原样带出，因此键名是与消费端的约定，不要在调用点另起别名。
    ///
    /// **键必须是对外事件类型声明过的字段**：`task.*` 的事件类型都开着 `deny_unknown_fields`，
    /// 而属性会被同一个 map 带进所有事件。只在 `task.started` 声明的键（目前是 `parent_agent_id`）
    /// 由 `bootstrap` 的公开投影按事件类型剥掉，新增这类键要同时登记到那张表。
    pub attributes: serde_json::Map<String, serde_json::Value>,
    /// 调用方声明的口径：子代理与继承型 fork 为 `true`，团队成员为 `false`。
    ///
    /// **当前没有消费者**：上游登记簿（`task-jobs-contracts`）已移除会话级子代理并发计数，
    /// 适配器只把该值显式丢弃。保留字段是为了让派发链路继续表达“这次登记属于子代理还是团队成员”，
    /// 等登记簿恢复该概念或换成按任务计数时再接上；在那之前不得据此断言任何计数行为。
    pub counts_as_subagent: bool,
    /// 以前台形态登记：任务在前台运行（结果由调用方同步取得）。
    ///
    /// 前台与后台任务在登记事件、任务列表与进度上报上一致，区别只有收场通知带 `foreground`
    /// 标记，运行时因此不再把它当作新输入投递。同步派发填 `true`；后台与继承型 fork 是异步
    /// 交付，填 `false`。
    pub foreground: bool,
}

/// 一次任务登记成功后返回的凭据。
///
/// 调用方必须保留 [`TaskRegistrationReceipt::handle`]：后续的
/// [`TaskRuntimePort::progress`] 与 [`TaskRuntimePort::finish`] 都以它为入参。终止是例外：
/// [`TaskRuntimePort::stop`] 只按 [`TaskId`] 请求终止，不经过句柄。
///
/// [`TaskRegistrationReceipt::output`] 是登记时一并给出的输出位置（登记簿在启动闭包里
/// 创建输出文件）：旧端口要单独调一次 `output_ref`，现在合并进回执，调用方少一次往返，
/// 也少一个“登记成功但取输出失败”的中间态。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TaskRegistrationReceipt {
    /// 任务句柄：`progress` 与 `finish` 的入参；终止只用任务编号。
    pub handle: TaskHandle,
    /// 输出位置；任务没有输出文件时为 `None`（由登记时的输出方式决定）。
    pub output: Option<OutputRef>,
}

/// 一次任务登记后返回的任务句柄。
///
/// 只有任务编号：登记簿按编号定位任务，`progress` 与 `finish` 都以它为入参，同一编号的状态
/// 推进与结算天然幂等。终止不走句柄——[`TaskRuntimePort::stop`] 直接取任务编号。
#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize,
)]
pub struct TaskHandle {
    /// 任务编号，由登记簿在登记时分配。
    pub task_id: TaskId,
}

/// 任务执行进度。
///
/// 执行层每完成一轮就把这一轮的观测值报到登记簿；登记簿据此判活（长时间没有进度与输出
/// 增长的任务会被标记为停滞）并把进度透给关注列表展示的调用方。它不是终态数据，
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
/// 只保留登记簿真的会给出的四个取值：登记即 [`TaskStatus::Running`]（没有 `Pending`），
/// 停滞是判活派生的内部标记而不是对外状态（没有 `Stalled`）。终态结算用
/// [`TaskTerminalStatus`]，被终止的任务用 [`TaskStatus::Stopped`]。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// 正在执行；登记成功即进入这个状态。
    Running,
    /// 正常完成（终态）。
    Completed,
    /// 执行失败（终态）。
    Failed,
    /// 被终止（终态）：父级、用户、宿主关闭或进程重启后的遗留记账。
    Stopped,
}

/// 任务的终态。
///
/// 由 [`TaskRuntimePort::finish`] 传入，只有“跑完了”的两种结局：正常完成与执行失败。
/// **终止不在这里**——被终止的任务用 [`TaskRuntimePort::stop`] 表达，它是另一条链路
/// （登记簿的取消闭包），不要在结算里把 `Stopped` 拼回来。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskTerminalStatus {
    /// 正常完成。
    Completed,
    /// 执行失败。
    Failed,
}

/// 一次任务的终态结算数据。
///
/// 由执行层在任务结束时构造，交给 [`TaskRuntimePort::finish`]；登记簿把它写进输出
/// 文件与任务视图，供列表、查询与结果通知读取。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TaskTerminalResult {
    /// 终态。
    pub status: TaskTerminalStatus,
    /// 结果摘要；没有输出时为 `None`，渲染时按“无输出”处理。
    pub summary: Option<String>,
    /// 本次运行的用量汇总；执行失败或宿主拿不到用量时为 `None`。
    pub usage: Option<UsageSummary>,
}

/// 请求终止任务的来源。
///
/// 登记簿只区分“用户发起”与“系统级联”，因此这里按来源归类：前两种是有人在终止，
/// 后两种是宿主收场（关闭或重启后的补记）。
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

/// 取消钩子：登记簿受理停止请求时同步调用。
///
/// 登记时给出钩子的任务登记为 `Termination::CancelClosure`，通用任务取消接口
/// （`POST /api/v2/task/{id}/cancel`、`TaskStop` 工具）因此可用；未给出时登记为不可停止，
/// 通用取消按契约返回 `UnsupportedType`。
///
/// 钩子只做**运行侧**的事（中断 Run、释放实例、结算派发台账），**不写任务终态**——登记簿在
/// 调用之后立刻把任务结算成 `Terminated`，并按来源发出带 `cancelled` 标记的通知。闭包是同步
/// 的：需要异步工作的实现必须自己 `spawn`，不能阻塞，也不能假设调用方处在异步上下文里。
pub type CancelHook = Arc<dyn Fn(CancelOrigin) + Send + Sync>;

/// 后台任务输出文件的引用。
///
/// 登记簿在登记时创建输出文件，任务结束时写入终态结果；派发链路把同一个位置写进后台
/// 结果的输出字段，供父级或用户读取。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OutputRef {
    /// 输出文件路径，由登记簿决定，插件只转发。
    pub path: PathBuf,
}

/// 任务运行时拒绝或无法完成请求的原因。
///
/// 标记为 `#[non_exhaustive]`：登记簿的映射表可能补出更细的失败原因，消费方必须写通配
/// 分支。`Display` 只写人能读的说明，不包含文件内容、提示词或绝对路径。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum TaskError {
    /// 宿主没有可用的任务运行时（本代次已退出，或 provider 自述不可用）。
    ///
    /// 它不是异常，语义取决于出现的位置：在能力探测阶段看到它（
    /// [`TaskRuntimePort::is_available`] 返回 `false`）是降级信号，后台派发按同步执行、团队不
    /// 登记任务、只走成员台账；在已经看到可用、甚至已经登记之后看到它是拒绝信号，调用方不回退
    /// 降级，按任务侧真实失败报出。
    #[error("the task runtime is unavailable")]
    Unavailable,
    /// 任务编号在登记簿里不存在：进程重启后遗留的编号，或来自另一个登记簿实例。
    ///
    /// 调用方按“已经结束”处理，不重试；`task_id` 是请求的编号。
    #[error("task {task_id} was not found")]
    NotFound {
        /// 请求的任务编号。
        task_id: String,
    },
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

/// 任务运行时端口：登记、回报进度、结算与终止后台任务。
///
/// 实现方是宿主侧的适配器（把本端口映射到 `task-jobs` 的注册表）。注册表服务是协同插件的
/// 必需依赖，装配只会注入真实适配器；调用方仍应先看 [`TaskRuntimePort::is_available`] 再决定
/// 是否降级——那是端口对自身能力的自述，契约不假设实现一定可用。
///
/// 端口是同步的，只做台账写入与状态推进：任务本身的执行由调用方（后台子代理轮次、
/// 团队成员轮次）推进，登记簿不会反过来启动或等待执行。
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
    /// 成员推进只由插件内的成员台账承担。协同插件的生产实现
    /// （`TaskJobsRuntime`）恒为 `true`，这条语义只在其它 provider 如实回答时可达。
    fn is_available(&self) -> bool;

    /// 登记一次任务并占用配额。
    ///
    /// 谁在何时调用：`Subagent` 在后台/继承型派发被受理之后、开始执行之前调用；
    /// `AgentTeam` 在成员轮次被受理之后调用。一次登记对应一个任务编号；续命重新登记会得到
    /// 新编号。
    ///
    /// 成功返回 [`TaskRegistrationReceipt`]：句柄用于 [`TaskRuntimePort::progress`] 与
    /// [`TaskRuntimePort::finish`]（终止只用任务编号），输出位置随回执一并给出
    /// （登记簿在启动闭包里创建输出文件）。失败时不留下任务记录、不占用配额：
    /// `QuotaExhausted` 让派发层提示并发已满，`InvalidInput` 说明登记上下文不完整。
    ///
    /// `Unavailable` 的语义取决于调用点在哪个阶段看到它。能力探测已经说了“不可用”时根本不该
    /// 走到登记，后台派发在那之前就降级同步；已经看到可用、登记却被拒时，端口是在同一次派发里
    /// 反悔，调用方**不回退降级**（回退会重走一遍已完成的准备步骤，把真实故障伪装成别的错误），
    /// 而是按任务侧真实失败报出。
    ///
    /// `cancel` 决定这次登记**能不能被通用任务取消接口停止**：给出 [`CancelHook`] 时登记为
    /// `Termination::CancelClosure`，停止请求会同步调用钩子、随后由登记簿把任务结算成
    /// `Terminated`；给出 `None` 时登记为不可停止，通用取消按契约返回 `UnsupportedType`
    /// （HTTP 409），停止只能走生产方自己的终止路径。
    fn register(
        &self,
        registration: TaskRegistration,
        cancel: Option<CancelHook>,
    ) -> Result<TaskRegistrationReceipt, TaskError>;

    /// 回报一次进度。
    ///
    /// 谁在何时调用：执行层每完成一轮调用一次，`Subagent` 的后台轮次与 `AgentTeam` 的
    /// 成员轮次共用同一入口。登记簿据此判活并刷新列表展示。
    ///
    /// 成功返回推进后的状态；进度不会把任务推进到终态。`NotFound` 时调用方忽略即可，
    /// 不必中止执行。
    fn progress(
        &self,
        handle: &TaskHandle,
        progress: TaskProgress,
    ) -> Result<TaskStatus, TaskError>;

    /// 以终态结束任务并结算配额。
    ///
    /// 谁在何时调用：执行层在任务结束时调用一次——完成或失败走这里，**被终止不走这里**
    /// （终止只经 [`TaskRuntimePort::stop`]）。终态之后不得再回到 `Running`。
    ///
    /// 成功返回终态并释放这次登记占用的配额；任务已被 [`TaskRuntimePort::stop`] 提前结算时
    /// 登记簿保持被终止的终态，不会覆盖为“完成”。
    fn finish(
        &self,
        handle: &TaskHandle,
        result: TaskTerminalResult,
    ) -> Result<TaskStatus, TaskError>;

    /// 请求终止任务。
    ///
    /// 谁在何时调用：`Subagent` 的终止工具、父会话或父回合的中止级联、
    /// `AgentTeam` 的 `terminate_member`/`shutdown`/删除团队，以及进程重启后的遗留任务
    /// 补记（`CancelOrigin::Crash`）。按 [`CancelOrigin`] 区分来源，便于通知里说明是谁
    /// 结束的任务；登记簿把它归并成“用户发起”或“系统级联”两种取消原因。
    ///
    /// 成功返回 [`TaskStatus::Stopped`]；`NotFound` 按“已经结束”处理，已是其他终态时
    /// 登记簿返回它的当前状态而不是重试。
    fn stop(&self, task_id: &TaskId, origin: CancelOrigin) -> Result<TaskStatus, TaskError>;
}
