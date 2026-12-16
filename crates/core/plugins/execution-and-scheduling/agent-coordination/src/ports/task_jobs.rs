//! 任务运行时端口的真实实现：把协同层端口逐字段映射到任务注册表
//! （`task_jobs_contracts::TaskJobs`）。
//!
//! # 为什么是适配器
//!
//! 端口（`agent_coordination_contracts::ports::TaskRuntimePort`）是登记簿的子集，不是它的投影：
//! 形状按“协同层真的需要什么”裁剪，登记簿按“生产方真的能表达什么”定义。两边都由各自的
//! 契约 crate 拥有，所以翻译必须显式写在中间，而不是让一侧依赖另一侧的类型。
//!
//! # 映射表（端口 → 登记簿）
//!
//! | 端口 | 登记簿 |
//! |---|---|
//! | `is_available` | 服务被解析到即 `true`（构造这个适配器就是“注册表在位”的证据） |
//! | `register` | `JobSpec { kind: Managed, label: description, owner: owner_session_id, parent_session_id, owning_turn: tool_call.turn_id, tool_call, attributes, is_resume: false, foreground, task_id: Some(agent_id), termination: 有钩子 CancelClosure / 无钩子 Unsupported, cancel, output: 前台 None / 后台 Append, output_limit: None, liveness: ActivityObserved }` |
//! | `register` 回执 | `JobId → TaskId`；`LaunchContext.output_path → Option<OutputRef>` |
//! | `progress` | `ProgressReport { last_tool_name: last_tool, description: None, usage: None, summary: None, attributes: 空 }` |
//! | `finish` | 先 `append(摘要 + '\n')`，再 `finish(Terminal::Completed \| Terminal::Failed, 摘要)` |
//! | `stop` | `Parent/User → StopCause::User`、`Shutdown/Crash → StopCause::System`；登记簿拒绝（`UnsupportedType`）时先按 `Failed` 结算任务再返回 |
//! | 错误 | `NotFound → NotFound`、`QuotaExceeded → QuotaExhausted`、`InvalidSpec → InvalidInput`、其余（含 `Unavailable`）→ `Unavailable` |
//! | 状态 | `Foreground/Running/Stopping → Running`、`Completed → Completed`、`Failed → Failed`、`Terminated → Stopped` |
//!
//! # 刻意的取舍
//!
//! - **归属是父/leader 会话**：`owner = owner_session_id`，不是子会话。这是设计 §7.3 的刻意
//!   纠正（父级界面能看到自己派生的任务、按父会话清理与计数），不要在调用点改回去。
//! - **逐字段构造**：`JobSpec` 与 `ToolCallRef` 都用结构体字面量逐字段写，且端口侧用解构把每个
//!   字段都消费掉。任何一侧新增字段都会让这里编译失败，而不是被 `..Default::default()` 静默丢掉
//!   ——`Default` 恰好会在“登记簿加了新维度、适配器不知道”时给出一个看似合理的默认值。
//! - **取消融合**：协调任务由运行时驱动，终止必须同时中断 Run 与结算两个台账，因此登记时给出
//!   取消钩子、声明 `Termination::CancelClosure`。登记簿在 `stop` 里同步调用钩子（钩子自己
//!   `spawn`：`abort` Run → `dispose` 实例 → 派发台账 `Terminated`），随后**自己**把任务结算成
//!   `Terminated` 并发出带 `cancelled` 标记的通知，通用任务取消接口（`POST /api/v2/task/{id}/cancel`、
//!   `TaskStop` 工具）因此可用。协调插件自己的终止链路会先认领派发台账，钩子进入时据此去重，
//!   不重复中断也不重复结算。
//!
//!   没有取消钩子的任务（团队成员轮次、前台形态）仍登记为 `Unsupported`：通用取消按契约返回
//!   `UnsupportedType`（HTTP 409），停止只能走生产方自己的路径；适配器的 `stop` 在这种情况下
//!   仍把拒绝翻译成“按失败结算”，避免任务悬挂在 `Running`。两个台账的终态词汇不要混用。
//! - **`output` 按形态取**：后台与继承型 fork 用 `Append`（生产方自己写输出，登记簿不搬运
//!   字节，也不重定向进程）；前台形态用 `None`——结果由调用方同步拿到，任务台账不承载输出，
//!   登记簿因此不为每次同步派发建一个只有兜底摘要的文件。
//! - **属性原样透传**：端口的 `attributes` 整体并入 `JobSpec::attributes`，登记簿把它们展平进
//!   `task.started` 与 `task.notification` 的载荷，不解释也不改写。协同层写 `agent_type`
//!   （解析后的定义名）与 `parent_agent_id`（派发方代理标识），供模型侧通知文本与对外事件说明
//!   派生关系；适配器不攒键名白名单，键的合法性由登记簿判（保留键会导致整次登记被拒）。
//! - **`owning_turn` 取工具调用的轮次**：端口没有独立的轮次字段，轮次随 `tool_call` 过来。
//!   内部派发（hook、恢复）没有工具调用，登记簿因此按 `None` 处理回退截断的抑制判定。
//! - **`task_id` 用子代理标识**：任务编号、子会话标识与 `task.*` 事件的 `task_id` 是同一个
//!   值，界面不必再维护“任务 → 子代理”的对照表。登记簿只校验形态与在册重复，不改写编号。
//! - **`foreground` 原样透传**：同步派发登记为前台。前台与后台在登记事件、任务列表与进度
//!   上报上一致，区别是收场通知带 `foreground` 标记、结果由调用方同步取得；后台与继承型 fork
//!   填 `false`。
//! - **`output_limit = None`**：单任务输出上限取登记簿的默认值，端口没有这个维度。
//! - **`finish` 先写摘要再结算**：摘要是任务输出文件里给父级/用户看的那一行；写失败只记 WARN，
//!   **不阻塞结算**——登记簿的 `finish` 是“首个终态生效”，为了写一行诊断而让任务永远停在
//!   `Running` 是更糟的结果。
//! - **`finish` 不写用量**：登记簿的 `finish` 只有 `summary`，没有用量字段；端口的
//!   `TaskTerminalResult::usage` 因此在本层被丢弃（进度上报同样按设计填 `usage: None`）。
//! - **`progress.round` 被丢弃**：登记簿的 `ProgressReport` 没有轮次数，判活按活动观测而不是
//!   轮次计数。
//!
//! # 返回状态的口径
//!
//! `progress` 返回 [`TaskStatus::Running`]：登记簿的上报没有返回值，而且进度本来就不会把任务
//! 推进到终态（判活是登记簿内部的派生标记）。
//!
//! `finish` 返回**请求的**终态：登记簿的 `finish` 没有返回值，而任务被并发终止时它会保留被终止
//! 的终态。适配器不会伪造“实际状态”，调用方以任务视图为准。
//!
//! `stop` 的 `AlreadyStopping` 映射为 [`TaskStatus::Running`]：终止已请求但还没结算，登记簿对外
//! 把 `Stopping` 投影成运行中，这里保持同一口径。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_coordination_contracts::ports::{
    CancelHook, CancelOrigin, OutputRef, TaskError, TaskHandle, TaskId, TaskProgress,
    TaskRegistration, TaskRegistrationReceipt, TaskRuntimePort, TaskStatus, TaskTerminalResult,
    TaskTerminalStatus,
};
use task_jobs_contracts::{
    CancelFn, JobId, JobKind, JobLaunch, JobSpec, JobStatus, JobsError, LaunchContext, Liveness,
    OutputMode, ProgressReport, StopCause, StopResult, TaskJobs, Terminal, Termination,
};

/// `InvalidSpec` 的固定说明：只说“登记上下文被拒”，不回显标签或提示词。
const INVALID_SPEC_DETAIL: &str = "the task registry rejected the registration spec";

/// 登记簿拒绝停止协调任务时写进任务台账的固定摘要：说明这次结束是协调链路的终止。
///
/// 这条路径只剩防御意义：取消融合之后协调任务登记为 `Termination::CancelClosure`，停止由
/// 登记簿受理并结算成 `Terminated`，不会再走到“拒绝停止”的分支。摘要与派发记录的
/// `terminated by caller` 同义。
const TERMINATED_BY_CALLER: &str = "terminated by caller";

/// 任务运行时端口的真实实现：持有任务注册表，按映射表翻译端口调用。
///
/// 装配从必需的 `TaskJobsService` 构造它；注册表缺席时根本没有本插件的一代（依赖门禁把代次停在
/// `Pending`）。内部没有可变状态，可以按任意次数克隆/共享。
#[derive(Clone)]
pub struct TaskJobsRuntime {
    /// 任务注册表端口：适配器只经它读写任务，不依赖具体实现。
    jobs: Arc<dyn TaskJobs>,
}

impl TaskJobsRuntime {
    /// 用已装配的注册表端口构造适配器。
    pub fn new(jobs: Arc<dyn TaskJobs>) -> Self {
        Self { jobs }
    }
}

impl TaskRuntimePort for TaskJobsRuntime {
    /// 恒为 `true`：构造这个适配器就说明注册表服务在位。
    fn is_available(&self) -> bool {
        true
    }

    /// 逐字段构造 [`JobSpec`] 后登记，把启动闭包给出的输出位置并进回执。
    ///
    /// 启动闭包由本方法提供：它只把 [`LaunchContext::output_path`] 存起来，不启动任何东西
    /// （任务由调用方推进）。登记簿在 `start` 内同步调用它，因此返回时就拿到了输出位置。
    ///
    /// `cancel` 决定这次登记能不能被通用任务取消接口停止：给出时登记为
    /// [`Termination::CancelClosure`]，登记簿在 `stop` 里同步调用钩子，随后自己把任务结算成
    /// `Terminated`；给出 `None` 时登记为不可停止。
    fn register(
        &self,
        registration: TaskRegistration,
        cancel: Option<CancelHook>,
    ) -> Result<TaskRegistrationReceipt, TaskError> {
        let spec = job_spec(registration, cancel);
        let output: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let captured = Arc::clone(&output);
        let launch: JobLaunch<'_> = Box::new(move |context: LaunchContext| {
            *captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = context.output_path;
            Ok(())
        });
        let id = self.jobs.start(spec, launch).map_err(map_error)?;
        let output = output
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .map(|path| OutputRef { path });
        Ok(TaskRegistrationReceipt {
            handle: TaskHandle {
                task_id: TaskId::new(id.as_str()),
            },
            output,
        })
    }

    /// 上报一次进度；登记簿没有对应的返回值，任务因此仍在运行。
    fn progress(
        &self,
        handle: &TaskHandle,
        progress: TaskProgress,
    ) -> Result<TaskStatus, TaskError> {
        self.jobs.report_progress(
            &job_id(&handle.task_id),
            ProgressReport {
                description: None,
                last_tool_name: progress.last_tool,
                usage: None,
                summary: None,
                attributes: serde_json::Map::new(),
            },
        );
        Ok(TaskStatus::Running)
    }

    /// 先把手里的摘要追加到任务输出，再按请求的终态结算。
    ///
    /// 摘要写失败（输出文件不在了、容量守卫拒绝）只记 WARN：任务不能因此悬挂在 `Running`。
    fn finish(
        &self,
        handle: &TaskHandle,
        result: TaskTerminalResult,
    ) -> Result<TaskStatus, TaskError> {
        let id = job_id(&handle.task_id);
        if let Some(summary) = result.summary.as_deref() {
            let mut line = String::with_capacity(summary.len() + 1);
            line.push_str(summary);
            line.push('\n');
            if self.jobs.append(&id, line.as_bytes()).is_err() {
                tracing::warn!(
                    target: crate::LOG_TARGET,"the task summary could not be appended to the task output");
            }
        }
        let terminal = match result.status {
            TaskTerminalStatus::Completed => Terminal::Completed,
            TaskTerminalStatus::Failed => Terminal::Failed,
        };
        self.jobs.finish(&id, terminal, result.summary);
        Ok(match result.status {
            TaskTerminalStatus::Completed => TaskStatus::Completed,
            TaskTerminalStatus::Failed => TaskStatus::Failed,
        })
    }

    /// 按来源映射终止原因，并投影登记簿的结果。
    ///
    /// 取消融合之后协调任务登记为 [`Termination::CancelClosure`]：登记簿受理停止时同步调用
    /// 生产方钩子（中断 Run、释放实例、结算派发台账），随后自己把任务结算成 `Terminated`，
    /// 因此这里返回 `Stopped` 就是最终结果，不再补写终态。
    ///
    /// [`JobsError::UnsupportedType`] 分支只剩防御意义（登记为不可停止的任务，例如团队成员轮次
    /// 在没有取消钩子时）：协调链路已经中断 Run，这里补一次终态结算，避免任务悬挂在 `Running`。
    fn stop(&self, task_id: &TaskId, origin: CancelOrigin) -> Result<TaskStatus, TaskError> {
        let cause = stop_cause(origin);
        match self.jobs.stop(&job_id(task_id), cause) {
            Ok(StopResult::Requested) => Ok(TaskStatus::Stopped),
            Ok(StopResult::AlreadyTerminal(status)) => Ok(task_status(status)),
            Ok(StopResult::AlreadyStopping) => Ok(TaskStatus::Running),
            // 登记簿拒绝停止这类任务：协调链路已经中断 Run，这里补一次终态结算，避免悬挂。
            Err(JobsError::UnsupportedType(_)) => {
                let handle = TaskHandle {
                    task_id: task_id.clone(),
                };
                let result = TaskTerminalResult {
                    status: TaskTerminalStatus::Failed,
                    summary: Some(TERMINATED_BY_CALLER.to_owned()),
                    usage: None,
                };
                self.finish(&handle, result)
            }
            Err(error) => Err(map_error(error)),
        }
    }
}

/// 端口登记上下文 → 登记簿的 [`JobSpec`]，逐字段构造。
///
/// 端口侧用解构把每个字段都显式消费：新增字段会让编译失败，而不是被默认值吞掉。
///
/// `termination` 由是否给出取消钩子决定：钩子非空时登记为 [`Termination::CancelClosure`]，
/// 通用任务取消接口因此可用；为空时登记为不可停止，通用取消按契约返回 `UnsupportedType`。
fn job_spec(registration: TaskRegistration, cancel: Option<CancelHook>) -> JobSpec {
    let TaskRegistration {
        // 协同层目前只产生 `LocalAgent`；登记簿两类都归 `Managed`（生产方驱动）。
        kind: _,
        description,
        // 只作诊断与未来分组：登记簿没有对应字段，显式丢弃。
        root_session_id: _,
        owner_session_id,
        parent_session_id,
        tool_call,
        // 生产方属性：整体并入登记簿，由它展平进 `task.*` 事件（见模块文档“刻意的取舍”）。
        attributes,
        // 登记簿契约已移除会话级子代理并发计数（`JobSpec` 不再有该字段），显式丢弃：
        // 端口的登记口径仍按“子代理计入、团队成员不计入”描述，但登记簿不再据此计数。
        counts_as_subagent: _,
        // 生产方指定的编号：协同层用子代理标识（= 子会话标识），只换标识类型，不改值。
        task_id,
        // 前台形态：同步派发登记为前台（可见，收场通知带 foreground 标记）。
        foreground,
    } = registration;
    // 轮次没有独立字段：工具调用的 `turn_id` 就是这次登记所属的轮次，内部派发没有它。
    let owning_turn = tool_call.as_ref().and_then(|call| call.turn_id.clone());
    // 前台形态没有输出文件（见模块文档“刻意的取舍”）；后台与继承型由生产方追加写入。
    let output = if foreground {
        OutputMode::None
    } else {
        OutputMode::Append
    };
    // 取消钩子决定终止声明：有钩子才能被通用取消接口停止。
    let termination = if cancel.is_some() {
        Termination::CancelClosure
    } else {
        Termination::Unsupported
    };
    let cancel: Option<CancelFn> =
        cancel.map(|hook| Arc::new(move |cause: StopCause| hook(cancel_origin(cause))) as CancelFn);
    JobSpec {
        kind: JobKind::Managed,
        label: description,
        owner: owner_session_id,
        parent_session_id,
        owning_turn,
        tool_call: tool_call.map(tool_call_ref),
        attributes,
        is_resume: false,
        foreground,
        task_id: task_id.map(|id| JobId::new(id.as_str())),
        termination,
        cancel,
        output,
        output_limit: None,
        liveness: Liveness::ActivityObserved,
    }
}

/// 端口终止来源 → 登记簿的停止原因。
fn stop_cause(origin: CancelOrigin) -> StopCause {
    match origin {
        CancelOrigin::Parent | CancelOrigin::User => StopCause::User,
        CancelOrigin::Shutdown | CancelOrigin::Crash => StopCause::System,
    }
}

/// 登记簿的停止原因 → 端口终止来源。
///
/// 登记簿只区分“用户发起”与“系统级联”，因此 `System` 归到 [`CancelOrigin::Shutdown`]：
/// 两者都是宿主收场，取消钩子据此只做收尾、不假装成用户主动终止。
fn cancel_origin(cause: StopCause) -> CancelOrigin {
    match cause {
        StopCause::User => CancelOrigin::User,
        StopCause::System => CancelOrigin::Shutdown,
    }
}

/// 端口的工具调用标识 → 登记簿的工具调用标识，逐字段构造。
fn tool_call_ref(
    call: agent_coordination_contracts::ports::ToolCallRef,
) -> task_jobs_contracts::ToolCallRef {
    let agent_coordination_contracts::ports::ToolCallRef {
        tool_use_id,
        task_type,
        turn_id,
        attributes,
    } = call;
    task_jobs_contracts::ToolCallRef {
        tool_use_id,
        task_type,
        turn_id,
        attributes,
    }
}

/// 端口任务编号 → 登记簿任务编号。
fn job_id(task_id: &TaskId) -> JobId {
    JobId::new(task_id.as_str())
}

/// 登记簿状态 → 端口状态。
///
/// `Foreground`/`Stopping` 都投影为运行中：前者不进任务列表，后者是“终止已请求、尚未结算”的
/// 内部状态，对外与运行中同形。
fn task_status(status: JobStatus) -> TaskStatus {
    match status {
        JobStatus::Foreground | JobStatus::Running | JobStatus::Stopping => TaskStatus::Running,
        JobStatus::Completed => TaskStatus::Completed,
        JobStatus::Failed => TaskStatus::Failed,
        JobStatus::Terminated => TaskStatus::Stopped,
    }
}

/// 登记簿错误 → 端口错误。
///
/// 端口只有四个取值：没有落点的失败（输出不可用、类型不支持、将来新增的取值）按“不可用”回答，
/// 不发明新语义。
fn map_error(error: JobsError) -> TaskError {
    match error {
        JobsError::NotFound(id) => TaskError::NotFound {
            task_id: id.as_str().to_owned(),
        },
        JobsError::QuotaExceeded => TaskError::QuotaExhausted,
        JobsError::InvalidSpec => TaskError::InvalidInput {
            detail: INVALID_SPEC_DETAIL.to_owned(),
        },
        // `Unavailable`、`OutputUnavailable`、`UnsupportedType` 以及将来新增的取值：端口没有
        // 对应原因，一律按“不可用”回答，不发明新语义。
        _ => TaskError::Unavailable,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/ports/task_jobs/tests.rs"]
mod tests;
