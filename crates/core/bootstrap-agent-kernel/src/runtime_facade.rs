//! kernel 背书的 AgentRuntimeService 兼容 facade（PR-9，adapters_and_migration.md 8.1/8.2）。
//!
//! 实现 v2 公开契约 `AgentRuntimeApi`，把 run_agent／wait_submission／status／
//! list／abort／dispose／shutdown 映射到 PR-7 宿主适配（KernelHostAdapter）背后的
//! 内核 LoopFactory／AgentRuntime。消费方（session-controller／agent-coordination）
//! 经同一 `AgentRuntimeService` 服务槽消费，无需改代码。
//!
//! 接口映射（候选，待契约冻结）：
//!
//! - run_agent → `KernelHostAdapter::prompt`（内核 start／steer）：Started 句柄 →
//!   `RunDisposition::Started`；排队转向（resulting_run 为空）→ `Queued`。
//!   同一逻辑输入幂等：facade 登记簿重放原回执，内核 operation_id 幂等接纳兜底，
//!   绝不双执行。
//! - wait_submission → 快照终态等待：终态后从已提交事实投影 `SubmissionReport`
//!   （回复复用 PR-7 committed_reply）。停泊 Run 已受理取消时经 resume 让内核驱动
//!   按持久 CancelRequested 收束（含停泊取消修复），不伪造终态。
//! - status／list → 注册表投影：忙闲复用 PR-7 `visibility_for_state`；内核信号
//!   订阅 watcher 与每次控制调用刷新缓存，同步接口不阻塞等待内核。
//! - abort → `KernelHostAdapter::abort`（内核 cancel）：受理不等于执行已停止。
//! - dispose → 取消收束＋内核 close＋移出注册表；不删除会话与耐久事实。
//! - shutdown → 关闭受理门禁，按模式经内核 cancel/resume 收束全部登记 Run。
//!
//! 实例身份准入复用 agent-coordination 的 admission 比较（owns/identity_conflict）：
//! 本代次不挂载 v2 Runtime，准入 waterfall 不被派发，协同插件挂在上面的身份守护
//! 由本层以同一对函数执行；其余字段按 v2 `admission::merge_options` 同规则合并
//! （运行期旋钮非空即刷新，agent_id/parent 身份必须一致）。交互式语义是进程级
//! 事实，由装配方从 LaunchContextService 解析后经 `with_interactive` 传入，同一
//! 进程内全部实例共享，单次输入不能改写（与 v2 Runtime 同源同口径）。
//!
//! 安全不变量：同一 run 幂等不双执行；Unknown 事实不改写为 Cancelled；公开载荷
//! 仍由消费方用同一契约 DTO 构造（本 facade 不新增公开字段）；opt-in 默认 v2。
//! 服务发布适配在 agent-kernel crate 的 `AgentRuntimeProviderPlugin`（插件适配
//! 入口归属批准插件 crate）；本模块只提供映射实现，由装配方构造后经其发布。
//! 身份映射复用 PR-7 IdentityMap（session↔turn／prompt↔run）；输入级 Turn 候选
//! 标注待裁决。生产代码禁 unwrap/expect/panic/未检查下标；计数受控递增，锁不跨 await。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_runtime_contracts::agent_kernel::{
    CloseRunRequest, RecoveryScanRequest, RunState, RunSubscription, RunTerminal, RuntimeSignal,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AbortDisposition, AbortReceipt, AgentError, AgentIdentity, AgentInstanceId, AgentOptions,
    AgentSnapshot, AgentState, AgentStatus, ErrorPhase, InstanceLineage, LoopError,
    LoopErrorReason, LoopOutcome, LoopStatus, NotProcessedReason, RunAgentReceipt, RunAgentRequest,
    RunDisposition, RunReport, RuntimeId, RuntimeLifecycle, ShutdownMode, StopReason, SubmissionId,
    SubmissionOutcome, SubmissionReport, UsageSummary, VisibilityStatus, identity_for_instance,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeApi;
use core_contracts::agent_kernel::{DurableFact, KernelError, KernelErrorCode, RunId};
use core_contracts::{CancellationToken, SessionId, TurnId};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;

use super::host_adapter::{
    HostAdapterError, HostPromptDisposition, KernelHostAdapter, control_operation_id,
    prompt_fingerprint, prompt_key_for, visibility_for_state,
};

/// v2 RunId 与内核 RunId 是不同标识域：公开载荷沿用 v2 标识类型，值为内核 run_id
/// 字符串（公开协议把 run_id 当不透明字符串，字段与序列化不变）。
type V2RunId = agent_runtime_contracts::execution_and_scheduling::RunId;

/// 单调分配 facade 运行时标识（与 v2 NEXT_RUNTIME 同口径：进程启动时刻起点，
/// 避免重启后与旧消息标识冲突）。
static NEXT_KERNEL_RUNTIME: std::sync::LazyLock<AtomicU64> =
    std::sync::LazyLock::new(|| AtomicU64::new(initial_runtime_id()));

/// 本次进程的第一个 facade 运行时序号：非零，受控取模。
fn initial_runtime_id() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(1)
        .checked_rem(1_000_000_000_000)
        .filter(|value| *value != 0)
        .unwrap_or(1)
}

/// 排水收束的有界等待（机制护栏，非性能阈值；与 PR-8 CutoverConfig 同口径）。
const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// 终态等待轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// 恢复扫描单页上限与页数上限（有界）。
const SCAN_PAGE_LIMIT: u32 = 256;
const SCAN_MAX_PAGES: u32 = 64;

/// 内核错误 → v2 稳定错误码（候选映射，待契约冻结）。
///
/// 消费方按 AgentError 分流 HTTP 状态码；这里保持与 v2 相同的错误类别语义，
/// 不新增公开错误码。
pub fn map_kernel_error(error: KernelError) -> AgentError {
    match error.code {
        KernelErrorCode::InvalidInput
        | KernelErrorCode::InvalidRunLimits
        | KernelErrorCode::SchemaUnsupported
        | KernelErrorCode::ContextContractViolation => AgentError::InvalidInput,
        KernelErrorCode::IdempotencyConflict
        | KernelErrorCode::RevisionConflict
        | KernelErrorCode::RunBindingChanged
        | KernelErrorCode::BindingChanged
        | KernelErrorCode::ArgumentsChanged
        | KernelErrorCode::SubjectChanged => AgentError::AgentOptionsConflict,
        KernelErrorCode::RunNotFound => AgentError::NotFound,
        KernelErrorCode::RunTerminated | KernelErrorCode::StaleRun => AgentError::StaleInstance,
        KernelErrorCode::QueueFull => AgentError::QueueFull,
        KernelErrorCode::ResourceExhausted | KernelErrorCode::BudgetExceeded => {
            AgentError::InstanceLimit
        }
        KernelErrorCode::Cancelled => AgentError::CancelledBeforeStart,
        KernelErrorCode::NotReady
        | KernelErrorCode::Unavailable
        | KernelErrorCode::PolicyUnavailable
        | KernelErrorCode::ApprovalUnavailable
        | KernelErrorCode::JournalUnavailable
        | KernelErrorCode::ReceiptUnavailable
        | KernelErrorCode::AuditUnavailable => {
            // 这些内核错误都表示“本次输入需要的服务或会话暂时不可用”。公开契约把它们折叠成
            // 同一个稳定错误码，调用方（子代理派发、会话控制器）只能拿到它；上游错误码与诊断
            // 说明必须在这里留一次，否则“为什么不可用”在日志里没有任何痕迹。
            tracing::warn!(
                code = ?error.code,
                message = %error.message,
                reason = "kernel_error_mapped",
                "session_unavailable"
            );
            AgentError::SessionUnavailable
        }
        _ => AgentError::WorkerFaulted,
    }
}

/// 宿主适配错误 → v2 稳定错误码。
pub fn map_host_error(error: HostAdapterError) -> AgentError {
    match error {
        HostAdapterError::InvalidInput(_) => AgentError::InvalidInput,
        HostAdapterError::IdentityConflict(_) => AgentError::AgentOptionsConflict,
        HostAdapterError::Kernel(error) => map_kernel_error(error),
    }
}

/// 内核终态 → v2 LoopOutcome＋StopReason（与 PR-7 dual_read 归一类别互逆）。
///
/// BudgetExceeded 映射 Stopped；内核不区分具体预算项，stop_reason 留空
/// （候选，待裁决：不伪造 MaxTurns/MaxTokens 等具体原因）。
pub fn outcome_for_terminal(terminal: RunTerminal) -> (LoopOutcome, Option<StopReason>) {
    match terminal {
        RunTerminal::Completed => (LoopOutcome::Completed, None),
        RunTerminal::Cancelled => (LoopOutcome::Interrupted, None),
        RunTerminal::Failed => (LoopOutcome::Failed, None),
        RunTerminal::BudgetExceeded => (LoopOutcome::Stopped, None),
    }
}

/// 内核 RunState → v2 LoopStatus 投影（候选）。
fn loop_status_for_state(state: RunState) -> LoopStatus {
    match state {
        RunState::Terminated(RunTerminal::Completed) => LoopStatus::Completed,
        RunState::Terminated(RunTerminal::Failed) => LoopStatus::Failed,
        RunState::Terminated(_) => LoopStatus::Stopped,
        RunState::WaitingExternal => LoopStatus::Running,
        _ => LoopStatus::Running,
    }
}

/// 由在册父实例推导继承位置。
///
/// 父代理标识在本进程里同时也是父实例的会话标识（派发层让子会话标识等于子代理标识），因此直接
/// 按它查注册表即可。父实例不在本代次时返回缺省值：内核门面不查询会话树，按"该实例自己就是根"
/// 降级，与 v2 Runtime 在查不到父实例时的处理一致。
fn lineage_for(
    sessions: &BTreeMap<String, SessionEntry>,
    options: &AgentOptions,
) -> InstanceLineage {
    let Some(parent_agent_id) = options.parent_agent_id.as_ref() else {
        return InstanceLineage::default();
    };
    let Some(parent) = sessions
        .values()
        .find(|entry| entry.identity.agent_id.as_str() == parent_agent_id.as_str())
    else {
        return InstanceLineage::default();
    };
    InstanceLineage {
        parent_session_id: Some(parent.identity.session_id.clone()),
        main_session_id: Some(parent.identity.main_session_id.clone()),
        main_agent_id: Some(parent.identity.main_agent_id.clone()),
    }
}

/// 与 v2 normalize_request 同规则的输入规范化／校验（公开错误类别一致）。
fn normalize_request(mut request: RunAgentRequest) -> Result<RunAgentRequest, AgentError> {
    let agent_options = &mut request.agent_options;
    request.session_id = request.session_id.as_str().trim().into();
    agent_options.agent_id = agent_options.agent_id.as_str().trim().into();
    agent_options.parent_agent_id = agent_options
        .parent_agent_id
        .as_ref()
        .map(|id| id.as_str().trim().into());
    agent_options.agent_name = agent_options.agent_name.trim().to_owned();
    agent_options.agent_type = agent_options.agent_type.trim().to_owned();
    agent_options.system_prompt = agent_options.system_prompt.trim().to_owned();
    if request.session_id.as_str().trim().is_empty()
        || request.prompt.text.trim().is_empty()
        || agent_options.agent_id.is_empty()
        || agent_options.agent_name.is_empty()
        || agent_options.parent_agent_id.as_ref() == Some(&agent_options.agent_id)
    {
        return Err(AgentError::InvalidInput);
    }
    if let Some(model) = &mut agent_options.presenter.model {
        model.provider = model.provider.trim().to_owned();
        model.model = model.model.trim().to_owned();
        model.reasoning_effort = model
            .reasoning_effort
            .as_ref()
            .map(|value| value.trim().to_owned());
        if model.provider.is_empty() || model.model.is_empty() {
            return Err(AgentError::InvalidInput);
        }
    }
    fn names(values: &mut Vec<String>) {
        *values = values
            .iter()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect();
        values.sort();
        values.dedup();
    }
    if let Some(policy) = &mut agent_options.presenter.tool_policy {
        names(&mut policy.deny);
        if let Some(allow) = &mut policy.allow {
            names(allow);
        }
    }
    Ok(request)
}

/// 实例身份准入：先复用 agent-coordination 的准入守护，再按 v2 规则合并。
///
/// 本代次不挂载 v2 Runtime，两个协同插件注册在准入 waterfall 上的身份监听不会被派发；
/// 这里直接调用同一对比较函数（两侧的 `owns`/`identity_conflict`），使团队成员与子代理实例
/// 的身份守护在 facade 路径与 v2 路径逐字段一致：本层装配的实例（source 为 team/
/// subagent，或 extras 带团队键）改身份必须 dispose 后重建，否则 AgentOptionsConflict；
/// 其它实例（宿主装配的主会话）不受该守护，只走下面的合并规则。拆分后两侧人群不相交，
/// OR 两份判据等价于原合并判据。
fn admit_options(
    current: &AgentOptions,
    requested: &AgentOptions,
) -> Result<AgentOptions, AgentError> {
    if (codeagent_plugin_subagent::admission::owns(current)
        || codeagent_plugin_agent_team::admission::owns(current))
        && codeagent_plugin_subagent::admission::identity_conflict(current, requested)
    {
        return Err(AgentError::AgentOptionsConflict);
    }
    merge_options(current, requested)
}

/// 实例复用合并规则：逐字段镜像 v2 `admission::merge_options`
/// （agent-runtime/src/v2/runtime/admission.rs）。
///
/// `agent_id` 必须相等；`parent_agent_id` 未声明沿用、实例无父时声明即收养、
/// 双方都有声明必须相等；其余字段「非空即刷新」，空值表示未声明、沿用当前值。
/// 身份字段（name/type/kind/source/extras）的守护不在这里，由上面的准入检查完成。
fn merge_options(
    current: &AgentOptions,
    requested: &AgentOptions,
) -> Result<AgentOptions, AgentError> {
    if current.agent_id != requested.agent_id {
        return Err(AgentError::AgentOptionsConflict);
    }
    let parent_agent_id = match (&requested.parent_agent_id, &current.parent_agent_id) {
        // 未声明：沿用实例的归属，不让一次普通输入把子代理变成孤儿。
        (None, current) => current.clone(),
        // 实例本来没有父代理，请求声明了一个：收养。
        (Some(requested), None) => Some(requested.clone()),
        (Some(requested), Some(current)) if requested == current => Some(requested.clone()),
        // 改归属等于换身份，必须 dispose 后重建。
        (Some(_), Some(_)) => return Err(AgentError::AgentOptionsConflict),
    };
    Ok(AgentOptions {
        agent_id: current.agent_id.clone(),
        parent_agent_id,
        agent_name: declared(&requested.agent_name, &current.agent_name),
        agent_type: declared(&requested.agent_type, &current.agent_type),
        agent_kind: requested.agent_kind.or(current.agent_kind),
        system_prompt: declared(&requested.system_prompt, &current.system_prompt),
        // 按键合并没有「删除某个键」的表达，因此整体替换；空 map 表示未声明。
        extras: if requested.extras.is_empty() {
            current.extras.clone()
        } else {
            requested.extras.clone()
        },
        presenter: merge_presenter(&current.presenter, &requested.presenter),
        source: declared(&requested.source, &current.source),
    })
}

/// Preserve undeclared presentation fields when a reused instance accepts new input.
fn merge_presenter(
    current: &agent_runtime_contracts::execution_and_scheduling::AgentPresenter,
    requested: &agent_runtime_contracts::execution_and_scheduling::AgentPresenter,
) -> agent_runtime_contracts::execution_and_scheduling::AgentPresenter {
    agent_runtime_contracts::execution_and_scheduling::AgentPresenter {
        tool_policy: requested
            .tool_policy
            .clone()
            .or_else(|| current.tool_policy.clone()),
        model: requested.model.clone().or_else(|| current.model.clone()),
        mcp_servers: requested
            .mcp_servers
            .clone()
            .or_else(|| current.mcp_servers.clone()),
        skills: requested.skills.clone().or_else(|| current.skills.clone()),
        hooks: requested.hooks.clone().or_else(|| current.hooks.clone()),
        effort: requested.effort.clone().or_else(|| current.effort.clone()),
        memory: requested.memory.clone().or_else(|| current.memory.clone()),
        permission_mode: requested
            .permission_mode
            .clone()
            .or_else(|| current.permission_mode.clone()),
        max_turns: requested.max_turns.or(current.max_turns),
        initial_prompt: requested
            .initial_prompt
            .clone()
            .or_else(|| current.initial_prompt.clone()),
    }
}

/// 请求里声明的值非空就采用，否则沿用当前值（与 v2 同规则）。
fn declared(requested: &str, current: &str) -> String {
    if requested.trim().is_empty() {
        current.to_owned()
    } else {
        requested.to_owned()
    }
}

/// 一条已受理输入的 facade 登记。
#[derive(Clone)]
struct SubmissionEntry {
    receipt: RunAgentReceipt,
    prompt_key: String,
    fingerprint: String,
    turn_id: TurnId,
    /// 已绑定的内核 Run；排队转向尚未形成后继 Run 时为空。
    kernel_run: Option<RunId>,
    /// 受理时会话当前 Run（区分排队转向的后继）。
    admission_current: Option<RunId>,
    abort_requested: bool,
    /// 已结算终态缓存（幂等重 wait 返回同一报告）。
    report: Option<SubmissionReport>,
}

/// 一个会话的 facade 实例登记（对应 v2 实例目录条目）。
struct SessionEntry {
    identity: AgentIdentity,
    generation: u64,
    /// 实例当前生效的选项（受理时按准入规则合并写回，对应 v2 实例的 options）。
    options: AgentOptions,
    visibility: VisibilityStatus,
    loop_status: LoopStatus,
    agent_status: AgentStatus,
    next_submission_seq: u64,
    current_run: Option<RunId>,
    submissions: BTreeMap<String, SubmissionEntry>,
    /// prompt_key → submission_id（幂等重放）。
    prompt_index: BTreeMap<String, String>,
}

impl SessionEntry {
    /// 对外快照：交互式语义取进程级事实（装配方从启动上下文解析），全部实例共享。
    fn snapshot(&self, interactive: bool) -> AgentSnapshot {
        AgentSnapshot {
            identity: self.identity.clone(),
            agent_state: AgentState {
                status: self.visibility,
                loop_status: self.loop_status,
                agent_status: self.agent_status,
            },
            interactive,
        }
    }
}

struct FacadeState {
    lifecycle: RuntimeLifecycle,
    sessions: BTreeMap<String, SessionEntry>,
    /// 会话代次计数：dispose 后重建实例获得新代次（不重置）。
    generations: BTreeMap<String, u64>,
    /// 内核 run_id → 会话（信号 watcher 定位）。
    run_index: BTreeMap<String, String>,
    /// shutdown 结算归档：实例目录清空后，已受理输入仍可领取终态
    /// （契约：等待直到结算、取消或实例关闭；v2 经 watch 通道交付同一语义）。
    settled: BTreeMap<String, BTreeMap<String, SubmissionReport>>,
}

impl Default for FacadeState {
    fn default() -> Self {
        Self {
            lifecycle: RuntimeLifecycle::Open,
            sessions: BTreeMap::new(),
            generations: BTreeMap::new(),
            run_index: BTreeMap::new(),
            settled: BTreeMap::new(),
        }
    }
}

/// watcher 守护：最后一个 facade 克隆释放时取消订阅任务。
struct WatcherGuard {
    cancel: CancellationToken,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Ok(mut task) = self.task.lock()
            && let Some(handle) = task.take()
        {
            handle.abort();
        }
    }
}

/// kernel 背书的 AgentRuntimeService 兼容 facade（opt-in 替代提供方）。
///
/// 不拥有第二套 Loop：执行全部经 PR-7 宿主适配进入内核；本层只做契约映射、
/// 幂等登记与只读投影。克隆共享同一注册表与 watcher。
pub struct KernelAgentRuntimeFacade {
    adapter: Arc<KernelHostAdapter>,
    state: Arc<Mutex<FacadeState>>,
    runtime_id: RuntimeId,
    watcher: Option<Arc<WatcherGuard>>,
    drain_timeout: Duration,
    /// 进程级交互式语义：装配方从 LaunchContextService 解析后传入；同一进程内
    /// 全部实例共享（v2 口径），单次输入不能改写。
    interactive: bool,
}

impl Clone for KernelAgentRuntimeFacade {
    fn clone(&self) -> Self {
        Self {
            adapter: Arc::clone(&self.adapter),
            state: Arc::clone(&self.state),
            runtime_id: self.runtime_id.clone(),
            watcher: self.watcher.clone(),
            drain_timeout: self.drain_timeout,
            interactive: self.interactive,
        }
    }
}

impl KernelAgentRuntimeFacade {
    /// 以 PR-7 宿主适配构造 facade；在 tokio 上下文内构造时启动信号 watcher。
    ///
    /// 交互式语义按缺省启动方式（交互式）解析，与 `core_runtime_services::launch_mode`
    /// 在服务缺席时的口径一致；装配方已知启动方式时应使用 [`Self::with_interactive`]。
    pub fn new(adapter: Arc<KernelHostAdapter>) -> Self {
        Self::with_interactive(adapter, true)
    }

    /// 以 PR-7 宿主适配与进程级交互式语义构造 facade。
    ///
    /// `interactive` 来自本次进程的启动方式（LaunchContextService），不是单次输入的
    /// 声明：同一进程内全部实例共享该决定，继承型 fork 的父级交互判定据此工作。
    pub fn with_interactive(adapter: Arc<KernelHostAdapter>, interactive: bool) -> Self {
        let runtime_id = RuntimeId::new(format!(
            "kernel-runtime-{}",
            NEXT_KERNEL_RUNTIME.fetch_add(1, Ordering::Relaxed)
        ));
        let state = Arc::new(Mutex::new(FacadeState::default()));
        let watcher = tokio::runtime::Handle::try_current().ok().map(|handle| {
            let cancel = CancellationToken::new();
            let task = handle.spawn(watch_signals(
                Arc::clone(&adapter),
                Arc::clone(&state),
                cancel.clone(),
            ));
            Arc::new(WatcherGuard {
                cancel,
                task: Mutex::new(Some(task)),
            })
        });
        Self {
            adapter,
            state,
            runtime_id,
            watcher,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            interactive,
        }
    }

    /// 身份登记簿（内部追溯读取；复用 PR-7 IdentityMap）。
    pub fn identity(&self) -> &super::host_adapter::IdentityMap {
        self.adapter.identity()
    }

    /// 宿主适配句柄（测试与宿主观测）。
    pub fn host_adapter(&self) -> &Arc<KernelHostAdapter> {
        &self.adapter
    }

    fn lock(&self) -> Result<MutexGuard<'_, FacadeState>, AgentError> {
        self.state.lock().map_err(|_| AgentError::InstanceFaulted)
    }

    /// 登记一次接纳：分配提交标识并映射受理形态。调用方已持有锁。
    ///
    /// 实例代次只在实例创建时递增：同一实例的多次提交共享同一 `instance_id`
    /// （v2 口径），dispose 后重建实例才获得新代次。`options` 是本次提交经准入
    /// 合并后的生效选项；实例已存在时按同一准入规则复核（并发受理竞态兜底）。
    fn admit_locked(
        &self,
        state: &mut FacadeState,
        session_id: &SessionId,
        prompt_key: &str,
        fingerprint: &str,
        receipt: &super::host_adapter::HostPromptReceipt,
        options: &AgentOptions,
    ) -> Result<RunAgentReceipt, AgentError> {
        if !state.sessions.contains_key(session_id.as_str()) {
            let generation = state
                .generations
                .entry(session_id.as_str().to_owned())
                .or_insert(0);
            *generation = generation
                .checked_add(1)
                .ok_or(AgentError::InstanceFaulted)?;
            let generation = *generation;
            let instance_id =
                AgentInstanceId::new(format!("{}-i{generation}", self.runtime_id.as_str()));
            state.sessions.insert(
                session_id.as_str().to_owned(),
                SessionEntry {
                    identity: identity_for_instance(
                        self.runtime_id.clone(),
                        instance_id,
                        session_id,
                        lineage_for(&state.sessions, options),
                        options,
                    ),
                    generation,
                    options: options.clone(),
                    visibility: VisibilityStatus::Idle,
                    loop_status: LoopStatus::Idle,
                    agent_status: AgentStatus::Idle,
                    next_submission_seq: 0,
                    current_run: None,
                    submissions: BTreeMap::new(),
                    prompt_index: BTreeMap::new(),
                },
            );
        }
        let entry = state
            .sessions
            .get_mut(session_id.as_str())
            .ok_or(AgentError::InstanceFaulted)?;
        let merged = admit_options(&entry.options, options)?;
        entry.options = merged;
        let instance_id = entry.identity.agent_instance_id.clone();
        entry.next_submission_seq = entry
            .next_submission_seq
            .checked_add(1)
            .ok_or(AgentError::InstanceFaulted)?;
        let submission_id = SubmissionId::new(format!(
            "{}-s{}",
            instance_id.as_str(),
            entry.next_submission_seq
        ));
        let admission_current = entry.current_run.clone();
        let (kernel_run, turn_id, disposition) = match &receipt.disposition {
            HostPromptDisposition::Started(handle) => (
                Some(handle.run_id.clone()),
                handle.turn_id.clone(),
                RunDisposition::Started {
                    run_id: V2RunId::new(handle.run_id.as_str().to_owned()),
                },
            ),
            HostPromptDisposition::Steered(accepted) => match &accepted.resulting_run {
                Some(handle) => (
                    Some(handle.run_id.clone()),
                    handle.turn_id.clone(),
                    RunDisposition::Started {
                        run_id: V2RunId::new(handle.run_id.as_str().to_owned()),
                    },
                ),
                None => {
                    let queued = entry
                        .submissions
                        .values()
                        .filter(|submission| submission.kernel_run.is_none())
                        .count();
                    let position = queued.checked_add(1).ok_or(AgentError::InstanceFaulted)?;
                    (
                        None,
                        accepted.turn_id.clone(),
                        RunDisposition::Queued { position },
                    )
                }
            },
        };
        let public_receipt = RunAgentReceipt {
            submission_id: submission_id.clone(),
            instance_id,
            disposition,
        };
        if let Some(run) = &kernel_run {
            entry.current_run = Some(run.clone());
            entry.visibility = VisibilityStatus::Busy;
            entry.loop_status = LoopStatus::Running;
            entry.agent_status = AgentStatus::Running;
            state
                .run_index
                .insert(run.as_str().to_owned(), session_id.as_str().to_owned());
        }
        entry
            .prompt_index
            .insert(prompt_key.to_owned(), submission_id.as_str().to_owned());
        entry.submissions.insert(
            submission_id.as_str().to_owned(),
            SubmissionEntry {
                receipt: public_receipt.clone(),
                prompt_key: prompt_key.to_owned(),
                fingerprint: fingerprint.to_owned(),
                turn_id,
                kernel_run,
                admission_current,
                abort_requested: false,
                report: None,
            },
        );
        Ok(public_receipt)
    }

    /// 为排队提交定位后继 Run：IdentityMap 优先，恢复扫描兜底（有界分页）。
    async fn resolve_queued_run(
        &self,
        session_id: &SessionId,
        submission_id: &SubmissionId,
    ) -> Result<Option<RunId>, AgentError> {
        let info = {
            let state = self.lock()?;
            let Some(entry) = state.sessions.get(session_id.as_str()) else {
                return Err(AgentError::NotFound);
            };
            let Some(submission) = entry.submissions.get(submission_id.as_str()) else {
                return Err(AgentError::UnknownId);
            };
            if let Some(run) = &submission.kernel_run {
                return Ok(Some(run.clone()));
            }
            (
                submission.turn_id.clone(),
                submission.admission_current.clone(),
                submission.prompt_key.clone(),
            )
        };
        let (turn_id, admission_current, prompt_key) = info;
        if let Some(run) = self
            .adapter
            .identity()
            .run_for_prompt(session_id, &prompt_key)
            .map_err(map_host_error)?
        {
            let mut state = self.lock()?;
            bind_successor(
                &self.adapter,
                &mut state,
                session_id,
                submission_id.as_str(),
                &run,
            )?;
            return Ok(Some(run));
        }
        // 恢复扫描：同 Turn、非受理时当前 Run、尚未绑定的候选（按接纳修订排序）。
        let mut candidates: Vec<(u64, RunId)> = Vec::new();
        let mut after = None;
        for _ in 0..SCAN_MAX_PAGES {
            let batch = self
                .adapter
                .factory_service()
                .api
                .recover(RecoveryScanRequest {
                    after: after.clone(),
                    limit: SCAN_PAGE_LIMIT,
                })
                .await
                .map_err(map_kernel_error)?;
            for handle in &batch.runs {
                if handle.turn_id == turn_id && Some(&handle.run_id) != admission_current.as_ref() {
                    candidates.push((handle.accepted_revision, handle.run_id.clone()));
                }
            }
            match batch.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        candidates.sort();
        let bound: Vec<String> = {
            let state = self.lock()?;
            state
                .sessions
                .get(session_id.as_str())
                .map(|entry| {
                    entry
                        .submissions
                        .values()
                        .filter_map(|submission| {
                            submission
                                .kernel_run
                                .as_ref()
                                .map(|run| run.as_str().to_owned())
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        for (_, run) in candidates {
            if bound.iter().any(|existing| existing == run.as_str()) {
                continue;
            }
            let mut state = self.lock()?;
            bind_successor(
                &self.adapter,
                &mut state,
                session_id,
                submission_id.as_str(),
                &run,
            )?;
            return Ok(Some(run));
        }
        Ok(None)
    }

    /// 从已提交事实构造终态报告（回复复用 PR-7 committed_reply 投影）。
    async fn build_report(
        &self,
        submission: &SubmissionEntry,
        run_id: &RunId,
        terminal: RunTerminal,
    ) -> Result<SubmissionReport, AgentError> {
        let (outcome, stop_reason) = outcome_for_terminal(terminal);
        let reply = if terminal == RunTerminal::Completed {
            self.adapter
                .committed_reply(&submission.turn_id, run_id)
                .await
                .map_err(map_host_error)?
        } else {
            None
        };
        // 终态报告要读回已提交事实；只读接缝缺席时报告无法组装，公开契约把它折叠成
        // 会话不可用，这里留下是哪一次提交。
        let store = self.adapter.store_service().ok_or_else(|| {
            tracing::warn!(
                turn_id = submission.turn_id.as_str(),
                submission_id = submission.receipt.submission_id.as_str(),
                reason = "run_store_read_seam_missing",
                "session_unavailable"
            );
            AgentError::SessionUnavailable
        })?;
        let page = store
            .api
            .history(agent_runtime_contracts::agent_kernel::HistoryQuery {
                turn_id: submission.turn_id.clone(),
                run_id: Some(run_id.clone()),
                after_commit_seq: None,
                limit: 1_000,
            })
            .await
            .map_err(map_kernel_error)?;
        let mut model_requests: u32 = 0;
        let mut tool_calls: u32 = 0;
        let mut prompt_tokens: u64 = 0;
        let mut completion_tokens: u64 = 0;
        for envelope in &page.facts {
            match &envelope.fact {
                DurableFact::ModelResponseCommitted { usage, .. } => {
                    model_requests = model_requests
                        .checked_add(1)
                        .ok_or(AgentError::InstanceFaulted)?;
                    prompt_tokens = prompt_tokens
                        .checked_add(usage.input_tokens)
                        .ok_or(AgentError::InstanceFaulted)?;
                    completion_tokens = completion_tokens
                        .checked_add(usage.output_tokens)
                        .ok_or(AgentError::InstanceFaulted)?;
                }
                DurableFact::ToolOutcomeCommitted { .. } => {
                    tool_calls = tool_calls
                        .checked_add(1)
                        .ok_or(AgentError::InstanceFaulted)?;
                }
                _ => {}
            }
        }
        let turn_count =
            usize::try_from(model_requests).map_err(|_| AgentError::InstanceFaulted)?;
        let errors = if terminal == RunTerminal::Failed {
            vec![LoopError {
                turn_id: None,
                phase: ErrorPhase::LoopEnd,
                reason: LoopErrorReason::HandlerFailed,
                message: "kernel run terminated failed".to_owned(),
                retryable: false,
            }]
        } else {
            Vec::new()
        };
        Ok(SubmissionReport {
            submission_id: submission.receipt.submission_id.clone(),
            run_id: Some(V2RunId::new(run_id.as_str().to_owned())),
            outcome: SubmissionOutcome::Executed(RunReport {
                run_id: V2RunId::new(run_id.as_str().to_owned()),
                outcome,
                reply,
                stop_reason,
                turn_count,
                usage: UsageSummary {
                    model_requests,
                    prompt_tokens,
                    completion_tokens,
                    tool_calls,
                },
                // facade 不写会话消息：公开消息投影由内核发布链路负责（待裁决）。
                first_message_id: None,
                safe_exit: terminal == RunTerminal::Completed,
                errors,
            }),
            abort_requested: submission.abort_requested,
            errors: Vec::new(),
        })
    }

    /// 终态后刷新会话投影（调用方已持有锁）。
    fn settle_visibility_locked(
        state: &mut FacadeState,
        session_id: &SessionId,
        run_id: &RunId,
        terminal: RunTerminal,
    ) {
        if let Some(entry) = state.sessions.get_mut(session_id.as_str())
            && entry.current_run.as_ref() == Some(run_id)
        {
            entry.visibility = visibility_for_state(RunState::Terminated(terminal));
            entry.loop_status = loop_status_for_state(RunState::Terminated(terminal));
            entry.agent_status = AgentStatus::Idle;
        }
    }

    /// 收束一个内核 Run 到稳定形态：abort 时经内核 cancel（停泊 Run 再经 resume
    /// 让驱动按持久 CancelRequested 收束）；不发起新执行、不改写 Unknown 事实。
    async fn converge_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        abort: bool,
        deadline: Instant,
    ) -> Result<(), AgentError> {
        let snapshot = match self.adapter.snapshot(run_id.clone()).await {
            Ok(snapshot) => snapshot,
            Err(error) if matches!(error, HostAdapterError::Kernel(ref kernel) if kernel.code == KernelErrorCode::RunNotFound) =>
            {
                return Ok(());
            }
            Err(error) => return Err(map_host_error(error)),
        };
        if matches!(snapshot.state, RunState::Terminated(_)) {
            return Ok(());
        }
        if abort {
            self.adapter
                .abort(session_id)
                .await
                .map_err(map_host_error)?;
            if matches!(
                snapshot.state,
                RunState::WaitingExternal | RunState::Suspended
            ) {
                self.adapter
                    .resume_run(run_id.clone())
                    .await
                    .map_err(map_host_error)?;
            }
        }
        loop {
            let snapshot = self
                .adapter
                .snapshot(run_id.clone())
                .await
                .map_err(map_host_error)?;
            match snapshot.state {
                RunState::Terminated(_) => return Ok(()),
                RunState::WaitingExternal | RunState::Suspended if abort => {
                    // 停泊取消收束：resume 换 fence 后驱动按持久取消请求结算。
                    self.adapter
                        .resume_run(run_id.clone())
                        .await
                        .map_err(map_host_error)?;
                }
                RunState::Reconciling | RunState::Suspended if !abort => {
                    // 平滑排水：跨门未知停泊无活动 worker，事实保留待对账。
                    return Ok(());
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(AgentError::CleanupTimeout);
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// 结算全部未报告提交、归档终态并清空注册表（调用方已持有锁）。
    fn settle_all_locked(state: &mut FacadeState) {
        for (session, entry) in &state.sessions {
            for submission in entry.submissions.values() {
                let report = submission
                    .report
                    .clone()
                    .unwrap_or_else(|| SubmissionReport {
                        submission_id: submission.receipt.submission_id.clone(),
                        run_id: submission
                            .kernel_run
                            .as_ref()
                            .map(|run| V2RunId::new(run.as_str().to_owned())),
                        outcome: SubmissionOutcome::NotProcessed(NotProcessedReason::Closing),
                        abort_requested: submission.abort_requested,
                        errors: Vec::new(),
                    });
                state
                    .settled
                    .entry(session.clone())
                    .or_default()
                    .insert(submission.receipt.submission_id.as_str().to_owned(), report);
            }
        }
        state.sessions.clear();
        state.run_index.clear();
        state.lifecycle = RuntimeLifecycle::Closed;
    }
}

impl AgentRuntimeApi for KernelAgentRuntimeFacade {
    fn run_agent<'a>(
        &'a self,
        request: RunAgentRequest,
    ) -> BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(async move {
            let mut request = normalize_request(request)?;
            let session_id = request.session_id.clone();
            // 实例身份准入先于内核接纳（v2 同序：admit 在 accept_input 之前）：
            // 已登记实例按协同 admission 守护身份、按 v2 规则合并运行期旋钮，
            // 合并结果是本次提交的生效选项，进入绑定与指纹。
            {
                let mut state = self.lock()?;
                if state.lifecycle != RuntimeLifecycle::Open {
                    return Err(AgentError::RuntimeClosed);
                }
                if let Some(entry) = state.sessions.get_mut(session_id.as_str()) {
                    let merged = admit_options(&entry.options, &request.agent_options)?;
                    entry.options = merged.clone();
                    request.agent_options = merged;
                }
            }
            let prompt_key = prompt_key_for(&request, None);
            let fingerprint = prompt_fingerprint(&request).map_err(map_host_error)?;
            {
                let state = self.lock()?;
                if state.lifecycle != RuntimeLifecycle::Open {
                    return Err(AgentError::RuntimeClosed);
                }
                // 幂等重放：同一逻辑输入返回原回执，不重复进入内核。
                if let Some(entry) = state.sessions.get(session_id.as_str())
                    && let Some(submission_id) = entry.prompt_index.get(&prompt_key)
                    && let Some(submission) = entry.submissions.get(submission_id)
                {
                    if submission.fingerprint == fingerprint {
                        return Ok(submission.receipt.clone());
                    }
                    return Err(AgentError::AgentOptionsConflict);
                }
            }
            let options = request.agent_options.clone();
            let prepared_identity = {
                let mut state = self.lock()?;
                if !state.sessions.contains_key(session_id.as_str()) {
                    let generation = state
                        .generations
                        .entry(session_id.as_str().to_owned())
                        .or_insert(0);
                    *generation = generation
                        .checked_add(1)
                        .ok_or(AgentError::InstanceFaulted)?;
                    let generation = *generation;
                    let instance_id =
                        AgentInstanceId::new(format!("{}-i{generation}", self.runtime_id.as_str()));
                    // 先算继承位置，再借用可变引用写注册表：两次借用不能同时存在。
                    let lineage = lineage_for(&state.sessions, &options);
                    state.sessions.insert(
                        session_id.as_str().to_owned(),
                        SessionEntry {
                            identity: identity_for_instance(
                                self.runtime_id.clone(),
                                instance_id,
                                &session_id,
                                lineage,
                                &options,
                            ),
                            generation,
                            options: options.clone(),
                            visibility: VisibilityStatus::Idle,
                            loop_status: LoopStatus::Idle,
                            agent_status: AgentStatus::Idle,
                            next_submission_seq: 0,
                            current_run: None,
                            submissions: BTreeMap::new(),
                            prompt_index: BTreeMap::new(),
                        },
                    );
                }
                let entry = state
                    .sessions
                    .get(session_id.as_str())
                    .ok_or(AgentError::InstanceFaulted)?;
                (entry.identity.clone(), entry.generation)
            };
            self.adapter
                .prepare_loop_context(
                    prepared_identity.0,
                    prepared_identity.1,
                    options.clone(),
                    self.interactive,
                )
                .map_err(map_host_error)?;
            let receipt = self
                .adapter
                .prompt(request, None)
                .await
                .map_err(map_host_error)?;
            let mut state = self.lock()?;
            if state.lifecycle != RuntimeLifecycle::Open {
                return Err(AgentError::RuntimeClosed);
            }
            self.admit_locked(
                &mut state,
                &session_id,
                &prompt_key,
                &fingerprint,
                &receipt,
                &options,
            )
        })
    }

    fn wait_submission<'a>(
        &'a self,
        session_id: &'a SessionId,
        submission_id: &'a SubmissionId,
    ) -> BoxFuture<'a, Result<SubmissionReport, AgentError>> {
        Box::pin(async move {
            loop {
                let info = {
                    let state = self.lock()?;
                    let Some(entry) = state.sessions.get(session_id.as_str()) else {
                        // shutdown 已清空实例目录：从结算归档领取终态。
                        if let Some(report) = state
                            .settled
                            .get(session_id.as_str())
                            .and_then(|reports| reports.get(submission_id.as_str()))
                        {
                            return Ok(report.clone());
                        }
                        return Err(AgentError::NotFound);
                    };
                    let Some(submission) = entry.submissions.get(submission_id.as_str()) else {
                        return Err(AgentError::UnknownId);
                    };
                    if let Some(report) = &submission.report {
                        return Ok(report.clone());
                    }
                    if state.lifecycle == RuntimeLifecycle::Closed {
                        return Ok(SubmissionReport {
                            submission_id: submission_id.clone(),
                            run_id: submission
                                .kernel_run
                                .as_ref()
                                .map(|run| V2RunId::new(run.as_str().to_owned())),
                            outcome: SubmissionOutcome::NotProcessed(NotProcessedReason::Closing),
                            abort_requested: submission.abort_requested,
                            errors: Vec::new(),
                        });
                    }
                    submission.clone()
                };
                let run_id = match info.kernel_run.clone() {
                    Some(run) => run,
                    None => {
                        // 排队转向：等待内核接纳后继 Run（watcher 或恢复扫描绑定）。
                        match self.resolve_queued_run(session_id, submission_id).await? {
                            Some(run) => run,
                            None => {
                                tokio::time::sleep(POLL_INTERVAL).await;
                                continue;
                            }
                        }
                    }
                };
                let snapshot = self
                    .adapter
                    .snapshot(run_id.clone())
                    .await
                    .map_err(map_host_error)?;
                if let RunState::Terminated(terminal) = snapshot.state {
                    let report = self.build_report(&info, &run_id, terminal).await?;
                    let mut state = self.lock()?;
                    if let Some(entry) = state.sessions.get_mut(session_id.as_str())
                        && let Some(submission) = entry.submissions.get_mut(submission_id.as_str())
                    {
                        submission.report = Some(report.clone());
                    }
                    Self::settle_visibility_locked(&mut state, session_id, &run_id, terminal);
                    return Ok(report);
                }
                // 停泊 Run 已受理取消：经 resume 让内核驱动按持久 CancelRequested
                // 收束（含停泊取消修复）；适配层不伪造 Cancelled。
                if matches!(
                    snapshot.state,
                    RunState::WaitingExternal | RunState::Suspended
                ) && info.abort_requested
                {
                    self.adapter
                        .resume_run(run_id.clone())
                        .await
                        .map_err(map_host_error)?;
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        })
    }

    fn status(&self, session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        let state = self.lock()?;
        state
            .sessions
            .get(session_id.as_str())
            .map(|entry| entry.snapshot(self.interactive))
            .ok_or(AgentError::NotFound)
    }

    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        let state = self.lock()?;
        Ok(state
            .sessions
            .values()
            .map(|entry| entry.snapshot(self.interactive))
            .collect())
    }

    fn abort<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(async move {
            let receipt = self
                .adapter
                .abort(session_id)
                .await
                .map_err(map_host_error)?;
            let mut state = self.lock()?;
            let Some(entry) = state.sessions.get_mut(session_id.as_str()) else {
                return Err(AgentError::NotFound);
            };
            let instance_id = entry.identity.agent_instance_id.clone();
            let run_id = receipt
                .run_id
                .as_ref()
                .map(|run| V2RunId::new(run.as_str().to_owned()));
            if !receipt.accepted {
                return Ok(AbortReceipt {
                    instance_id,
                    run_id,
                    disposition: AbortDisposition::NotRunning,
                });
            }
            let mut already = false;
            for submission in entry.submissions.values_mut() {
                if submission.kernel_run.as_ref() == receipt.run_id.as_ref() {
                    if submission.abort_requested {
                        already = true;
                    }
                    submission.abort_requested = true;
                }
            }
            entry.loop_status = LoopStatus::Interrupting;
            Ok(AbortReceipt {
                instance_id,
                run_id,
                disposition: if already {
                    AbortDisposition::AlreadyInterrupting
                } else {
                    AbortDisposition::Accepted
                },
            })
        })
    }

    fn dispose<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            let current = {
                let mut state = self.lock()?;
                let Some(entry) = state.sessions.get_mut(session_id.as_str()) else {
                    return Err(AgentError::NotFound);
                };
                entry.agent_status = AgentStatus::Disposing;
                entry.current_run.clone()
            };
            if let Some(run_id) = current {
                let deadline = Instant::now() + self.drain_timeout;
                self.converge_run(session_id, &run_id, true, deadline)
                    .await?;
                // 内核 close：移除控制块，不删除耐久事实。已终态/已移除按幂等处理。
                let snapshot = self.adapter.snapshot(run_id.clone()).await;
                if let Ok(snapshot) = snapshot {
                    let operation_id =
                        control_operation_id("close", &snapshot.handle.turn_id, run_id.as_str())
                            .map_err(map_host_error)?;
                    let closed = self
                        .adapter
                        .runtime_service()
                        .api
                        .close(CloseRunRequest {
                            run_id: run_id.clone(),
                            operation_id,
                        })
                        .await;
                    if let Err(error) = closed
                        && error.code != KernelErrorCode::RunNotFound
                    {
                        return Err(map_kernel_error(error));
                    }
                }
            }
            let mut state = self.lock()?;
            if let Some(entry) = state.sessions.remove(session_id.as_str()) {
                for submission in entry.submissions.values() {
                    if let Some(run) = &submission.kernel_run {
                        state.run_index.remove(run.as_str());
                    }
                }
            }
            Ok(())
        })
    }

    fn shutdown<'a>(&'a self, mode: ShutdownMode) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            let targets: Vec<(SessionId, Option<RunId>)> = {
                let mut state = self.lock()?;
                if state.lifecycle == RuntimeLifecycle::Closed {
                    return Ok(());
                }
                state.lifecycle = RuntimeLifecycle::Closing;
                state
                    .sessions
                    .values()
                    .map(|entry| (entry.identity.session_id.clone(), entry.current_run.clone()))
                    .collect()
            };
            let deadline = Instant::now() + self.drain_timeout;
            let abort = matches!(mode, ShutdownMode::AbortActive);
            for (session_id, current) in &targets {
                if let Some(run_id) = current {
                    // 收束失败不阻断其余实例：登记缺口后继续（最终按 Closing 结算）。
                    let _ = self.converge_run(session_id, run_id, abort, deadline).await;
                    if abort {
                        let mut state = self.lock()?;
                        if let Some(entry) = state.sessions.get_mut(session_id.as_str()) {
                            for submission in entry.submissions.values_mut() {
                                if submission.kernel_run.as_ref() == Some(run_id) {
                                    submission.abort_requested = true;
                                }
                            }
                        }
                    }
                }
                // 排队转向的后继：AbortActive 同样取消收束；Graceful 等待自然终态。
                loop {
                    let queued: Vec<SubmissionId> = {
                        let state = self.lock()?;
                        state
                            .sessions
                            .get(session_id.as_str())
                            .map(|entry| {
                                entry
                                    .submissions
                                    .values()
                                    .filter(|submission| {
                                        submission.kernel_run.is_none()
                                            && submission.report.is_none()
                                    })
                                    .map(|submission| submission.receipt.submission_id.clone())
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    if queued.is_empty() {
                        break;
                    }
                    let mut progressed = false;
                    for submission_id in queued {
                        if Instant::now() >= deadline {
                            break;
                        }
                        if let Ok(Some(run_id)) =
                            self.resolve_queued_run(session_id, &submission_id).await
                        {
                            progressed = true;
                            let _ = self
                                .converge_run(session_id, &run_id, abort, deadline)
                                .await;
                        }
                    }
                    if !progressed || Instant::now() >= deadline {
                        break;
                    }
                }
            }
            // 已终态 Run 的提交构造真实报告；其余按 Closing 结算（Unknown 事实不改写）。
            let pending: Vec<(SessionId, SubmissionId, RunId)> = {
                let state = self.lock()?;
                let mut pending = Vec::new();
                for entry in state.sessions.values() {
                    for submission in entry.submissions.values() {
                        if submission.report.is_none()
                            && let Some(run) = &submission.kernel_run
                        {
                            pending.push((
                                entry.identity.session_id.clone(),
                                submission.receipt.submission_id.clone(),
                                run.clone(),
                            ));
                        }
                    }
                }
                pending
            };
            let mut settled: Vec<(SessionId, SubmissionId, RunId, RunTerminal)> = Vec::new();
            for (session_id, submission_id, run_id) in pending {
                if let Ok(snapshot) = self.adapter.snapshot(run_id.clone()).await
                    && let RunState::Terminated(terminal) = snapshot.state
                {
                    settled.push((session_id, submission_id, run_id, terminal));
                }
            }
            for (session_id, submission_id, run_id, terminal) in settled {
                let info = {
                    let state = self.lock()?;
                    state
                        .sessions
                        .get(session_id.as_str())
                        .and_then(|entry| entry.submissions.get(submission_id.as_str()))
                        .cloned()
                };
                if let Some(info) = info
                    && let Ok(report) = self.build_report(&info, &run_id, terminal).await
                {
                    let mut state = self.lock()?;
                    if let Some(entry) = state.sessions.get_mut(session_id.as_str())
                        && let Some(submission) = entry.submissions.get_mut(submission_id.as_str())
                    {
                        submission.report = Some(report);
                    }
                    Self::settle_visibility_locked(&mut state, &session_id, &run_id, terminal);
                }
            }
            let mut state = self.lock()?;
            Self::settle_all_locked(&mut state);
            Ok(())
        })
    }

    fn lifecycle(&self) -> RuntimeLifecycle {
        self.lock()
            .map(|state| state.lifecycle)
            .unwrap_or(RuntimeLifecycle::Closed)
    }
}

/// 把排队转向的后继 Run 绑定到登记簿与 IdentityMap（观察到 resulting_run 时
/// 补登记，PR-7 宿主适配注释的宿主侧职责）。调用方已持有注册表锁；身份登记是
/// 同步锁，不跨 await。
fn bind_successor(
    adapter: &KernelHostAdapter,
    state: &mut FacadeState,
    session_id: &SessionId,
    submission_id: &str,
    run_id: &RunId,
) -> Result<(), AgentError> {
    let Some(entry) = state.sessions.get_mut(session_id.as_str()) else {
        return Ok(());
    };
    let Some(submission) = entry.submissions.get_mut(submission_id) else {
        return Ok(());
    };
    if submission.kernel_run.is_some() {
        return Ok(());
    }
    let operation_id = control_operation_id("steer", &submission.turn_id, &submission.prompt_key)
        .map_err(map_host_error)?;
    adapter
        .identity()
        .register_prompt(
            session_id,
            &submission.prompt_key,
            &submission.fingerprint,
            &submission.turn_id,
            run_id,
            &operation_id,
        )
        .map_err(map_host_error)?;
    submission.kernel_run = Some(run_id.clone());
    entry.current_run = Some(run_id.clone());
    entry.visibility = VisibilityStatus::Busy;
    entry.loop_status = LoopStatus::Running;
    entry.agent_status = AgentStatus::Running;
    state
        .run_index
        .insert(run_id.as_str().to_owned(), session_id.as_str().to_owned());
    Ok(())
}

/// 内核信号 watcher：把 Snapshot/Terminal 投影刷新到注册表，并补登记排队转向的
/// 后继 Run。只读投影＋身份登记，不驱动执行。
async fn watch_signals(
    adapter: Arc<KernelHostAdapter>,
    state: Arc<Mutex<FacadeState>>,
    cancel: CancellationToken,
) {
    let runtime_service = adapter.runtime_service();
    let mut stream = runtime_service
        .api
        .subscribe(RunSubscription { run_id: None });
    loop {
        let signal = tokio::select! {
            _ = cancel.cancelled() => break,
            item = stream.next() => item,
        };
        let Some(Ok(signal)) = signal else {
            // 订阅结束或错误：不是终态证据，停止刷新（控制调用仍会刷新投影）。
            break;
        };
        let snapshot = match signal {
            RuntimeSignal::Snapshot(snapshot) | RuntimeSignal::Terminal(snapshot) => snapshot,
            RuntimeSignal::Delta(_) => continue,
        };
        let run_id = snapshot.handle.run_id.clone();
        let turn_id = snapshot.handle.turn_id.clone();
        let Ok(mut guard) = state.lock() else {
            break;
        };
        if let Some(session) = guard.run_index.get(run_id.as_str()).cloned() {
            if let Some(entry) = guard.sessions.get_mut(&session) {
                entry.visibility = visibility_for_state(snapshot.state);
                entry.loop_status = loop_status_for_state(snapshot.state);
                if matches!(snapshot.state, RunState::Terminated(_))
                    && entry.current_run.as_ref() == Some(&run_id)
                {
                    entry.agent_status = AgentStatus::Idle;
                }
            }
            continue;
        }
        // 未绑定的排队转向：按 Turn 归属补登记后继 Run。
        let queued = guard.sessions.iter().find_map(|(session, entry)| {
            entry
                .submissions
                .values()
                .find(|submission| submission.kernel_run.is_none() && submission.turn_id == turn_id)
                .map(|submission| {
                    (
                        session.clone(),
                        submission.receipt.submission_id.as_str().to_owned(),
                    )
                })
        });
        if let Some((session, submission_id)) = queued {
            let session_id = SessionId::new(session.clone());
            if bind_successor(&adapter, &mut guard, &session_id, &submission_id, &run_id).is_ok()
                && let Some(entry) = guard.sessions.get_mut(&session)
            {
                entry.visibility = visibility_for_state(snapshot.state);
                entry.loop_status = loop_status_for_state(snapshot.state);
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/service/agent_kernel/runtime_facade/tests.rs"]
mod tests;
