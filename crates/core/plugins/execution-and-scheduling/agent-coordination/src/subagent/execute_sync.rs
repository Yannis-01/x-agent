//! 同步执行：把一份 [`DispatchPlan`] 落实成一次“建子会话 → 提交输入 → 等终态”。
//!
//! 同步形态跟随父回合阻塞到子代理终态，不登记后台任务，也不产生任务运行时句柄；返回值是
//! 运行时报告的业务投影（[`SyncResult`]），而不是报告本身。三种执行形态共用
//! [`SubagentExecution`] 这一个接口，协调器按 [`DispatchPlan::form`] 选择实现，执行层不再
//! 判断形态。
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
//! 2. 把这次派发的元数据落到父会话的 `subagents/agent-<id>.meta.json`
//!    （[`crate::subagent::metadata_store`]）：子会话已经存在，元数据此后与它一一对应；写入
//!    失败只记 WARN，不改写派发结果。
//! 3. 用计划里的字段组装 [`AgentOptions`] 并提交一次输入（`source` 固定 `subagent`，
//!    `agent_kind` 按形态取同步/后台/继承型 fork，后台与 fork 的工具策略关闭后台能力，
//!    见 [`agent_options`]）。
//! 4. 以受理回执里的 `submission_id` 等待终态。
//! 5. 把终态投影成 [`DispatchResult::Sync`]，失败按 `project` 的规则映射。
//!
//! `duration_ms` 从本方法进入开始计时（含建会话），是本执行层能观察到的整段耗时；它不是
//! 模型或工具的净执行时间。
//!
//! # 本层没有落点的计划字段
//!
//! [`DispatchPlan::max_turns`] 与 [`DispatchPlan::isolation`] 在同步执行里**被忽略**：
//! [`RunAgentRequest`] 与 [`AgentOptions`] 都没有对应字段，本层没有地方施加它们，也不会
//! 伪装成已经生效。需要这两个能力的后台/继承型实现或后续任务各自补齐，调用方不要假设同步
//! 路径已经限制轮次或建立隔离工作区。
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

use std::sync::Arc;
use std::time::Instant;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{
    BoxFuture, DispatchResult, SubagentForm, SubagentMetadataStore, SyncResult,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId as RuntimeAgentId, AgentKind, AgentOptions, LoopLimits, LoopOutcome,
    NotProcessedReason, Prompt, RunAgentRequest, RunReport, SubmissionOutcome, SubmissionReport,
    ToolPolicy,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::context::PermissionMode;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{CreateSessionParams, SessionError};
use core_contracts::SessionId;

use crate::subagent::metadata_store::record_metadata;
use crate::subagent::result::SubagentResults;
use crate::subagent::types::DispatchPlan;

/// 子代理来源标识：参与实例复用比较，用来区分“派发出来的实例”与其他来源。
///
/// 三种执行形态共用这一个来源值；形态本身由 `AgentOptions::mode` 表达，见 [`agent_options`]。
pub(crate) const SOURCE: &str = "subagent";

/// 未声明 `agent_type` 时的类型名，与定义层的内置兜底保持一致。
const GENERAL_PURPOSE: &str = "general-purpose";

/// 执行层接口：把计划落实成一次运行。
///
/// 三种执行形态共用这一签名，由协调器按 [`DispatchPlan::form`] 选择实现；实现只读计划，
/// 不回查定义目录、不改写形态（降级由派发层决定并在结果里标注）。
///
/// 失败约定：上游调用失败按 `crate::error` 映射；执行结果侧的取消映射为
/// [`AgentCoordinationError::Cancelled`]，失败映射为 [`AgentCoordinationError::Runtime`]。
pub trait SubagentExecution: Send + Sync {
    /// 执行一份派发计划，返回该形态的结果。
    ///
    /// 同步实现阻塞到子代理终态；后台与继承型实现会在受理后立即返回，由后续任务补上。
    fn execute<'a>(
        &'a self,
        plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>>;
}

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
    /// 结果层：把这次运行的 submission 标识写回台账。
    results: Arc<dyn SubagentResults>,
    /// 元数据存储：子会话建好之后、提交运行之前把这次派发的元数据落盘。
    metadata: Arc<dyn SubagentMetadataStore>,
}

impl SyncExecution {
    /// 用运行时、会话服务、结果层与元数据存储的 `Arc` 构造同步执行。
    ///
    /// 装配方在 `apply` 时把上游服务包进 `Arc`、把与结果层**同一份**台账的结果层交给这里；
    /// 测试按同样的形状包装替身。
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        results: Arc<dyn SubagentResults>,
        metadata: Arc<dyn SubagentMetadataStore>,
    ) -> Self {
        Self {
            runtime,
            session,
            results,
            metadata,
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
            // 子代理标识同时就是子会话标识；这里只换标识类型，不改值。
            let session_id = create_child_session(&self.session, &plan).await?;

            // 子会话已经建好：把这次派发的台账第一次落盘。盘上的 id 因此一定是最终 id；
            // 写失败只记 WARN，不影响执行。
            self.results.persist_dispatch(plan.clone()).await;

            // 子会话已经建好：把这次派发的元数据落盘，此后它与子代理一一对应。写失败只记 WARN，
            // 元数据是旁路事实，不改写派发结果。
            record_metadata(self.metadata.as_ref(), &plan).await;

            let receipt = self
                .runtime
                .api
                .run_agent(RunAgentRequest::new(
                    session_id.clone(),
                    Prompt::text(plan.input.task_prompt.clone()),
                    agent_options(&plan),
                ))
                .await
                .map_err(crate::error::agent_error)?;
            // 受理之后立刻把提交标识写回台账：此后列表/查询与续命都能对齐运行时里的这次提交。
            record_submission(self.results.as_ref(), &plan, &receipt.submission_id).await;
            let report = self
                .runtime
                .api
                .wait_submission(&session_id, &receipt.submission_id)
                .await
                .map_err(crate::error::agent_error)?;

            project(&plan, report, elapsed_ms(started))
        })
    }
}

/// 把一次受理返回的 submission 标识写回台账；失败只记一条固定告警。
///
/// 三种执行形态共用：提交标识是"这次尝试"的凭据，写不进去不影响运行本身——调用方拿到的是执行
/// 结果，台账缺一个编号是另一件事，不该把它换成一次派发失败。
pub(crate) async fn record_submission(
    results: &dyn SubagentResults,
    plan: &DispatchPlan,
    submission_id: &agent_runtime_contracts::execution_and_scheduling::SubmissionId,
) {
    if let Err(error) = results
        .attach_submission(&plan.agent_id, submission_id.as_str().to_owned())
                .await
    {
        tracing::warn!(
            agent_id = %plan.agent_id,
            code = error.code(),
            "the accepted submission could not be recorded in the dispatch ledger"
        );
    }
}

/// 用计划里的标识建子会话：同步与后台执行共用同一步，参数与错误映射完全一致。
///
/// 参数一一对应：`session_id = agent_id`（子代理标识等于子会话标识）、
/// `parent_session_id = plan.parent_session_id`、`agent = definition_name`，权限模式按
/// `permission_mode` 映射，工作目录按 `cwd` 覆写（`None` 表示跟随父会话/宿主默认）。
///
/// `AlreadyExists` 归到 [`AgentCoordinationError::Internal`]（`detail` 为
/// `"session already exists"`）：子会话标识由派发层新铸，重复出现只可能是调用方重试了一次
/// 已经派发过的请求，那是调用方的 bug，不是“代理不存在”；后者会让调用方以为可以换个标识重试。
///
/// 返回子会话标识，供随后的 `run_agent` 使用。
pub(crate) async fn create_child_session(
    session: &SessionService,
    plan: &DispatchPlan,
) -> Result<SessionId, AgentCoordinationError> {
    let session_id = SessionId::from(plan.agent_id.as_str());
    let params = CreateSessionParams {
        session_id: Some(session_id.clone()),
        parent_session_id: Some(plan.parent_session_id.clone()),
        agent: Some(plan.definition_name.clone()),
        permission_mode: permission_mode(plan.permission_mode.as_deref()),
        // `None` 表示不覆写：子会话跟随父会话/宿主默认的工作目录。
        cwd: plan.cwd.clone(),
        ..CreateSessionParams::default()
    };
    session
        .api
        .create_session(params)
        .await
        .map_err(|error| match error {
            SessionError::AlreadyExists => AgentCoordinationError::Internal {
                detail: "session already exists".to_owned(),
            },
            other => crate::error::session_error(&plan.agent_id, other),
        })?;
    Ok(session_id)
}

/// 把计划里的执行选项翻译成运行时 [`AgentOptions`]。
///
/// 字段一一对应：身份取计划里的标识（标识类型不同，只换类型不改值）；`agent_type` 取请求
/// 原始值，未声明时按通用代理；系统提示原样透传；`extras` 留空，因为定义层目前不产生扩展值；
/// `source` 固定 [`SOURCE`]，使实例复用比较能识别来源；`agent_kind` 按 [`DispatchPlan::form`]
/// 取形态，运行时会把它带进事件；工具策略在定义给出的名单上按形态关闭后台能力，见
/// [`tool_policy_for`]。
///
/// 模型在计划里已经是运行期形状（含推理强度与输出上限），这里只做克隆，不再跨契约转换。
///
/// 三种执行形态共用这一份翻译：后台原样使用，继承型只覆写 `agent_id` 与 `parent_agent_id`
/// （子会话由分叉产生）。
pub(crate) fn agent_options(plan: &DispatchPlan) -> AgentOptions {
    AgentOptions {
        agent_id: RuntimeAgentId::from(plan.agent_id.as_str()),
        parent_agent_id: plan
            .parent_agent_id
            .as_ref()
            .map(|agent_id| RuntimeAgentId::from(agent_id.as_str())),
        agent_name: plan.definition_name.clone(),
        agent_type: plan
            .input
            .agent_type
            .clone()
            .unwrap_or_else(|| GENERAL_PURPOSE.to_owned()),
        agent_kind: Some(agent_kind(plan.form)),
        system_prompt: plan.system_prompt.clone(),
        extras: Default::default(),
        tool_policy: tool_policy_for(plan),
        model: plan.model.clone(),
        source: SOURCE.to_owned(),
    }
}

/// 执行形态到运行时 [`AgentKind`] 的映射；主代理不经过这里。
fn agent_kind(form: SubagentForm) -> AgentKind {
    match form {
        SubagentForm::Sync => AgentKind::Sync,
        SubagentForm::Background => AgentKind::Background,
        SubagentForm::InheritFork => AgentKind::InheritFork,
    }
}

/// 计划里的工具策略，再按形态写入后台能力：后台与继承型 fork 子代理不得把调用转到后台。
///
/// 同步形态原样返回（`None` 保持 `None`），不给工具面增加任何约束；另外两种形态在定义给出
/// 的策略上写 `allow_background = Some(false)`，没有策略时补一份空策略来承载这个能力位。
fn tool_policy_for(plan: &DispatchPlan) -> Option<ToolPolicy> {
    let mut policy = plan.tool_policy.clone();
    if matches!(
        plan.form,
        SubagentForm::Background | SubagentForm::InheritFork
    ) {
        policy
            .get_or_insert_with(ToolPolicy::default)
            .allow_background = Some(false);
    }
    policy
}

/// 把定义层给出的 `snake_case` 权限模式名映射成会话契约的 [`PermissionMode`]。
///
/// 定义文件里的写法是 camelCase，而 [`DispatchPlan::permission_mode`] 已经由定义层翻译成
/// `snake_case`（两者有意不同），所以不能复用会话契约里按 camelCase 解析的
/// `parse_permission_mode`。不认识的名称不猜：返回 `None` 并记一次 WARN，回退会话默认模式，
/// 具体取哪个由会话/宿主决定——猜一个模式等于悄悄放宽或收紧权限。
pub(crate) fn permission_mode(name: Option<&str>) -> Option<PermissionMode> {
    let name = name?;
    let mode = match name {
        "default" => PermissionMode::Default,
        "plan" => PermissionMode::Plan,
        "accept_edits" => PermissionMode::AcceptEdits,
        "dont_ask" => PermissionMode::DontAsk,
        "bypass_permissions" => PermissionMode::BypassPermissions,
        "auto" => PermissionMode::Auto,
        other => {
            tracing::warn!(
                permission_mode = other,
                "the session permission mode is unknown; falling back to the session default mode"
            );
            return None;
        }
    };
    Some(mode)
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

/// 空白回复按“无输出”处理：调用方无法区分的空串不如直接给 `None`。
fn output(reply: Option<String>) -> Option<String> {
    reply.filter(|text| !text.trim().is_empty())
}

/// 把已流逝时间换算成毫秒；极端长跑也不回绕到更小的值。
fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "../../tests/unit/subagent/execute_sync/tests.rs"]
mod tests;
