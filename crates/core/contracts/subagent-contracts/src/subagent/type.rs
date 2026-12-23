//! 子代理领域数据类型的定义。

use std::path::PathBuf;

use agent_runtime_contracts::UsageSummary;
use agent_runtime_contracts::execution_and_scheduling::AgentExtras;
use agent_runtime_contracts::runtime::ToolPolicy;
use chrono::{DateTime, Utc};
use core_contracts::{AgentId, SessionId};

use crate::ports::TaskId;

/// 发起一次子代理派发的调用方上下文。
///
/// 调用方身份来自工具执行上下文，不是子代理自己声明的；结果归属、归属校验和
/// 恢复候选扫描都以这里为准。
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CallerContext {
    /// 发起派发的会话标识，也是父会话。
    pub session_id: SessionId,
    /// 发起派发的代理标识。
    pub agent_id: AgentId,
    /// 发起方声明的代理类型；未声明时按通用代理处理。
    pub agent_type: Option<String>,
}

/// 一次派发请求的输入。
///
/// 这是 `Subagent::dispatch` 的唯一入参；工具调用、团队派生和内部恢复都走这个
/// 入口，由派发层按调用方身份与输入内容决定实际形态。
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DispatchInput {
    /// 任务描述：用于列表展示和结果通知的简短说明，必填。
    pub description: String,
    /// 任务说明：目标、输入、边界和验收标准，必填。
    pub task_prompt: String,
    /// 请求的代理类型；`None` 表示使用通用代理。
    pub agent_type: Option<String>,
    /// 请求的运行方式；`None` 表示由派发层按默认规则决定。
    ///
    /// 这是唯一的形态请求入口：[`RunMode::Fork`] 请求可跟踪的继承型 fork，其余取值分别请求
    /// 同步与后台。是否静默不由运行方式表达，见 [`Self::silent`]。
    pub run_mode: Option<RunMode>,
    /// 是否请求静默派发；可选，`None` 与 `Some(false)` 等价，都表示不静默。
    ///
    /// 静默只服务异步形态（`Background` 与 `Fork`）：显式请求同步（`run_mode: Some(RunMode::Sync)`），
    /// 或未给运行方式且定义未声明后台（最终落成同步）时请求静默，按
    /// [`crate::SubagentError::SilentRequiresAsync`] 拒绝。静默口径只看这一个开关，与最终异步
    /// 执行形态无关：不写 `agent-<id>.meta.json`、不写派发台账文件、不登记任务、不发
    /// `task_notification`，也不出现在
    /// [`crate::subagent::Subagent::list_subagents`] 里；派发记录只留在内存。结果仍可按
    /// `agent_id` 经 [`crate::subagent::Subagent::wait_subagents`] 与
    /// [`crate::subagent::Subagent::get_subagent_result`] 取得，终止仍走
    /// [`crate::subagent::Subagent::terminate`]。内存记录按父会话保留最近 20 条，进程重启后
    /// 不可恢复，因此静默派发也不参与恢复。
    ///
    /// 静默异步派发不登记任务，也就不依赖任务运行时：后台能力缺席不会把它拒绝或降级。
    #[serde(default)]
    pub silent: Option<bool>,
    /// 请求的隔离方式；当前只支持临时 git worktree。
    pub isolation: Option<IsolationMode>,
    /// 调用方显式指定的模型；`None` 表示沿用定义里的模型。
    ///
    /// 取值口径与定义里的 `model` 一致：`inherit` 与未声明等价，角色别名交给选模服务按调用方
    /// 会话解析，`provider/model` 直接拆分。显式值优先级最高，定义只在未指定时生效。
    pub model: Option<String>,
    /// 调用方显式指定的权限模式（对外名称，camelCase）；`None` 表示沿用定义。
    ///
    /// 取值只接受会话契约 `parse_permission_mode` 认识的六种名称；`bubble` 只能在定义里声明，
    /// 不能作为派发覆盖。显式值优先级最高，定义只在未指定时生效。
    pub permission_mode: Option<String>,
    /// 调用方显式指定的工作目录；`None` 表示跟随父会话/宿主默认。
    ///
    /// 请求隔离时工作目录由隔离机制决定；隔离尚未落地，两者同时给出时本层不额外校验。
    pub cwd: Option<PathBuf>,
    /// 调用方显式指定的轮次上限；`None` 表示沿用定义。
    ///
    /// 显式值优先级最高，定义只在未指定时生效。
    pub max_turns: Option<u32>,
    /// 调用方显式指定的系统提示；`None` 表示沿用定义。
    ///
    /// 值不落盘（台账投影会清空它）。TODO(fork-prefix): 继承型 fork 在不指定时应当回落到父
    /// 会话快照，目前这条推导还没有落地，父子前缀只是语义接近。
    pub system_prompt: Option<String>,
    /// 调用方显式指定的工具策略；`None` 表示沿用定义。
    ///
    /// 无论是否指定，深度裁剪（C-3）都会施加在最终策略上，因此这份覆盖不能绕过嵌套深度
    /// 限制。TODO(fork-prefix): 继承型 fork 在不指定时应当沿用父会话的完整工具面。
    pub tool_policy: Option<ToolPolicy>,
    /// 调用方自定义的扩展值；可选，`None` 表示不透传任何扩展。
    ///
    /// 派发层不解释这些键值，也不据此改变形态、门控或落盘行为：执行层原样放进
    /// `RunAgentRequest` 的 `AgentOptions::extras`（`None` 按空映射处理），由 `agent_runtime`
    /// 随实例配置交给订阅方（与会话上下文现有的扩展位同一通道）。静默派发同样透传，只是这些值
    /// 不随派发台账落盘——静默派发本来就没有落盘副本。
    #[serde(default)]
    pub extra: Option<AgentExtras>,
    /// 发起这次派发的工具调用；只有工具入口（`Agent` 工具）才会填，内部派发与恢复为 `None`。
    ///
    /// 这是**可信字段**：工具从执行上下文取调用编号与轮次（模型不能指定），派发层原样放进
    /// `DispatchPlan`，登记后台任务时成为登记簿的 `tool_call`，`task.*` 事件因此能带出
    /// `tool_use_id` / `task_type` / `turn_id`。
    pub tool_call: Option<crate::ports::ToolCallRef>,
}

/// 请求的运行方式。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// 同步：跟随父回合阻塞等待结果。
    ///
    /// 不支持静默（[`DispatchInput::silent`] 为 `Some(true)` 时按
    /// [`crate::SubagentError::SilentRequiresAsync`] 拒绝）。
    Sync,
    /// 后台：登记为独立任务，可跨回合运行；任务运行时不可用时降级同步。
    Background,
    /// 继承父上下文的 fork：可跟踪（写 meta 与派发台账、登记任务），以后台推进。
    ///
    /// 依赖后台能力：任务运行时不可用（或门控整体禁用后台）时整次派发被拒绝
    /// （`background_unavailable`），不降级同步。静默请求（[`DispatchInput::silent`]）不需要
    /// 任务运行时，因此不受这条能力检查约束。
    Fork,
}

/// 请求的隔离方式。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMode {
    /// 在临时 git worktree 中运行，变更按需保留。
    Worktree,
}

/// 子代理任务的运行状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    /// 已创建、尚未开始执行。
    Pending,
    /// 正在执行。
    Running,
    /// 正常完成（终态）。
    Completed,
    /// 执行失败（终态）。
    Failed,
    /// 被用户、父级或回合中止（终态）。
    Terminated,
}

/// 子代理的执行形态（三态）。
///
/// 静默不是形态：它由 [`DispatchInput::silent`] 表达，只对异步形态（后台与继承型）有效；
/// 同步请求静默会被拒绝（`silent_requires_async`）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentForm {
    /// 同步子代理：跟随父回合、阻塞等待，不登记后台任务。
    Sync,
    /// 后台子代理：独立任务，可跨回合，登记后台任务。
    Background,
    /// 继承型 fork：继承父上下文、强制后台；默认不隔离，沿用父会话的工作目录。
    ///
    /// 只有在派发时显式请求隔离（[`DispatchInput::isolation`]）才在临时工作区里运行。
    InheritFork,
}

impl SubagentForm {
    /// 这次运行是否脱离父回合推进：后台与继承型都在 `execute` 返回之后继续运行。
    ///
    /// 同步形态在父回合里阻塞等待，因此调用方还在，可以等到审批答复；其余两种形态没有实时
    /// 答复方——需要确认的操作按策略拒绝，而不是无限期等待。静默只对异步形态有效，不改变
    /// 这条判定。
    pub fn is_detached(self) -> bool {
        !matches!(self, Self::Sync)
    }
}

/// 子代理结果的归属方。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultOwner {
    /// 结果归属父会话，由父级负责汇总与通知。
    Parent,
    /// 结果归属发起调用的会话。
    Caller,
}

/// 一次派发的执行结果，按实际形态分三支。
///
/// 序列化时以 `form` 为标签，变体名保持 `Sync`/`Background`/`Inherited`；消费方按标签判断实际
/// 形态，而不是按请求的运行方式。静默派发落在同一组变体里：它只是少了任务登记与落盘，形态
/// 本身没有多出一支，任务相关的字段因此为 `None`。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "form")]
pub enum DispatchResult {
    /// 同步执行结果；后台不可用时的降级也落在这里。
    Sync(SyncResult),
    /// 后台执行结果。
    Background(BackgroundResult),
    /// 继承型 fork 结果。
    Inherited(InheritedResult),
}

/// 同步执行的结果。
///
/// 字段是运行时报告的业务投影：`content` 来自最终回复，工具次数与用量来自运行
/// 报告，时长由执行层计时，`actual_form` 说明是否发生了降级。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SyncResult {
    /// 最终内容；结果为空时由实现标记为“无输出”。
    pub content: Option<String>,
    /// 工具调用次数。
    pub tool_calls: u32,
    /// 执行时长（毫秒）。
    pub duration_ms: u64,
    /// 本次运行的用量汇总。
    pub usage: UsageSummary,
    /// 本次运行的子代理标识，等于子会话标识。
    pub agent_id: AgentId,
    /// 实际采用的执行形态；后台不可用时降级同步仍为 `Sync`。
    pub actual_form: SubagentForm,
}

impl Default for SyncResult {
    /// 构造一个没有内容、没有用量的同步结果，供端口桩和降级路径使用。
    fn default() -> Self {
        Self {
            content: None,
            tool_calls: 0,
            duration_ms: 0,
            usage: UsageSummary::default(),
            agent_id: AgentId::default(),
            actual_form: SubagentForm::Sync,
        }
    }
}

/// 后台执行的结果。
///
/// 非静默时返回即表示任务已经登记、子代理在后台继续运行，结果由任务运行时落盘到
/// `output_path`；`task_id` 是这次登记的任务编号，终止、查询与结果通知都用它定位。静默派发
/// 不登记任务、也没有输出文件，两个字段都是 `None`，调用方只能拿 `agent_id` 去
/// [`crate::subagent::Subagent::wait_subagents`] 等结果。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BackgroundResult {
    /// 本次运行的子代理标识，等于子会话标识。
    pub agent_id: AgentId,
    /// 任务描述。
    pub description: String,
    /// 任务说明。
    pub task_prompt: String,
    /// 输出位置：任务运行时创建的输出文件路径；静默派发没有输出文件时为 `None`。
    pub output_path: Option<PathBuf>,
    /// 结果归属方。
    pub result_owner: ResultOwner,
    /// 任务编号：任务运行时在登记受理后分配；静默派发不登记任务时为 `None`。
    pub task_id: Option<TaskId>,
}

/// 继承型 fork 的结果。
///
/// fork 出来的子代理继承父会话的上下文，以后台形态在父会话的工作目录里运行；只有
/// 派发显式请求隔离时才在临时工作区里运行。`task_id` 是这次后台任务登记返回的编号；静默
/// 派发不登记任务，因此为 `None`。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InheritedResult {
    /// 分叉出的子代理标识，等于子会话标识。
    pub agent_id: AgentId,
    /// 任务编号：任务运行时在登记受理后分配；静默派发不登记任务时为 `None`。
    pub task_id: Option<TaskId>,
    /// 隔离工作区路径；只有派发显式请求隔离时才可能有值，未请求隔离时为 `None`。
    ///
    /// 请求了隔离时，有变更保留、无变更清理。
    pub workspace_path: Option<PathBuf>,
    /// 隔离工作区的分支信息；与 [`Self::workspace_path`] 同时有值。
    pub workspace_branch: Option<String>,
}

/// 一条子代理元数据的定位：父会话决定目录在哪儿，子代理标识决定文件名。
///
/// 元数据文件落在 `{session_data_dir(parent_session_id)}/subagents/agent-{agent_id}.meta.json`：
/// 父会话的会话目录是子代理产物的**唯一**落点（与子代理转录 `subagents/agent-*.jsonl` 同一
/// 套布局），子代理标识在父会话内唯一，因此这一对字段就是文件的主键。
///
/// 两个字段都是必填：缺父会话就算不出目录，缺子代理标识就算不出文件名，没有可以从另一个
/// 字段推导出来的余地。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SubagentMetadataLocation {
    /// 父会话标识，也是子代理元数据所在会话目录的标识。
    pub parent_session_id: SessionId,
    /// 子代理标识，等于子会话标识；决定文件名 `agent-<id>.meta.json`。
    pub agent_id: AgentId,
}

/// 一个子代理落盘的元数据（`agent-<id>.meta.json` 的正文）。
///
/// 全部字段都是**可选**的：调用方有哪些事实就写哪些，没有的字段整个键都不出现
/// （`skip_serializing_if`），而不是写成 `null`——这样读方可以按"键存在"判断事实是否已知，
/// 不会被一个 `null` 误当成"已知为空"。
///
/// 序列化用 `camelCase`：字段名是这份文件格式的对外契约（`agentType` / `worktreePath` /
/// `nestedAgentDepth` / `description` / `parentID` / `status` / `startTime` / `endTime`），
/// 改名字就是破坏既有文件的可读性。
///
/// 生命周期：派发时写入身份与开始时间；子代理收场时由结果层回写终态 `status` 与 `end_time`。
/// 因此同一份文件会被**整体替换**两次，最后一次写入如实反映"这个子代理最后怎么了"。
///
/// 元数据只用于展示、恢复定位与会话下级查询，**不是**派发台账：台账在进程内，元数据是它的
/// 落盘副本，两者不一致时以台账为准。
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubagentMetadata {
    /// 子代理的代理类型名；未声明类型（走通用代理）时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// 隔离工作区路径；没有隔离工作区（默认不隔离）时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<PathBuf>,
    /// 嵌套深度：主会话直接派发为 1，每嵌套一层加一；深度未知时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nested_agent_depth: Option<u32>,
    /// 派发时的任务描述；没有描述时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 派发所属的父会话标识：文件自描述"这个子代理是谁派发的"。
    ///
    /// 定位路径已经包含父会话，这里再存一份是为了脱离目录单独读取文件时仍能回答归属；
    /// 旧文件没有该字段时按"未知"处理，读方不要据此推断父会话。
    #[serde(rename = "parentID", skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<SessionId>,
    /// 子代理最后一次收场的状态（终态）：`completed` / `failed` / `terminated`。
    ///
    /// 派发时**不写**这个字段：运行中的子代理没有终态可言，写了就会被读方当成已经结束。
    /// 只有结果层在首次写入终态时回写一次；旧文件没有该字段时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<SubagentStatus>,
    /// 本次派发开始的时间；旧文件没有该字段时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_time: Option<DateTime<Utc>>,
    /// 子代理进入终态的时间；尚未收场或旧文件没有该字段时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<DateTime<Utc>>,
}

/// 父会话视角下的一条子代理任务记录。
///
/// 任务表按 `agent_id` 索引；`status`、`updated_at` 与 `terminal_at` 随结果通知更新，
/// `submission_id` 在运行受理后回填，用于续命与查询时对齐运行时里的提交。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SubagentTask {
    /// 提交给运行时的 submission 标识；尚未受理时为 `None`。
    pub submission_id: Option<String>,
    /// 子代理标识，等于子会话标识。
    pub agent_id: AgentId,
    /// 父代理标识：**总是**发起这次派发的调用方代理标识，主会话派发也不例外。
    ///
    /// 字段是 `Option` 为了兼容既有载荷与读不到调用方身份的恢复路径，不要把它理解成
    /// “主会话派发时为 `None`”。
    pub parent_agent_id: Option<AgentId>,
    /// 父会话标识。
    pub parent_session_id: SessionId,
    /// 请求的代理类型名；未指定时为 `None`。
    pub agent_type: Option<String>,
    /// 任务描述。
    pub description: String,
    /// 派发时确定的执行形态。
    pub form: SubagentForm,
    /// 当前状态。
    pub status: SubagentStatus,
    /// 任务创建时间。
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 最后一次状态更新时间。
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// 进入终态的时间；未终态时为 `None`。
    pub terminal_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// 单个子代理的结果查询视图。
///
/// 由任务表、运行时报告与子会话转录合成；查询类接口不经过工具管线。同步子代理从未
/// 登记任务，`task_id` 为 `None`。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SubagentResult {
    /// 子代理标识，等于子会话标识。
    pub agent_id: AgentId,
    /// 任务编号；同步子代理没有任务运行时编号时为 `None`。
    pub task_id: Option<TaskId>,
    /// 任务状态。
    pub status: SubagentStatus,
    /// 最终内容摘要；超长时按实现约定截断。
    pub summary: Option<String>,
    /// 输出位置；没有输出文件时为 `None`。
    pub output_path: Option<PathBuf>,
    /// 进入终态的时间；未终态时为 `None`。
    pub terminal_at: Option<chrono::DateTime<chrono::Utc>>,
    /// 用量汇总；执行失败或尚未运行时可能为 `None`。
    pub usage: Option<UsageSummary>,
    /// 失败原因类型；失败时携带，供恢复候选识别使用。
    pub error_type: Option<String>,
}

/// 终止一个子代理的结果。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TerminateResult {
    /// 被终止的子代理标识。
    pub agent_id: AgentId,
    /// 终止后的状态。
    pub status: SubagentStatus,
    /// 是否中断了正在执行的 Run。
    pub aborted: bool,
    /// 是否结算并释放了排队中的输入。
    pub disposed: bool,
}

/// 续命（继续已停止子代理）的结果。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResumeResult {
    /// 被续命的子代理标识。
    pub agent_id: AgentId,
    /// 续命后新的 submission 标识。
    pub submission_id: String,
    /// 续命后的状态。
    pub status: SubagentStatus,
}

/// 向既有子代理投递一条输入的结果。
///
/// 投递不是“新建一次派发”：子代理标识、子会话与运行时实例都沿用原来的，这里只说明这条输入
/// 是怎么被受理的——排队到当前 Run 的下一轮，还是作为新一轮提交。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SubagentMessageResult {
    /// 被投递的子代理标识。
    pub agent_id: AgentId,
    /// 投递后的状态：无论排队还是新开一轮，记录都回到 `Running`。
    pub status: SubagentStatus,
    /// `true` 表示当前 Run 还没结束、输入排在其后的轮次；`false` 表示已经开新一轮。
    ///
    /// 排队**不**新建任务、也不占新的并发额度：两者都是同一个子代理身份上的输入。
    pub queued: bool,
    /// 本次受理的 submission 标识。
    pub submission_id: String,
}

/// 一个可以恢复的子代理候选。
///
/// 由父会话的失败通知与子代理列表求交得到；`status` 区分实现推荐自动重试的
/// 候选和只能由用户手动重试的候选。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecoveryCandidate {
    /// 子代理标识，等于子会话标识。
    pub agent_id: AgentId,
    /// 失败类型，决定恢复策略。
    pub error_type: RecoveryCandidateErrorType,
    /// 恢复推荐等级。
    pub status: RecoveryCandidateStatus,
    /// 失败摘要；没有内容时写“无输出”。
    pub summary: String,
}

/// 恢复候选的失败类型。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryCandidateErrorType {
    /// 模型服务限流，通常是暂时性的。
    RateLimit,
    /// 模型服务错误。
    ApiError,
    /// 模型没有响应，但调用方已请求过回复。
    NoResponseRequested,
    /// 宿主进程在运行中退出，运行随之中断；续命可以接着原来的子会话继续。
    ProcessCrashed,
}

/// 恢复候选的推荐等级。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryCandidateStatus {
    /// 推荐自动重试：该候选之后还没有成功的终态。
    RecommendedRetry,
    /// 只能手动重试：该父会话此后已有其他成功终态。
    ManualRetry,
}

/// 单个子代理的恢复执行结果。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecoveryAttempt {
    /// 被恢复的子代理标识。
    pub agent_id: AgentId,
    /// 这次恢复是否成功。
    pub success: bool,
    /// 失败原因；成功时为 `None`。
    pub error: Option<String>,
}

/// 批量恢复的执行结果。
///
/// 未被受理的标识留在 `rejected_agent_ids`；其余逐个执行，每一个的结果
/// 各占 `attempts` 的一项，单个失败不影响其他候选。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecoveryPipelineResult {
    /// 每个被受理子代理的恢复结果。
    pub attempts: Vec<RecoveryAttempt>,
    /// 未被受理的子代理标识。
    pub rejected_agent_ids: Vec<AgentId>,
}
