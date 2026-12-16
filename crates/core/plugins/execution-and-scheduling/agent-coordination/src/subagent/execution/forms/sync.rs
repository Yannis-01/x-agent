//! 同步执行：把一份 [`DispatchPlan`] 落实成一次“建子会话 → 提交输入 → 等终态”。
//!
//! 同步形态跟随父回合阻塞到子代理终态，结果由本层直接交给调用方；它**不**以异步形态交付，
//! 但会在任务登记簿里以前台形态留一条记录——登记事件、任务列表与进度上报与后台任务一致，
//! 区别是收场通知带 `foreground` 标记、结果由调用方同步取得，且任务编号与子会话共用同一个键。
//! 返回值是运行时报告的业务投影（[`SyncResult`]），而不是报告本身。各执行形态共用
//! [`SubagentExecution`] 这一个接口，协调器按 [`DispatchPlan::form`] 选择实现，执行层不再判断
//! 形态。
//!
//! # 为什么持有 `Arc<AgentRuntimeService>` / `Arc<SessionService>`
//!
//! 两个上游服务槽都**不是** `Clone`：槽里是 `Box<dyn …Api>`，克隆不了，也不该克隆——同一
//! 进程里只应有一个服务实例。装配方（协调器的 `apply`）在取得服务时只拿得到一次所有权，
//! 因此这里用 `Arc` 共享：`apply` 取一次 `Arc`，之后每次派发都通过它调用，不必每派发一次
//! 就重新解析服务引用。测试里没有 Cordis 上下文，按同样的形状构造
//! `Arc::new(AgentRuntimeService { api: Box::new(替身) })` 即可，见 `tests/support`。
//!
//! # 服务代次与过期风险
//!
//! 本宿主在 `apply` 之后**不重载插件**，上游服务在一代生命周期内不会被替换，因此在这里
//! 钉住一份 `Arc` 是安全的。若将来支持热重载，这个 `Arc` 会指向已经退役的一代，必须改用
//! `ServiceRef` 加 `call_async` 在每次调用时重新解析，不能继续共享这里持有的引用。
//!
//! # 一次执行的固定步骤
//!
//! 1. 用计划里的标识建子会话：`session_id = agent_id`（子代理标识等于子会话标识）、
//!    `parent_session_id = plan.parent_session_id`、`agent = definition_name`，权限模式按
//!    `permission_mode` 映射；`cwd` 不覆写，跟随父会话/宿主默认。
//!
//! **1.1 隔离工作副本**：计划请求隔离时，先确认宿主提供这项能力（缺席就在建会话**之前**拒绝），
//! 子会话建好之后为它建立副本；副本路径写进子会话元数据，运行收场（成功或失败）后收尾。
//! 未请求隔离时不碰任何工作副本。
//!
//! 2. 把这次派发的元数据落到父会话的 `subagents/agent-<id>.meta.json`
//!    （[`crate::subagent::result::metadata`]）：子会话已经存在，元数据此后与它一一对应；写入
//!    失败只记 WARN，不改写派发结果。
//! 3. 以**前台形态**登记任务（[`TaskRuntimePort::register`]）：与后台同形地进入登记事件、任务列表
//!    与进度上报；收场时（无论成败）结算一次，`task.notification` 因此带 `foreground` 标记。
//!    任务编号就是子代理标识，任务台账与子会话共用同一个键。登记带取消钩子，所以通用任务取消
//!    接口也能停止它。任务运行时不可用或登记被拒只记 WARN：同步结果由本层直接交给调用方，
//!    登记是旁路事实。
//!
//!    句柄一给出就把这次运行登记进进度上报表（[`SubagentProgress`]），等待终态返回后删除：
//!    前台没有在途 activation 表来收场，本层自己是唯一的删除点。
//! 4. 用计划里的字段组装 [`agent_runtime_contracts::execution_and_scheduling::AgentOptions`] 并提交一次输入（`source` 固定 `subagent`，
//!    `agent_kind` 按形态取同步/后台/继承型 fork，后台与 fork 的工具策略关闭后台能力，
//!    见 [`agent_options`]）。
//! 5. 以受理回执里的 `submission_id` 等待终态。
//! 6. 把终态投影成 [`DispatchResult::Sync`]，失败按 `project` 的规则映射；投影结论同时用于
//!    结算前台登记的任务。
//!
//! `duration_ms` 从本方法进入开始计时（含建会话），是本执行层能观察到的整段耗时；它不是
//! 模型或工具的净执行时间。
//!
//! # 计划字段的落点
//!
//! [`DispatchPlan::max_turns`] 写进 `RunAgentRequest.limits` 的 `max_turns`，由 Runtime 的
//! Loop 在本次 Run 内执行。隔离工作副本（[`DispatchPlan::isolation`]）由本层建立与收尾：
//! 子会话建好之后建立副本、运行收场后收尾，路径同时写进子会话元数据——同步结果没有工作区
//! 字段，路径按元数据与子会话查询。
//!
//! # 失败约定
//!
//! 上游错误按 `crate::error` 的唯一翻译点映射。会话创建是本层唯一的例外：`AlreadyExists`
//! 归到 [`AgentCoordinationError::Internal`]（`detail` 为 `"session already exists"`）而不是
//! `AgentNotFound`——子会话标识由派发层新铸，重复出现只能说明调用方重试了一次已经派发过的
//! 请求，那是调用方的 bug，不是“代理不存在”；后者会让调用方以为可以换个标识重试。
//!
//! 取消与失败分开：`CancelledBeforeStart` 与 `NotProcessed(Closing)` 是
//! [`AgentCoordinationError::Cancelled`]；`Failed`/`Interrupted`、其余 `NotProcessed` 与上游
//! 调用错误都是 [`AgentCoordinationError::Runtime`]，`detail` 优先取第一条 `LoopError` 的
//! `Display`。
//!
//! `detail` 是上游原文，按 `crate::error` 的模块规则只留在进程内错误对象里，不得进入工具
//! 载荷、SSE 正文或日志属性。
//!
//! 失败投影发生时，本层补一条 WARN 诊断日志（[`log_dispatch_failure`]）：字段只有标识、
//! 稳定错误码与 [`failure_labels`] 提取的枚举名。调用方拿到的固定文案不含原因，这条日志是
//! 运维在 Agent Runtime 滚动日志里定位「子代理为什么失败」的唯一入口。

use std::sync::Arc;
use std::time::Instant;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::SubagentWorkspacePort;
use agent_coordination_contracts::ports::{
    TaskHandle, TaskRuntimePort, TaskTerminalResult, TaskTerminalStatus,
};
use agent_coordination_contracts::subagent::{
    BoxFuture, DispatchResult, SubagentForm, SubagentMetadataStore, SubagentStatus, SyncResult,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, LoopOutcome, NotProcessedReason, Prompt, RunAgentRequest, RunReport, SubmissionId,
    SubmissionOutcome, SubmissionReport,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;

use crate::subagent::execution::isolation;
use crate::subagent::execution::task::cancel::cancel_hook;
use crate::subagent::execution::task::progress::SubagentProgress;
use crate::subagent::execution::task::registration::registration;
use crate::subagent::result::SubagentResults;
use crate::subagent::result::metadata::record_metadata;
use crate::subagent::result::outcome::project_outcome;
use crate::subagent::types::DispatchPlan;

use crate::subagent::execution::SubagentExecution;
use crate::subagent::execution::options::agent_options;
use crate::subagent::execution::session::create_child_session;
use crate::subagent::execution::submission::record_submission;

/// 同步执行：建子会话 → 提交输入 → 等待终态 → 投影 [`SyncResult`]。
///
/// 两个上游服务以 `Arc` 共享（它们不是 `Clone`），理由见模块文档；构造一次即可复用于任意
/// 多次派发，本结构内部无可变状态。结果层也一并注入：提交标识要在 `run_agent` 返回之后立刻写回
/// 台账（见 `record_submission`）。
pub struct SyncExecution {
    /// 代理运行时服务：受理输入并交付终态。
    runtime: Arc<AgentRuntimeService>,
    /// 会话服务：为子代理建立子会话。
    session: Arc<SessionService>,
    /// 任务运行时端口：以前台形态登记这次派发，并在收场时结算（不可用时整步跳过）。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 结果层：把这次运行的 submission 标识写回台账。
    results: Arc<dyn SubagentResults>,
    /// 进度上报表：前台任务与后台/继承型一样参与 `task.progress`，登记之后、提交之前写表，
    /// 等待终态返回后删除（前台没有在途 activation 表来收场）。
    progress: Arc<SubagentProgress>,
    /// 元数据存储：子会话建好之后、提交运行之前把这次派发的元数据落盘。
    metadata: Arc<dyn SubagentMetadataStore>,
    /// 隔离工作副本端口：请求隔离时为子会话建副本，收场后收尾；宿主缺席时按不可用拒绝。
    workspace: Arc<dyn SubagentWorkspacePort>,
}

impl SyncExecution {
    /// 用运行时、会话服务、任务运行时端口、结果层、进度上报表与元数据存储的 `Arc` 构造同步执行。
    ///
    /// 装配方在 `apply` 时把上游服务包进 `Arc`、把任务运行时端口（注册表缺席时为不可用桩）、
    /// 与结果层**同一份**台账的结果层、**本代次唯一的**进度上报表交给这里；测试按同样的形状
    /// 包装替身。`workspace` 是隔离工作副本端口，宿主没有这项能力时注入 [`DisabledWorkspace`]。
    ///
    /// [`DisabledWorkspace`]: agent_coordination_contracts::DisabledWorkspace
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        task_runtime: Arc<dyn TaskRuntimePort>,
        results: Arc<dyn SubagentResults>,
        progress: Arc<SubagentProgress>,
        metadata: Arc<dyn SubagentMetadataStore>,
        workspace: Arc<dyn SubagentWorkspacePort>,
    ) -> Self {
        Self {
            runtime,
            session,
            task_runtime,
            results,
            progress,
            metadata,
            workspace,
        }
    }

    /// 以前台形态登记这次派发；返回的句柄用于收场时结算。
    ///
    /// 前台任务与后台任务在登记事件、任务列表与进度上报上一致（登记簿的约定），因此它也**可被
    /// 通用任务取消接口停止**：钩子中断 Run、释放实例并结算派发台账，登记簿把任务结算成
    /// `Terminated`。父回合同步等待的那次提交随之中断，调用方拿到取消结果。
    ///
    /// 任务运行时不可用或登记被拒都只记 WARN 并返回 `None`：同步结果由本层直接交给调用方，
    /// 登记是旁路事实，不该把一次成功的派发换成失败（与后台形态“端口反悔即失败”不同——
    /// 那里没有同步结果可交）。
    fn register_foreground(&self, plan: &DispatchPlan) -> Option<TaskHandle> {
        if !self.task_runtime.is_available() {
            return None;
        }
        let cancel = cancel_hook(Arc::clone(&self.runtime), Arc::clone(&self.results), plan);
        match self
            .task_runtime
            .register(registration(plan, true), Some(cancel))
        {
            Ok(receipt) => Some(receipt.handle),
            Err(error) => {
                let error = crate::error::task_error(error);
                tracing::warn!(
                    target: crate::SUBAGENT_LOG_TARGET,
                    agent_id = %plan.agent_id,
                    code = error.code(),
                    "the foreground task could not be registered in the task registry"
                );
                None
            }
        }
    }
}

impl SubagentExecution for SyncExecution {
    /// 见 [`SubagentExecution::execute`]。
    fn execute<'a>(
        &'a self,
        plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>> {
        Box::pin(async move {
            let started = Instant::now();
            // 1.0 隔离能力检查先于建会话：请求了隔离而宿主没有这项能力时，不能在共享工作目录里
            //     建出子会话再拒绝。
            isolation::ensure_available(&plan, &self.workspace)?;
            // 子代理标识同时就是子会话标识；这里只换标识类型，不改值。
            let session_id = create_child_session(&self.session, &plan).await?;

            // 1.1 子会话已经建好：请求隔离时为它建立工作副本，子会话的工作目录随之切进副本。
            //     建立失败按派发失败报出，不回退共享工作目录。
            let lease = isolation::provision(&plan, &self.workspace, &session_id).await?;

            // 子会话已经建好：把这次派发的台账第一次落盘。盘上的 id 因此一定是最终 id；
            // 写失败只记 WARN，不影响执行。
            self.results.persist_dispatch(plan.clone()).await;

            // 子会话已经建好：把这次派发的元数据落盘，此后它与子代理一一对应。写失败只记 WARN，
            // 元数据是旁路事实，不改写派发结果；隔离路径随之写进 `worktreePath`。
            record_metadata(
                self.metadata.as_ref(),
                &plan,
                lease.as_ref().map(|lease| lease.path.as_path()),
            )
            .await;

            // 前台形态登记：与后台同形地可见；带取消钩子，登记后即可被通用取消接口停止；
            // 结束时结算一次。
            let handle = self.register_foreground(&plan);
            // 句柄一给出就登记进度上报表：前台任务同样参与 `task.progress`（登记簿的约定），且
            // 登记必须在 `run_agent` 之前——运行时可能在另一个任务里立刻开跑。前台没有后台监控
            // 台账，删除点就在下面的等待返回之后。
            if let Some(handle) = &handle {
                self.progress.track(session_id.clone(), handle.clone());
            }

            let mut request = RunAgentRequest::new(
                session_id.clone(),
                Prompt::text(plan.input.task_prompt.clone()),
                agent_options(&plan),
            );
            // 轮次预算属于单次 Run：计划里的上限经 `limits` 交给 Runtime 的 Loop 执行，
            // `None` 保持不额外限制。
            request.limits.max_turns = plan.presenter.max_turns;
            // 提交标识留给失败日志关联台账；提交/等待失败时同步留下上游的稳定错误码。
            let mut submission_id: Option<SubmissionId> = None;
            let (report, upstream_code) = match self.runtime.api.run_agent(request).await {
                Ok(receipt) => {
                    // 受理之后立刻把提交标识写回台账：此后列表/查询与续命都能对齐运行时里的
                    // 这次提交。
                    record_submission(self.results.as_ref(), &plan, &receipt.submission_id).await;
                    submission_id = Some(receipt.submission_id.clone());
                    let waited = self
                        .runtime
                        .api
                        .wait_submission(&session_id, &receipt.submission_id)
                        .await;
                    let upstream = waited.as_ref().err().map(|error| error.code());
                    (waited.map_err(crate::error::agent_error), upstream)
                }
                Err(error) => {
                    let upstream = error.code();
                    (Err(crate::error::agent_error(error)), Some(upstream))
                }
            };

            let outcome = match report {
                Ok(report) => {
                    // 等待已经返回：这次运行不会再有轮次，先删表项再结算。
                    self.progress.forget(&session_id);
                    // 投影先算：它同时是台账与任务登记簿的收场结论。失败摘要在投影消费报告
                    // 之前提取——投影取走所有权后，进程里就只剩含上游原文的 `detail`。
                    let status = project_outcome(&report.outcome).status;
                    let (failure_phase, failure_reason) = failure_labels(&report);
                    let result = project(&plan, report, elapsed_ms(started));
                    if let Err(error) = &result {
                        if !matches!(error, AgentCoordinationError::Cancelled) {
                            log_dispatch_failure(
                                &plan,
                                submission_id.as_ref(),
                                error,
                                failure_phase.as_deref(),
                                failure_reason.as_deref(),
                                elapsed_ms(started),
                            );
                        }
                    }
                    settle_foreground(self.task_runtime.as_ref(), handle.as_ref(), Some(status));
                    result
                }
                Err(error) => {
                    self.progress.forget(&session_id);
                    if !matches!(error, AgentCoordinationError::Cancelled) {
                        log_dispatch_failure(
                            &plan,
                            submission_id.as_ref(),
                            &error,
                            None,
                            upstream_code,
                            elapsed_ms(started),
                        );
                    }
                    settle_foreground(self.task_runtime.as_ref(), handle.as_ref(), None);
                    Err(error)
                }
            };
            // 运行收场（无论成败）之后收尾工作副本：没有未提交变更就删除，有变更就保留。
            isolation::release(&self.workspace, lease).await;
            outcome
        })
    }
}

/// 结算前台登记的任务：成功写 `Completed`、其余写 `Failed`。
///
/// 没有句柄（运行时不可用或登记被拒）时什么也不做；结算失败只记 WARN——同步结果已经交给
/// 调用方，任务台账写不进去是另一件事。
///
/// 摘要固定留空：前台形态不创建输出文件（结果由调用方同步拿到），写摘要只会触发一次
/// “输出不可用”的 WARN；通知里的摘要由登记簿的兜底文案补。
fn settle_foreground(
    task_runtime: &dyn TaskRuntimePort,
    handle: Option<&TaskHandle>,
    status: Option<SubagentStatus>,
) {
    let Some(handle) = handle else {
        return;
    };
    let result = TaskTerminalResult {
        status: match status {
            Some(SubagentStatus::Completed) => TaskTerminalStatus::Completed,
            _ => TaskTerminalStatus::Failed,
        },
        summary: None,
        usage: None,
    };
    if task_runtime.finish(handle, result).is_err() {
        tracing::warn!(
            target: crate::SUBAGENT_LOG_TARGET,"the settled foreground task could not be written to the task registry");
    }
}

/// 把提交报告投影成派发结果或协同层错误。
///
/// 规则（顺序即优先级）：
/// - `Executed` + `Completed`/`Stopped` → [`DispatchResult::Sync`]；`Stopped` 也带正文，
///   因为它是在预算或主动停止之前正常交付的结果；空白回复按“无输出”投影为 `None`；
/// - `Executed` + `Failed`/`Interrupted` → [`AgentCoordinationError::Runtime`]，`detail`
///   优先取第一条 `LoopError` 的 `Display`，没有错误记录时取终态的 `Debug`；
/// - `CancelledBeforeStart` → [`AgentCoordinationError::Cancelled`]；
/// - `NotProcessed(Closing)` → [`AgentCoordinationError::Cancelled`]：运行时不收新输入与
///   用户主动取消对调用方是同一件事，都不是失败；
/// - `NotProcessed(StartFailed|Faulted)` → [`AgentCoordinationError::Runtime`]，固定说明后
///   追加报告里第一条 [`AgentError`] 的稳定 `code()`（不带上游自由文本与本机路径）；
/// - `NotProcessed(Failed)` → [`AgentCoordinationError::Runtime`]，取前一次运行的第一条
///   `LoopError`。
///
/// 报告的 `errors` 只在这里用于“输入没有开始执行”的两个分支；已执行分支的原因在
/// `RunReport.errors` 里，两者不混用。
pub(crate) fn project(
    plan: &DispatchPlan,
    report: SubmissionReport,
    duration_ms: u64,
) -> Result<DispatchResult, AgentCoordinationError> {
    let SubmissionReport {
        outcome, errors, ..
    } = report;
    match outcome {
        SubmissionOutcome::Executed(run) => project_executed(plan, run, duration_ms),
        SubmissionOutcome::CancelledBeforeStart => Err(AgentCoordinationError::Cancelled),
        SubmissionOutcome::NotProcessed(reason) => project_not_processed(reason, &errors),
    }
}

/// 已执行报告的投影：成功取正文与用量，失败取第一条 Loop 错误。
fn project_executed(
    plan: &DispatchPlan,
    report: RunReport,
    duration_ms: u64,
) -> Result<DispatchResult, AgentCoordinationError> {
    let RunReport {
        outcome,
        reply,
        usage,
        errors,
        ..
    } = report;
    if matches!(outcome, LoopOutcome::Completed | LoopOutcome::Stopped) {
        return Ok(DispatchResult::Sync(SyncResult {
            content: output(reply),
            tool_calls: usage.tool_calls,
            duration_ms,
            usage,
            agent_id: plan.agent_id.clone(),
            actual_form: SubagentForm::Sync,
        }));
    }
    Err(AgentCoordinationError::Runtime {
        detail: errors
            .first()
            .map_or_else(|| format!("{outcome:?}"), ToString::to_string),
    })
}

/// 未执行提交的投影：关闭中的运行时是取消，其余是运行时失败。
///
/// `Closing` 在匹配里直接返回取消，避免再留一条永远走不到的分支。
fn project_not_processed(
    reason: NotProcessedReason,
    errors: &[AgentError],
) -> Result<DispatchResult, AgentCoordinationError> {
    match reason {
        NotProcessedReason::Closing => Err(AgentCoordinationError::Cancelled),
        NotProcessedReason::Failed {
            errors: loop_errors,
            ..
        } => Err(AgentCoordinationError::Runtime {
            detail: loop_errors
                .first()
                .map_or_else(|| "the previous run failed".to_owned(), ToString::to_string),
        }),
        // 前一次运行失败时报告里带的是 `LoopError`，而“输入未开始执行”的两个原因会把上游
        // `AgentError` 放在报告顶层；只追加稳定 `code()`，不带上游自由文本与本机路径。
        NotProcessedReason::StartFailed => Err(AgentCoordinationError::Runtime {
            detail: with_error_code("the run failed to start", errors),
        }),
        NotProcessedReason::Faulted => Err(AgentCoordinationError::Runtime {
            detail: with_error_code("the agent instance faulted", errors),
        }),
    }
}

/// 固定说明后追加第一条上游错误的稳定 `code()`；没有错误时只留固定说明。
fn with_error_code(message: &str, errors: &[AgentError]) -> String {
    match errors.first() {
        Some(error) => format!("{message}: {}", error.code()),
        None => message.to_owned(),
    }
}

/// 投影会返回失败时，从提交报告提取稳定的失败分类，供失败日志使用。
///
/// - 执行以失败或中断收场：取首条 Loop 错误的 `ErrorPhase`/`LoopErrorReason` 枚举名——与
///   [`project`] 的 `detail` 取首条的理由一致：它是阻止这次运行的直接原因；
/// - 输入未处理：`Failed` 取前一运行的首条 Loop 错误；`StartFailed`/`Faulted` 取报告顶层
///   首条 `AgentError` 的稳定错误码。
///
/// `LoopError::message` 与错误码以外的上游原文按模块规则不进日志；没有结构化原因（例如
/// 失败但未记录任何 Loop 错误）时对应项为 `None`。取消与关闭中的运行时不是失败，不在这里
/// 分类。
fn failure_labels(report: &SubmissionReport) -> (Option<String>, Option<String>) {
    let loop_error = match &report.outcome {
        // 执行以失败或中断收场：Loop 错误按发生顺序取首条。
        SubmissionOutcome::Executed(run)
            if matches!(run.outcome, LoopOutcome::Failed | LoopOutcome::Interrupted) =>
        {
            run.errors.first()
        }
        // 前一运行失败导致输入未处理：取那次运行的首条 Loop 错误。
        SubmissionOutcome::NotProcessed(NotProcessedReason::Failed { errors, .. }) => {
            errors.first()
        }
        // 输入没有开始执行：报告顶层错误给出稳定的上游错误码。
        SubmissionOutcome::NotProcessed(
            NotProcessedReason::StartFailed | NotProcessedReason::Faulted,
        ) => {
            return (
                None,
                report.errors.first().map(|error| error.code().to_owned()),
            );
        }
        _ => return (None, None),
    };
    (
        loop_error.map(|error| format!("{:?}", error.phase)),
        loop_error.map(|error| format!("{:?}", error.reason)),
    )
}

/// 子代理派发失败的诊断日志：固定句子加标识、稳定错误码与枚举名。
///
/// `failure_phase`/`failure_reason` 来自 [`failure_labels`] 或上游 `AgentError::code`（同样是
/// 稳定标识）；`AgentCoordinationError::detail` 的上游原文按模块规则不进属性。取消不是失败，
/// 调用方过滤后再进来。
fn log_dispatch_failure(
    plan: &DispatchPlan,
    submission_id: Option<&SubmissionId>,
    error: &AgentCoordinationError,
    failure_phase: Option<&str>,
    failure_reason: Option<&str>,
    duration_ms: u64,
) {
    tracing::warn!(
        target: crate::LOG_TARGET,
        agent_id = %plan.agent_id,
        parent_session_id = %plan.parent_session_id,
        submission_id = submission_id.map(SubmissionId::as_str),
        code = error.code(),
        failure_phase,
        failure_reason,
        duration_ms,
        "the subagent dispatch failed"
    );
}

/// 空白回复按“无输出”处理：调用方无法区分的空串不如直接给 `None`。
fn output(reply: Option<String>) -> Option<String> {
    reply.filter(|text| !text.trim().is_empty())
}

/// 把已流逝时间换算成毫秒；极端长跑也不回绕到更小的值。
fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "../../../../tests/unit/subagent/execution/forms/sync/tests.rs"]
mod tests;
