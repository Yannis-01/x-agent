//! 派发在内存里的记录、派发层算出的执行计划与父会话状态容器。
//!
//! 三者都是进程内状态；派发记录另有一份跨重启落盘副本
//! （`{session_data_dir(父会话)}/subagents/agent-<id>.ledger.json`，见
//! [`crate::subagent::result::ledger`]），终态写盘后记录会从内存删除，读取/候选/续命按需回读。
//! 内存里的计划是完整的；落盘副本不保存 `system_prompt` / `task_prompt`，读回的是部分计划。
//!
//! 记录与计划的边界：派发层算完 [`DispatchPlan`] 就交给执行层，执行层不再回查定义目录；
//! [`DispatchRecord`] 是台账，结果汇总、终止与恢复都按它读状态，不各自维护影子副本。

use std::collections::BTreeMap;
use std::path::PathBuf;

use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use chrono::{DateTime, Utc};
use core_contracts::{AgentId, SessionId};
use subagent_contracts::ports::TaskId;
use subagent_contracts::subagent::{
    CallerContext, DispatchInput, IsolationMode, SubagentForm, SubagentStatus,
};

/// 一次派发在内存里的记录；终态写盘后由结果层从内存删除，由盘上的台账副本回答查询。
///
/// 台账只补状态与时间，**不再拆开计划的字段**：子代理身份、调用方、父会话、形态、定义快照、
/// 模型与工具策略都在 [`DispatchRecord::plan`] 里。拆开的副本迟早与计划漂移，而恢复要按计划
/// **原样**重建 [`AgentOptions`]：以计划为唯一事实源，续命才能与首次派发逐字段一致。
///
/// [`AgentOptions`]: agent_runtime_contracts::execution_and_scheduling::AgentOptions
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DispatchRecord {
    /// 派发计划：子代理身份、父会话、形态、定义快照、模型与工具策略都在这里。
    pub plan: DispatchPlan,
    /// 当前运行状态。
    pub status: SubagentStatus,
    /// 终止方是否已经认领这次运行。
    ///
    /// [`SubagentCoordinator::terminate`] 在 `abort`/`dispose` 之前把它置位；在途 activation 表据此把
    /// 收场写成 `Terminated`，而不是运行报告里的 `Completed`/`Failed`。置位与“是否已经收场”在
    /// 同一个写锁内完成（`ResultLayer::claim_termination`），因此一条记录不会既被终止方认领、
    /// 又被运行报告结算——这是竞态里唯一的裁决点。
    ///
    /// 续命打开记录时清回 `false`：认领属于上一次运行，不能被新一次运行继承；
    /// `abort`/`dispose` 失败时 [`SubagentResults::release_termination`] 也把它清回 `false`，
    /// 因为那次终止没有成立（见 [`crate::subagent::result`] 的模块文档“终止认领”）。
    ///
    /// [`SubagentResults::release_termination`]: crate::subagent::SubagentResults::release_termination
    /// [`SubagentCoordinator::terminate`]: crate::subagent::SubagentCoordinator
    pub terminating: bool,
    /// 提交给运行时的 submission 标识；尚未受理时为 `None`。
    pub submission_id: Option<String>,
    /// 任务运行时分配的任务编号；未登记后台任务（同步形态）时为 `None`。
    pub task_id: Option<TaskId>,
    /// 结果摘要；尚未终态或没有输出时为 `None`。
    pub summary: Option<String>,
    /// 失败原因类型；失败时携带，供恢复候选识别使用。
    pub error_type: Option<String>,
    /// 记录创建时间。
    pub created_at: DateTime<Utc>,
    /// 最后一次状态更新时间。
    pub updated_at: DateTime<Utc>,
    /// 进入终态的时间；未终态时为 `None`。
    pub terminal_at: Option<DateTime<Utc>>,
}

/// 派发层算出的执行计划：执行层只读它，不再回查定义目录。
///
/// 一次派发一份计划，三种执行形态（同步、后台、继承型）共用同一个结构：形态之外的差异由执行
/// 实现按 [`DispatchPlan::form`] 选取，计划本身不再分支。静默与否由 [`DispatchPlan::is_silent`]
/// 回答，同样不额外分支形态。`depth` 与 `parent_agent_id` 是嵌套判定的依据，派生一次少查一次台账。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DispatchPlan {
    /// 本次派发分配的子代理标识。
    pub agent_id: AgentId,
    /// 发起这次派发的调用方身份。
    pub caller: CallerContext,
    /// 父会话标识，也是新建子会话的父级。
    pub parent_session_id: SessionId,
    /// 父代理标识：**总是**调用方代理自己的标识，主会话派发也不例外。
    ///
    /// 派发层固定写入 `Some(caller.agent_id)`；调用方是主会话时，它就是主会话的代理标识。
    /// 字段类型与契约里的 [`SubagentTask`] 形状对齐，但本层产出的计划永远是 `Some`，不要把它
    /// 理解成“主会话派发时为 `None`”。
    ///
    /// [`SubagentTask`]: subagent_contracts::subagent::SubagentTask
    pub parent_agent_id: Option<AgentId>,
    /// 本次派发的嵌套深度；主会话派发为 1，每嵌套一层加一。
    pub depth: u32,
    /// 派发层按请求与降级规则定下的执行形态。
    pub form: SubagentForm,
    /// 定义是否声明了 `permissionMode: bubble`：这条运行里的询问照常冒泡到父会话，
    /// 权限改写不把 `Ask` 改成拒绝。
    ///
    /// 显式 `permission_mode` 覆盖会取代定义（覆盖只接受六种会话模式），此时为 `false`。
    pub bubbles_asks: bool,
    /// 解析到的代理定义名，用于展示与诊断。
    pub definition_name: String,
    /// 计划里的系统提示词：调用方显式值优先，否则取定义；执行层原样使用，不再拼装。
    pub system_prompt: String,
    /// 定义声明的配置快照：工具策略、模型、权限模式与 agent.md 的展示字段。
    ///
    /// 派发层已把实际生效的工具策略、模型、权限模式与轮次写回快照，执行层直接把它放进
    /// `AgentOptions.presenter`，不再逐字段取值。
    pub presenter: AgentPresenter,
    /// 调用方显式指定的工作目录；`None` 表示跟随父会话当前的工作目录。
    pub cwd: Option<PathBuf>,
    /// 请求的隔离方式；当前只支持临时 git worktree。
    pub isolation: Option<IsolationMode>,
    /// 派发请求的原始输入，执行层据此构造任务说明。
    pub input: DispatchInput,
}

impl DispatchPlan {
    /// 这次派发是否静默：不写 meta、不登记任务、不发通知、不写派发台账文件。
    ///
    /// 判断收在这里而不是散落在各执行器里：写入口（元数据、台账落盘）与协调器都只读这一个
    /// 谓词。静默派发仍保留内存派发记录，否则 `wait_subagents` / `terminate` 无法按标识工作。
    /// 取值来自请求本身（[`DispatchInput::silent`]：`Some(true)` 为静默，`None` 与
    /// `Some(false)` 都是非静默）。同步请求静默在派发层已被拒绝，因此执行层只在异步形态
    /// （后台与继承型）上读到静默。
    pub fn is_silent(&self) -> bool {
        self.input.silent.unwrap_or_default()
    }
}

/// 单个父会话的状态：运行计数、子代理记录表。锁外层持有（见 [`crate::subagent::dispatch::gate`]）。
///
/// `running` 是门控占用的槽位数，随槽位释放递减；`records` 是台账，终态之后仍保留——
/// 结果通知、终止与恢复都要读它，所以它不会随计数归零而清空。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ParentSessionState {
    /// 当前运行中的子代理数，等于已占用且未释放的门控槽位数。
    pub running: u32,
    /// 该父会话名下所有子代理的派发记录，按子代理标识排序。
    pub records: BTreeMap<AgentId, DispatchRecord>,
}
