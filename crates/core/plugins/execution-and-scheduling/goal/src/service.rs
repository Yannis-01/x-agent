//! goal 的业务接口：校验、状态迁移、用量核算、写入会话元数据。
//!
//! `/goal` 命令、HTTP 接口和两个模型工具都调用这里的接口，所以几条入口的行为一致（设计 9.1 节）。
//! 每次目标成功写入元数据之后，业务接口通过 [`GoalService::set_notifier`] 登记的通知发布目标更新
//! 事件；需要启动运行的操作调用 [`GoalService::submit`] 向 Runtime 提交第一条输入。
//!
//! 发布到服务总线上的名字是 `codeagent.execution.goal`（见 [`SERVICE_NAME`]）。业务接口本身不在
//! 服务总线上，由插件的装配方发布一个薄包装 [`GoalServiceHandle`]。
//!
//! # 内存里保留什么
//!
//! 目标只保存在会话元数据里：那是目标的唯一一份记录。业务接口在内存里只保留每个会话的辅助
//! 状态（设计 5.5.3 节），都不持久化，插件重新挂载后清空：
//!
//! - 本进程是否激活过这个目标，用于重启后的保护；
//! - 上一次写入元数据以来新增的用量：写入按阈值节流，没有写入的部分留在内存里；
//! - 已用时长计算到哪一刻，以及目标处于暂停的起始时刻；
//! - 连续空转的轮数；
//! - 当前这次 Run 已经按 Turn 累加的 token 数，Run 结算时用它校正用量；
//! - 这次 Run 里模型请求暂停时给出的理由，Run 结算时用它决定是否验证这次暂停；
//! - 这次 Run 里模型成功声明完成时留下的版本记录，Run 结算时用它区分“本轮声明完成”和历史
//!   上已经完成的目标。
//!
//! 这些记录属于会话里的当前这个目标。会话里新建或替换目标时，除了“本进程是否激活过”和
//! “属于当前这次 Run 的记录”（已经累加的 token 数、模型请求暂停的理由、模型声明完成的版本
//! 记录）之外，其余记录都会重置（见 [`SessionState::restart`]）。
//!
//! 读到的目标是元数据里的目标加上还没有写入的那部分用量：用量是核算后的值，状态和其余字段
//! 始终来自元数据。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId, AgentOptions, Prompt, RunAgentRequest,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::SessionId;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt, Message};

use crate::goal::accounting::{BudgetCheck, USAGE_WRITE_THRESHOLD, check_budget};
use crate::goal::clock::{self, Clock};
use crate::goal::prompt::continuation_prompt;
use crate::goal::state::{Goal, GoalAction, GoalStatus, GoalTransition, Rejection, transition};
use crate::goal::store::{GoalStore, PendingReplacement, StoreError, same_policy};
use crate::goal::wire::checkpoint_policy_from_objective;

/// goal 的业务接口发布到服务总线上时使用的服务名。
pub const SERVICE_NAME: &str = "codeagent.execution.goal";

/// 发布到服务总线上的 goal 业务接口。
///
/// [`GoalService`] 可以在测试里用假件构造；插件发布的是这个薄包装。使用方通过
/// `context.get::<GoalServiceHandle>()` 取得它，再调用其中的业务接口。
pub struct GoalServiceHandle(pub Arc<GoalService>);

impl std::ops::Deref for GoalServiceHandle {
    type Target = GoalService;

    fn deref(&self) -> &GoalService {
        &self.0
    }
}

impl cordis_plugin_sdk::Service for GoalServiceHandle {
    const NAME: &'static str = SERVICE_NAME;
}

/// 一次写入目标之后，连续空转的轮数是否从头开始计。
///
/// 设计 7.5.2 节规定连续空转只在三种时机清零：评估通过，用户恢复目标，目标被替换或修改。
/// 这个枚举让每条写入入口说明自己属于哪一种，而不是按目标前后两个状态推断：同样是从暂停
/// 回到进行中，用户恢复目标要清零，暂停验证驳回模型的暂停请求则不清零；评估未通过让目标
/// 从已声明完成回到进行中，也不清零，否则“每轮都声明完成、每轮都被拒绝、每轮都没有工具
/// 调用”时连续空转永远到不了上限。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IdleCount {
    /// 从头开始计。
    StartsAgain,
    /// 照旧累计。
    Continues,
}

/// 模型在这次 Run 里成功声明完成时留下的记录。
///
/// 只记录写入成功后的目标标识和版本号：失败的 `update_goal(complete)` 调用不能让 Run 结算时
/// 进入评估，否则会把“模型尝试声明”误当成“目标正在等待评估”。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionDeclaration {
    /// 声明完成时写入成功的目标标识。
    pub goal_id: String,
    /// 声明完成时写入成功的目标版本号。
    ///
    /// Run 结算前的用量校正可能再写一次目标，让版本号继续增加。核对时允许当前版本不小于
    /// 这个值，而不是要求严格相等。
    pub revision: u64,
}

/// goal 的业务接口。
pub struct GoalService {
    store: GoalStore,
    clock: Arc<dyn Clock>,
    /// 业务接口构造的时刻（毫秒）。目标在构造之前就已经存在时（例如进程重启后从元数据里读
    /// 出来的目标），这个会话第一次核算用量的时长从这里起算。
    started_at_ms: u64,
    /// Agent Runtime 的服务句柄。为空时不能提交输入（[`SubmitError::Unavailable`]）。
    runtime: Option<Arc<AgentRuntimeService>>,
    /// 会话消息服务。goal 的第一轮输入需要写入静音附件，为空时不能提交输入。
    session: Option<Arc<SessionService>>,
    /// 目标写入成功之后调用的通知，用来发布目标更新事件。为空时不发布。
    ///
    /// 通知收到会话标识和写入之后的目标；清除时目标为 `None`。会话标识不能从目标上取：清除时
    /// 没有目标对象。
    notifier: Mutex<Option<Arc<dyn Fn(&SessionId, Option<&Goal>) + Send + Sync>>>,
    /// 每个会话的进程内辅助状态。
    sessions: Mutex<HashMap<SessionId, SessionState>>,
}

/// 一个会话的进程内辅助状态。不持久化。
#[derive(Default)]
struct SessionState {
    /// 本进程是否激活过这个会话的目标。
    activated: bool,
    /// 上一次写入元数据以来新增的 token。
    unwritten_tokens: u64,
    /// 上一次写入元数据以来新增的已用时长（秒）。它与 token 走同一个写入节流。
    unwritten_seconds: u64,
    /// 已用时长已经计算到的时刻（毫秒）。为空表示这个会话在本进程里还没有核算过，也没有在
    /// 本进程里新建或替换过目标。
    accounted_at_ms: Option<u64>,
    /// 当前这次暂停的开始时刻（毫秒）。目标不在暂停中时为空。
    paused_since_ms: Option<u64>,
    /// 已经结束的暂停的总时长（毫秒），在下一次核算时从经过的时间里扣除。
    paused_ms: u64,
    /// 连续空转的轮数。
    idle_rounds: u32,
    /// 当前这次 Run 的标识，以及它的用量里已经记到会话当前目标上的 token 数。
    ///
    /// 这条记录属于会话里正在进行的这次 Run，不属于某一个目标：会话里新建或替换目标时保留
    /// （原因见 [`SessionState::restart`]）。
    run: Option<(RunId, u64)>,
    /// 这次 Run 里模型请求暂停时给出的理由。续推询问处理完之后清除（见
    /// [`GoalService::pause_requested_in_run`]）。
    ///
    /// 与 `run` 一样，它属于会话里正在进行的这次 Run，不属于某一个目标。
    pause_requested: Option<String>,
    /// 这次 Run 里模型成功声明完成时留下的版本记录，Run 结算时读取一次（见
    /// [`GoalService::completion_declared_in_run`]）。
    completion_declared: Option<CompletionDeclaration>,
}

impl SessionState {
    /// 自上一次核算以来、目标处于进行中的秒数，然后把计算起点推进到现在。
    ///
    /// 计算的起点是上一次核算的时刻。在本进程里还没有核算过时：目标是在本进程里新建或替换
    /// 的，从写入它的时刻起算（见 [`SessionState::restart`]）；目标在业务接口构造之前就已经
    /// 存在的，从构造的时刻起算。
    fn take_billable_seconds(&mut self, now_ms: u64, started_at_ms: u64) -> u64 {
        let since = self.accounted_at_ms.unwrap_or(started_at_ms);
        let elapsed_ms = now_ms.saturating_sub(since);
        // 扣除其中目标处于暂停的时间：已经结束的暂停，加上此刻正在进行的这一段。
        let mut paused_ms = self.paused_ms;
        if let Some(paused_since) = self.paused_since_ms {
            paused_ms = paused_ms.saturating_add(now_ms.saturating_sub(paused_since));
        }
        self.accounted_at_ms = Some(now_ms);
        self.paused_ms = 0;
        elapsed_ms.saturating_sub(paused_ms) / 1_000
    }

    /// 会话里换了一个新目标：把属于上一个目标的记录清掉。
    ///
    /// 清掉的是上一个目标尚未写入的用量、它的暂停计时和连续空转的轮数；已用时长改为从
    /// `now_ms`（新目标写入的时刻）起算。
    ///
    /// 两样记录保留，它们属于会话或会话里正在进行的这次 Run，而不是属于某一个目标：
    ///
    /// - “本进程激活过这个会话的目标”的标记。替换后的目标紧接着就开始新的 Run，不能因为重启后
    ///   的保护而停下。
    /// - 当前这次 Run 已经累加的 token 数。一次 Run 可能在替换之前就开始了，它的前半段用量记在
    ///   上一个目标上。Run 结算时用这个数防止把同一次 Run 的用量加两次（见
    ///   [`GoalService::run_tokens`]）：保留它，结算时才知道这次 Run 的用量已经全部记过，不会把
    ///   前半段的差额补到新目标上。
    /// - 这次 Run 里模型成功声明完成的版本记录。一次 Run 可能在替换之前就开始了，但替换之后
    ///   已经是另一个目标；旧目标的声明不能让新目标在结算时被评估。
    fn restart(&mut self, now_ms: u64) {
        self.unwritten_tokens = 0;
        self.unwritten_seconds = 0;
        self.accounted_at_ms = Some(now_ms);
        self.paused_since_ms = None;
        self.paused_ms = 0;
        self.idle_rounds = 0;
        self.completion_declared = None;
    }
}

/// 一次“提交目标”的结果。
#[derive(Clone, Debug, PartialEq)]
pub enum SetOutcome {
    /// 会话里没有目标，或者上一个目标已完成：创建了一个新目标。
    Created(Goal),
    /// 提交的目标文本与现有目标相同：更新了现有目标，没有新建。
    Updated(Goal),
    /// 用户确认了替换：旧目标被新目标替换。
    Replaced(Goal),
    /// 现有目标未完成，而提交的目标文本不同：已记下待替换的请求，等待用户确认。
    NeedsConfirmation {
        /// 当前的目标，没有被改动。
        current: Goal,
        /// 记下的替换内容。
        pending: PendingReplacement,
    },
}

/// 业务接口返回的错误。
#[derive(Clone, Debug, PartialEq)]
pub enum GoalError {
    /// 读写会话元数据失败。
    Store(StoreError),
    /// 操作对当前状态不成立，目标不变。
    Rejected(Rejection),
    /// 用户确认替换，但会话里没有待替换记录。
    NoPendingReplacement,
    /// 用户确认替换，但待替换记录与当前目标或确认的内容不一致。
    PendingMismatch,
    /// 目标已经写入成功，但向 Runtime 提交第一条输入失败。
    ///
    /// 这个错误与另外几个不同：目标已经保存，失败的只是启动运行（见 [`SubmitError`]）。
    Submit(SubmitError),
}

impl From<StoreError> for GoalError {
    fn from(error: StoreError) -> Self {
        GoalError::Store(error)
    }
}

/// 向 Runtime 提交输入失败的原因。
///
/// 目标本身已经写入成功；四种原因对用户意味着不同的事情，所以分开列出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitError {
    /// 没有 Agent Runtime 可以提交：这个装配里运行时不在位。
    Unavailable,
    /// goal 提交输入时使用的实例标识或父代理标识，与这个会话已有的代理实例不一致。
    ///
    /// Runtime 受理输入时，代理类型、模型、工具名单这些字段按“请求里带了就覆盖、没带就沿用”
    /// 合并进实例配置，不会因此拒绝输入。它只核对两项身份：实例标识必须与实例的相同；父代理
    /// 标识在请求声明了的时候，必须与实例的相同（`agent-runtime` 的 `merge_options`）。
    ///
    /// goal 提交输入时只填写实例标识（会话标识），所以这种不一致只会出现在会话已有的实例属于
    /// 另一个实例标识，或者它是一个子代理实例的时候。goal 无法改用别的身份提交，所以不重试。
    OptionsConflict,
    /// 目标写入成功之后、提交之前被清除（例如用户从另一个入口清除了它），没有可以提交的运行。
    ///
    /// 这时读写是成功的，只是目标已经不在了。它与 [`Rejection::NoGoal`] 不同：那个表示操作
    /// 开始之前就没有目标。
    Cleared,
    /// Runtime 因为其他原因没有受理这条输入，例如会话不存在、运行时正在关闭、排队已满。
    Runtime(AgentError),
    /// 会话消息服务不在位，goal 无法写入模型可见的上下文附件。
    ContextUnavailable,
    /// goal 上下文附件写入会话失败，运行没有启动。
    ContextWrite,
}

/// 提交输入的类别：目标的第一次运行（设计 9.2.2 节）。
///
/// `/goal` 命令和 HTTP 接口在目标写入成功之后，用这个类别调用 [`GoalService::submit`]。它与续推
/// 询问产生的续推输入（[`crate::goal::continuation::KIND_CONTINUATION`]）相区分：那个类别写在
/// 续推决定的 `meta` 上，这个只作为 `submit` 的参数。
pub const KIND_FIRST_TURN: &str = "first_turn";

/// 一次评估或暂停验证的结论写到了目标上，还是对目标不成立。
///
/// 写入后的目标直接放在变体里，与 [`SetOutcome`]、[`GoalTransition`] 的写法一致。目标对象本身
/// 较大，所以两个变体的大小相差较多；这里不装箱：它是按值返回一次就结束的结果，不存放在
/// 集合或长期存在的结构里。
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// 结论已经写入目标。带上写入后的目标，含还没有写入的用量。
    Written(Goal),
    /// 结论对读到的目标不成立，目标没有被改动。
    Unchanged,
}

/// 一次“提交目标”之后，要不要为它启动一次运行（设计 9.2.2 节）。
///
/// `/goal` 命令和 HTTP 接口在 `set` 返回之后都用它判断，两条入口的行为因此一致：
///
/// - 创建或替换了目标：启动。
/// - 更新了现有目标（重新提交文本相同的目标）：目标在这之前不是进行中，而这次提交之后回到了
///   进行中，那等于一次恢复，启动。目标一直在进行中（只改了预算），或者新预算仍然触顶（保持
///   `budget_limited`）时不启动。
/// - 需要用户确认替换：目标没有变化，不启动。
///
/// `was_active` 是这次提交**之前**目标是否在进行中，调用方在调用 `set` 之前记下它：目标在这期间
/// 可能被别的写入方改过，提交之后再读说明不了“这次提交是不是让目标回到了进行中”。
pub(crate) fn starts_run(outcome: &SetOutcome, was_active: bool) -> bool {
    match outcome {
        SetOutcome::Created(_) | SetOutcome::Replaced(_) => true,
        SetOutcome::Updated(goal) => !was_active && goal.status == GoalStatus::Active,
        SetOutcome::NeedsConfirmation { .. } => false,
    }
}

/// 可以经 [`GoalService::apply`] 写入目标的一个状态变化。
///
/// [`apply`](GoalService::apply) 只接收这个枚举，不接收 [`GoalAction`] 的全部操作。能交给它的
/// 只有“把现有目标从一个状态改成另一个状态”的操作：它们除了改状态之外不需要别的处理。
///
/// [`GoalAction`] 里其余的操作都不在这里，各有专门的入口，不能经 `apply` 完成：
///
/// - 创建、替换目标（[`GoalService::set`]）要填写会话标识和时间戳，处理待替换记录，并重置
///   这个会话的进程内状态；
/// - 清除目标（[`GoalService::clear`]）还要清掉进程内状态；
/// - 模型声明完成、请求暂停（[`GoalService::mark_model_update`]），以及评估类操作
///   （[`GoalService::record`]）带有理由和时间，并且写入之后要更新进程内的记录，由各自的入口
///   处理。
///
/// 这样一来，“把创建或清除目标的操作交给 `apply`”这样的代码无法通过类型检查，几条入口的
/// 行为也就不会出现不一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusAction {
    /// 用户暂停。
    Pause,
    /// 用户恢复。
    Resume,
    /// 用户中断。
    Interrupted,
    /// 这次 Run 失败或停止。
    RunFailedOrStopped,
    /// 预算用完。
    BudgetReached,
    /// 熔断：连续空转达到上限。
    CircuitBroken,
}

impl StatusAction {
    /// 与这个状态变化对应的状态迁移操作。
    pub(crate) fn action(self) -> GoalAction {
        match self {
            StatusAction::Pause => GoalAction::Pause,
            StatusAction::Resume => GoalAction::Resume,
            StatusAction::Interrupted => GoalAction::Interrupted,
            StatusAction::RunFailedOrStopped => GoalAction::RunFailedOrStopped,
            StatusAction::BudgetReached => GoalAction::BudgetReached,
            StatusAction::CircuitBroken => GoalAction::CircuitBroken,
        }
    }
}

impl GoalService {
    /// 用会话元数据服务构造，时钟取系统时钟。
    ///
    /// 这样构造的业务接口没有 Runtime：需要启动运行的操作保存目标之后返回
    /// [`GoalError::Submit`]（[`SubmitError::Unavailable`]）。运行时在位时用
    /// [`GoalService::with_runtime`] 注入它。
    pub fn new(meta: Arc<SessionMetaService>) -> Self {
        let clock = clock::system_clock();
        let started_at_ms = clock.now_ms();
        Self {
            store: GoalStore::new(meta),
            clock,
            started_at_ms,
            runtime: None,
            session: None,
            notifier: Mutex::new(None),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// 换一个时钟。测试用它注入可以推进的假时钟。
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.started_at_ms = clock.now_ms();
        self.clock = clock;
        self
    }

    /// 指定 Agent Runtime：[`GoalService::submit`] 向它提交输入。
    pub fn with_runtime(mut self, runtime: Arc<AgentRuntimeService>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// 指定会话消息服务：[`GoalService::submit`] 把 goal 上下文写成静音附件。
    pub fn with_session(mut self, session: Arc<SessionService>) -> Self {
        self.session = Some(session);
        self
    }

    /// 指定目标更新事件的通知。
    ///
    /// 每次目标成功写入元数据之后调用一次，参数是会话标识和写入之后的目标；清除成功之后同样
    /// 调用一次，目标为 `None`。写入失败时不调用，写入待替换记录也不调用：目标本身没有变化。
    ///
    /// 写入目标有三处入口，各处在写入成功之后调用它：[`GoalService::save`]（修改现有目标的全部
    /// 写入），以及创建和替换目标（它们写入的是一个全新的目标）。
    ///
    /// 通知在写入成功**之后**调用，所以它不会让一次已经成功的写入变成失败；它出错时忽略。
    pub fn set_notifier(&self, notifier: Arc<dyn Fn(&SessionId, Option<&Goal>) + Send + Sync>) {
        *self
            .notifier
            .lock()
            .expect("the goal service notifier lock is not poisoned") = Some(notifier);
    }

    /// 把写入之后的目标交给通知。
    fn notify(&self, session: &SessionId, goal: Option<&Goal>) {
        let notifier = self
            .notifier
            .lock()
            .expect("the goal service notifier lock is not poisoned")
            .clone();
        // 取出通知之后才调用它：通知可能反过来读写目标，不能让它拿着这把锁。
        if let Some(notifier) = notifier {
            notifier(session, goal);
        }
    }

    /// 向 Runtime 提交一条输入，开启这个目标的第一次运行（设计 9.2.2 节）。
    ///
    /// 四种操作在目标写入成功之后调用它：创建目标、确认替换、恢复目标，以及让预算触顶的目标
    /// 因新预算继续。提交之前先把会话标记为“本进程激活过这个目标”（设计 5.6.2 节）：之后的
    /// 续推询问据此允许插件生成的输入开启新的运行。
    ///
    /// 输入的正文是续推消息，与之后每一轮的续推消息由同一个函数生成（设计 4.3 节）。提交时关闭
    /// 插队开关：这条输入要开启一次新的运行，不能插进正在进行的运行。
    ///
    /// 实例配置里只有两项身份会被 Runtime 核对：实例标识，以及请求声明了的父代理标识。它们与
    /// 这个会话已有的实例不一致时，Runtime 返回配置冲突，goal 无法改用别的身份提交，所以不重试，
    /// 返回 [`SubmitError::OptionsConflict`]。代理类型、模型、工具名单由 Runtime 合并进实例配置，
    /// 不会引起冲突。目标本身已经保存，不受影响。
    ///
    /// 目标在写入之后、提交之前被清除时（例如用户从另一个入口清除了它），返回
    /// [`SubmitError::Cleared`]：这时没有可以提交的运行，读写本身是成功的。
    ///
    /// `kind` 是这次提交的类别，目前只有 `"first_turn"`，用来与续推询问产生的续推输入
    /// （[`crate::goal::continuation::KIND_CONTINUATION`]）相区分。它不随输入提交：输入的来源由
    /// Runtime 决定，第一条输入的来源是用户，只有之后由续推询问产生的运行才是系统来源。
    pub async fn submit(&self, session: &SessionId, kind: &str) -> Result<(), GoalError> {
        debug_assert!(!kind.is_empty(), "a submission names its kind");
        let Some(runtime) = &self.runtime else {
            return Err(GoalError::Submit(SubmitError::Unavailable));
        };
        let Some(message_service) = &self.session else {
            return Err(GoalError::Submit(SubmitError::ContextUnavailable));
        };
        // 目标刚刚写入成功，这里读不到它只可能是写入之后被清除了（例如用户从另一个入口清除
        // 了它）。读写本身没有失败，所以不返回存储错误，也不返回“没有目标”。
        let Some(goal) = self.load(session).await? else {
            return Err(GoalError::Submit(SubmitError::Cleared));
        };
        // 提交之前把会话标记为“本进程激活过这个目标”（设计 5.6.2 节）：之后的续推询问据此
        // 允许插件生成的输入开启新的运行。放在读取目标之后：读不到目标时没有提交，不标记。
        self.mark_activated(session);
        // 上一次评估的理由与续推消息取法相同：有理由时要求本轮补上它指出的缺口。
        let latest_reason = goal
            .latest_evaluation
            .as_ref()
            .map(|evaluation| evaluation.reason.as_str());
        let context = continuation_prompt(&goal, latest_reason);
        self.append_goal_context(message_service, session, &context)
            .await?;
        let mut request = RunAgentRequest::new(
            session.clone(),
            Prompt::text(goal.objective.clone()),
            AgentOptions::new(AgentId::new(session.to_string()), "main"),
        );
        request.steer = Some(false);
        request.is_mute = Some(true);
        // 回执这里不用：运行开始后的事件由 Runtime 发布，续推监听器接在它的事件上。
        runtime
            .api
            .run_agent(request)
            .await
            .map(|_receipt| ())
            .map_err(|error| match error {
                AgentError::AgentOptionsConflict => GoalError::Submit(SubmitError::OptionsConflict),
                other => GoalError::Submit(SubmitError::Runtime(other)),
            })
    }

    /// 把模型需要的 goal 上下文写成一条静音附件。
    ///
    /// 附件正文沿用续推模板：目标文本仍按不可信数据包装，用量与运行规则也保持不变。静音
    /// 标记让它不广播消息事件；用户看到的第一条输入仍是自己的目标原文。
    async fn append_goal_context(
        &self,
        message_service: &Arc<SessionService>,
        session: &SessionId,
        context: &str,
    ) -> Result<(), GoalError> {
        let attachment = AttachmentMessage::text(
            crate::goal::attachments::GOAL_CONTEXT,
            context,
        )
        .with_is_mute(true);
        message_service
            .api
            .append_message(session, Message::Attachment(attachment), None)
            .await
            .map(|_| ())
            .map_err(|_| GoalError::Submit(SubmitError::ContextWrite))
    }

    /// 当前时间（毫秒）。
    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// 取这个会话的进程内状态，在锁内读取或修改。
    fn with_state<R>(&self, session: &SessionId, read: impl FnOnce(&mut SessionState) -> R) -> R {
        let mut sessions = self
            .sessions
            .lock()
            .expect("the goal service state lock is not poisoned");
        read(sessions.entry(session.clone()).or_default())
    }

    /// 这个会话的进程内状态已经存在时，在锁内对它调用 `read`；不存在时返回 `None`。
    ///
    /// 与 [`Self::with_state`] 的区别：会话还没有记录时**不**新建记录。只用于“没有目标的会话
    /// 也会走到”的路径，例如 Turn 用量核算：每个有过 Turn 的会话都会经过它，其中大部分从未使用
    /// 过 goal，不能让它们都在进程内表里留下一条记录。
    fn with_existing_state<R>(
        &self,
        session: &SessionId,
        read: impl FnOnce(&mut SessionState) -> R,
    ) -> Option<R> {
        let mut sessions = self
            .sessions
            .lock()
            .expect("the goal service state lock is not poisoned");
        sessions.get_mut(session).map(read)
    }

    /// 会话里没有目标时，一次核算之后去掉“这次 Run 已经按 Turn 累加的 token 数”的记录。
    ///
    /// 这条记录属于会话里正在进行的这次 Run，不属于某一个目标。用量核算在没有目标的会话上调用
    /// 它（见 [`GoalService::add_usage`] 没有目标的分支）：这次 Run 的用量不属于任何目标，记录
    /// 留着只会让之后新建的目标误以为这次 Run 的用量已经记过。
    ///
    /// 会话在本进程里没有任何记录时什么也不做，也不新建记录。
    pub(crate) fn forget_run(&self, session: &SessionId) {
        self.with_existing_state(session, |state| {
            state.run = None;
            state.completion_declared = None;
        });
    }

    /// 读取会话的当前目标；没有目标时返回 `None`。
    ///
    /// 已用 token 和已用时长是核算后的值：元数据里的数，加上还没有写入的那部分。
    pub async fn get(&self, session: &SessionId) -> Result<Option<Goal>, GoalError> {
        let mut goal = self.load(session).await?;
        if let Some(goal) = goal.as_mut() {
            self.add_unwritten(session, goal);
        }
        Ok(goal)
    }

    /// 从元数据读出目标，并带上只在进程内保留的连续空转轮数。
    ///
    /// 这里不加上还没有写入的用量：要写入目标的调用方必须以元数据里的值为准，否则会把这部分
    /// 用量写两次。
    async fn load(&self, session: &SessionId) -> Result<Option<Goal>, GoalError> {
        let mut goal = self.store.load(session).await?;
        if let Some(goal) = goal.as_mut() {
            goal.idle_rounds = self.with_state(session, |state| state.idle_rounds);
        }
        Ok(goal)
    }

    /// 把还没有写入的用量加到读出的目标上。
    fn add_unwritten(&self, session: &SessionId, goal: &mut Goal) {
        let (tokens, seconds) = self.with_state(session, |state| {
            (state.unwritten_tokens, state.unwritten_seconds)
        });
        goal.tokens_used = goal.tokens_used.saturating_add(tokens);
        goal.time_used_seconds = goal.time_used_seconds.saturating_add(seconds);
    }

    /// 提交一个目标：创建、更新、请求确认替换，或按确认执行替换。
    ///
    /// 判断顺序见设计 5.7.2 节：
    ///
    /// 1. `confirmed` 为真：核对待替换记录存在，并且它与当前目标、提交的内容一致，然后替换。
    ///    不一致时返回错误，不改动任何内容。
    /// 2. 没有目标，或者现有目标已完成：创建新目标。
    /// 3. 提交的目标文本与现有目标相同：更新现有目标的预算与状态，计数清零。
    /// 4. 其余情况：记下待替换的请求，返回 [`SetOutcome::NeedsConfirmation`]。
    pub async fn set(
        &self,
        session: &SessionId,
        objective: &str,
        token_budget: Option<u64>,
        confirmed: bool,
    ) -> Result<SetOutcome, GoalError> {
        let current = self.load(session).await?;
        if confirmed {
            let goal = self
                .replace(session, current.as_ref(), objective, token_budget)
                .await?;
            return Ok(SetOutcome::Replaced(goal));
        }
        if current
            .as_ref()
            .is_none_or(|goal| goal.status == GoalStatus::Complete)
        {
            let goal = self
                .create(session, current.as_ref(), objective, token_budget)
                .await?;
            return Ok(SetOutcome::Created(goal));
        }
        let Some(current) = current else {
            unreachable!("an unfinished goal exists at this point")
        };
        if current.objective == objective {
            let goal = self.update(session, &current, token_budget).await?;
            return Ok(SetOutcome::Updated(goal));
        }
        let pending = PendingReplacement {
            existing_goal_id: current.goal_id.clone(),
            objective: objective.to_owned(),
            token_budget,
            checkpoint_policy: checkpoint_policy_from_objective(objective),
        };
        self.store.save_pending(session, &pending).await?;
        Ok(SetOutcome::NeedsConfirmation { current, pending })
    }

    /// 设置或清除预算。
    ///
    /// 目标处于 `budget_limited` 时，新预算（或清除预算）让它可以继续，目标回到进行中；新预算
    /// 仍然不高于已用 token 时返回 [`Rejection::BudgetNotRaised`]，不写入。目标处于其他状态时
    /// 只改预算，状态不变。
    pub async fn set_budget(
        &self,
        session: &SessionId,
        token_budget: Option<u64>,
    ) -> Result<Option<Goal>, GoalError> {
        let Some(current) = self.load(session).await? else {
            return Err(GoalError::Rejected(Rejection::NoGoal));
        };
        // 预算触顶的目标：先把新的预算写进内存里的目标，再对它调用恢复。恢复成功时它已经带上了
        // 新的 `revision`；恢复被拒绝说明新预算仍然不高于已用 token。
        let mut next = if current.status == GoalStatus::BudgetLimited {
            resumed(&with_budget(&current, token_budget))?
        } else {
            // 其他状态的目标只改预算：`revision` 加一，其余不变。
            with_new_revision(with_budget(&current, token_budget))
        };
        self.save(session, &mut next).await?;
        // 预算触顶的目标因为新预算回到进行中，算用户恢复目标：连续空转从头开始计。只改预算不
        // 是重新提交目标（两个连续计数也保持不变），进行中的目标改预算时连续空转照旧累计。
        let idle_count =
            if current.status == GoalStatus::BudgetLimited && next.status == GoalStatus::Active {
                IdleCount::StartsAgain
            } else {
                IdleCount::Continues
            };
        self.note_status_change(session, Some(&next), idle_count);
        Ok(Some(self.with_idle_rounds(session, next)))
    }

    /// 暂停目标。只有进行中的目标可以暂停。
    pub async fn pause(&self, session: &SessionId) -> Result<Goal, GoalError> {
        self.change_status(session, StatusAction::Pause).await
    }

    /// 恢复目标。暂停的目标可以恢复；预算触顶的目标要在预算提高或清除之后才能恢复。
    pub async fn resume(&self, session: &SessionId) -> Result<Goal, GoalError> {
        self.change_status(session, StatusAction::Resume).await
    }

    /// 对目标执行一个只改状态的操作，然后立即写入。
    ///
    /// 续推监听器用它写入续推判断的结果。操作被拒绝时返回 [`GoalError::Rejected`]，不写入。写入后
    /// 目标带上了还没有写入的用量。
    ///
    /// 这里只做状态迁移，不核对操作的前提事实。例如 [`StatusAction::BudgetReached`] 只要求目标
    /// 进行中并设有预算，是否真的用完预算由调用方确认（续推监听器和用量核算在判断之后才调用
    /// 它）。
    ///
    /// 只能传入 [`StatusAction`] 里的操作：这些操作只改目标的状态。创建、替换、清除目标，以及
    /// 带理由和时间的评估类操作各有自己的入口，见 [`StatusAction`] 的说明。评估次数和两个连续
    /// 评估计数由评估的辅助函数更新，经 [`GoalService::record`] 写入，不在这里进行。
    pub async fn apply(
        &self,
        session: &SessionId,
        action: StatusAction,
    ) -> Result<Option<Goal>, GoalError> {
        let current = self.load(session).await?;
        let next = match transition(current.as_ref(), action.action()) {
            GoalTransition::Applied(next) => next,
            GoalTransition::Rejected(reason) => return Err(GoalError::Rejected(reason)),
        };
        // `StatusAction` 里的操作都只改现有目标的状态，没有一个会删除目标。
        let mut goal = next.expect("a status change never deletes the goal");
        self.save(session, &mut goal).await?;
        // 只有恢复目标让连续空转从头开始计（设计 7.5.2 节的“用户恢复目标”）。其余操作让目标
        // 停下（暂停、预算用完、熔断），计数保留到用户恢复目标的时候。
        let idle_count = match action {
            StatusAction::Resume => IdleCount::StartsAgain,
            StatusAction::Pause
            | StatusAction::Interrupted
            | StatusAction::RunFailedOrStopped
            | StatusAction::BudgetReached
            | StatusAction::CircuitBroken => IdleCount::Continues,
        };
        self.note_status_change(session, Some(&goal), idle_count);
        Ok(Some(self.with_idle_rounds(session, goal)))
    }

    /// 暂停或恢复目标。这两个操作都不会删除目标。
    async fn change_status(
        &self,
        session: &SessionId,
        action: StatusAction,
    ) -> Result<Goal, GoalError> {
        match self.apply(session, action).await? {
            Some(goal) => Ok(goal),
            None => unreachable!("pausing or resuming never deletes the goal"),
        }
    }

    /// 删除目标与待替换记录，并清掉这个会话的进程内状态。
    ///
    /// 会话里没有目标时同样成功，并且不写入也不删除任何内容（设计 9.3.1 节：`clear` 在没有目标
    /// 时返回空）。有目标时删除目标，连同它的待替换记录。
    pub async fn clear(&self, session: &SessionId) -> Result<(), GoalError> {
        if self.store.load(session).await?.is_none() {
            return Ok(());
        }
        self.store.clear(session).await?;
        self.sessions
            .lock()
            .expect("the goal service state lock is not poisoned")
            .remove(session);
        // 删除成功之后才通知；没有目标可删时上面已经返回，不发布事件。
        self.notify(session, None);
        Ok(())
    }

    /// 把一段用量累加到目标上，返回核算后的目标；没有目标时返回 `None`。
    ///
    /// 每个 Turn 结束后由监听器调用一次，Run 结算时也用它校正用量。
    ///
    /// `run` 是这段用量所属的 Run。属于同一次 Run 的用量同时记到“这次 Run 已经按 Turn 累加的
    /// token 数”上（见 [`GoalService::run_tokens`]）；`None` 表示调用方不声明它属于哪次 Run。
    ///
    /// 写入规则（设计 5.5.2 节、6.6 节）：
    ///
    /// - 核算值是元数据里的已用量，加上内存里还没有写入的新增量，再加上这一段的用量。
    /// - 新增量达到 [`USAGE_WRITE_THRESHOLD`] 个 token 时写入一次元数据，写入后新增量清零；
    ///   否则不写入，只更新内存里的新增量。时长与 token 走同一个节流。
    /// - 核算后预算触顶时，不论新增量多少都立即写入，目标转为 `budget_limited`。
    ///
    /// 用量总是累加的，即使目标不处于进行中：这些 token 是为这个目标用掉的。预算触顶的状态
    /// 转换只对进行中的目标成立。
    ///
    /// 返回的目标是这次调用的结果，不缓存在服务里。
    pub async fn add_usage(
        &self,
        session: &SessionId,
        tokens: u64,
        elapsed_seconds: u64,
        run: Option<&RunId>,
    ) -> Result<Option<Goal>, GoalError> {
        let Some(mut goal) = self.load(session).await? else {
            // 没有目标：这段用量不属于任何目标，不记。去掉这次 Run 的记录，但不为这个会话新建
            // 进程内记录（见 [`GoalService::forget_run`]）。
            self.forget_run(session);
            return Ok(None);
        };
        let unwritten = self.with_state(session, |state| {
            state.unwritten_tokens = state.unwritten_tokens.saturating_add(tokens);
            state.unwritten_seconds = state.unwritten_seconds.saturating_add(elapsed_seconds);
            match run {
                // 换了一次 Run：上一次 Run 留下的记录不能算到这一次上，从头累加。
                Some(run) if state.run.as_ref().is_some_and(|(recorded, _)| recorded != run) => {
                    // 换了一次 Run：上一次 Run 留下的完成声明也不能算到这一次上。
                    state.completion_declared = None;
                    state.run = Some((run.clone(), tokens));
                }
                // 同一次 Run 的又一段用量。
                Some(_) if state.run.is_some() => {
                    if let Some((_, counted)) = state.run.as_mut() {
                        *counted = counted.saturating_add(tokens);
                    }
                }
                // 本 Run 的第一次用量核算：run 可能是在完成声明写入之后才第一次出现，
                // 不能把这次声明当成“上一次 Run 留下的记录”清掉。
                Some(run) => {
                    state.run = Some((run.clone(), tokens));
                }
                // 调用方不声明它属于哪次 Run：不动这次 Run 的记录。
                None => {}
            }
            state.unwritten_tokens
        });
        self.add_unwritten(session, &mut goal);
        // 预算触顶：目标转为 budget_limited，并且立即写入。
        let budget_reached = goal.status == GoalStatus::Active
            && check_budget(goal.tokens_used, goal.token_budget) == BudgetCheck::Reached;
        if budget_reached {
            goal = match transition(Some(&goal), GoalAction::BudgetReached) {
                GoalTransition::Applied(Some(next)) => next,
                // 进行中、设有预算、预算已触顶：这个操作不会被拒绝。
                _ => unreachable!("an active goal with a reached budget becomes budget_limited"),
            };
        }
        if budget_reached || unwritten >= USAGE_WRITE_THRESHOLD {
            // 写入的是元数据里的目标，`save` 会带上还没有写入的用量。写入之前重新读取，并且以
            // 重新读到的目标为准：从第一次读取到现在，用户可能改过目标（例如暂停了它）。把第一次
            // 读到的状态和版本号盖回去会撤销用户的操作，写入后的重读确认也发现不了（带上的正是
            // 新的版本号）。
            let mut to_save = self.load(session).await?;
            if let Some(to_save) = to_save.as_mut() {
                if budget_reached && to_save.status == GoalStatus::Active {
                    // 重新读到的目标仍在进行中：预算触顶的状态迁移在它上面重做。
                    *to_save = match transition(Some(to_save), GoalAction::BudgetReached) {
                        GoalTransition::Applied(Some(next)) => next,
                        // 进行中、设有预算、预算已触顶：这个操作不会被拒绝。
                        _ => unreachable!(
                            "an active goal with a reached budget becomes budget_limited"
                        ),
                    };
                } else {
                    // 目标已是别的状态（例如用户暂停了它）：保持读到的状态，只加上用量。
                    to_save.revision += 1;
                }
                self.save(session, to_save).await?;
                // 返回给调用方的目标（状态、版本号、更新时间）与写入的一致。
                goal.status = to_save.status;
                goal.revision = to_save.revision;
                goal.updated_at = to_save.updated_at;
            }
        }
        Ok(Some(goal))
    }

    /// 自上一次核算以来，目标处于进行中的秒数。
    ///
    /// 监听器在每个 Turn 结束后调用它，把结果连同这一轮的 token 数交给 [`GoalService::add_usage`]。
    /// 目标处于暂停的时间不计入（设计 Q-15）。
    pub(crate) fn take_billable_seconds(&self, session: &SessionId) -> u64 {
        let now = self.now_ms();
        self.with_state(session, |state| {
            state.take_billable_seconds(now, self.started_at_ms)
        })
    }

    /// 这次 Run 已经按 Turn 累加的 token 数。
    ///
    /// 只在记录属于这次 Run 时有效。询问不一定每次 Run 都会发布（例如用户在 Run 执行期间提交了
    /// 新的输入），上一次 Run 留下的记录不能算到这一次上。
    pub(crate) fn run_tokens(&self, session: &SessionId, run: &RunId) -> u64 {
        self.with_state(session, |state| match &state.run {
            Some((recorded, tokens)) if recorded == run => *tokens,
            _ => 0,
        })
    }

    /// 一次续推询问处理完毕：这次 Run 的用量已经结算，去掉它的记录。
    ///
    /// 只在记录属于这次 Run 时清除。
    pub(crate) fn note_run_ended(&self, session: &SessionId, run: &RunId) {
        self.with_state(session, |state| {
            if state
                .run
                .as_ref()
                .is_some_and(|(recorded, _)| recorded == run)
            {
                state.run = None;
                state.completion_declared = None;
            }
        });
    }

    /// 记录暂停的时刻，用来从已用时长里扣除目标处于暂停的时间（设计 Q-15）。
    ///
    /// 目标转为暂停的各条路径在写入之后都调用 [`GoalService::note_status_change`]，由它调用；
    /// 不需要单独调用。
    fn note_pause(&self, session: &SessionId) {
        let now = self.now_ms();
        self.with_state(session, |state| {
            // 已经在暂停中时不重复记录：这次暂停从它开始的那一刻算起。
            if state.paused_since_ms.is_none() {
                state.paused_since_ms = Some(now);
            }
        });
    }

    /// 记录恢复的时刻：这次暂停的时长从已用时长里扣除。
    fn note_resume(&self, session: &SessionId) {
        let now = self.now_ms();
        self.with_state(session, |state| {
            if let Some(since) = state.paused_since_ms.take() {
                state.paused_ms = state.paused_ms.saturating_add(now.saturating_sub(since));
            }
        });
    }

    /// 目标写入之后，更新进程内的记录。
    ///
    /// - 目标转为暂停：记下暂停的时刻，用来从已用时长里扣除（设计 Q-15）。
    /// - 目标不再处于暂停：结束当前这次暂停。
    /// - 目标被删除：没有可以计时的对象。
    /// - 连续空转的轮数：`idle_count` 是 [`IdleCount::StartsAgain`] 时清零，否则保持不变。
    ///
    /// `next` 是写入之后的目标；目标被删除时为 `None`。
    fn note_status_change(&self, session: &SessionId, next: Option<&Goal>, idle_count: IdleCount) {
        match next {
            Some(goal) if goal.status == GoalStatus::Paused => self.note_pause(session),
            Some(_) => self.note_resume(session),
            // 目标被删除：没有可以计时的对象。
            None => self.with_state(session, |state| {
                state.paused_since_ms = None;
                state.paused_ms = 0;
            }),
        }
        if idle_count == IdleCount::StartsAgain {
            self.with_state(session, |state| state.idle_rounds = 0);
        }
    }

    /// 记下“本进程激活过这个会话的目标”。
    ///
    /// 两种情况调用它（设计 5.6.2 节）：[`GoalService::submit`] 在提交第一条输入之前（`/goal`
    /// 命令和 HTTP 接口创建、确认替换、恢复目标，或让预算触顶的目标继续时都会走到那里）；以及
    /// 续推监听器在回答用户输入触发的 Run 结算时（见
    /// [`crate::goal::continuation::GoalContinuationListener`]）。之后由续推询问产生的运行是系统
    /// 来源的，要靠这个标记放行。
    ///
    /// 标记只在进程内保留，不持久化：进程重启或插件重新挂载后重新开始。
    pub fn mark_activated(&self, session: &SessionId) {
        self.with_state(session, |state| state.activated = true);
    }

    /// 本进程是否激活过这个会话的目标。
    pub fn is_activated(&self, session: &SessionId) -> bool {
        self.with_state(session, |state| state.activated)
    }

    /// 读出目标，对它做一个改动，然后写入并重读确认。
    ///
    /// 目标的版本号不等于 `expected_revision` 时，说明它已经不是调用方据以计算的那个版本：这
    /// 期间有别的写入方改过目标。此时返回 [`Rejection::Stale`]，不写入。
    ///
    /// 连续空转的轮数（`idle_rounds`）只在进程内保留，不随目标写入元数据：`edit` 对它的改动
    /// 记在内存里，版本号照样加一。
    ///
    /// # 本方法不维护进程内的其他记录
    ///
    /// 写入目标之后，本方法**不**更新暂停计时，也不调用 [`GoalService::note_status_change`]。它只
    /// 由续推监听器调用：监听器只改连续空转的轮数、不改目标的状态，而 [`IdleCount`] 列出的清零
    /// 时机里没有“续推时更新连续空转的轮数”这一种。连续空转在别的时机是否清零由各条写入入口
    /// 自己说明。
    ///
    /// `edit` 会改变目标状态（`paused`、`active` 等）的调用方，要在 `revise` 成功之后自行处理
    /// 这次状态变化：否则已用时长会把目标处于暂停的时间也计算在内。需要改状态的入口应当优先
    /// 使用 [`StatusAction`] 经 [`GoalService::apply`] 写入。
    ///
    /// 每次写入让 `revision` 加一。返回写入后的目标。
    pub async fn revise(
        &self,
        session: &SessionId,
        expected_revision: u64,
        edit: impl FnOnce(&mut Goal),
    ) -> Result<Goal, GoalError> {
        let mut goal = self
            .load(session)
            .await?
            .ok_or(GoalError::Rejected(Rejection::NoGoal))?;
        if goal.revision != expected_revision {
            return Err(GoalError::Rejected(Rejection::Stale));
        }
        goal.revision += 1;
        edit(&mut goal);
        let idle_rounds = goal.idle_rounds;
        self.with_state(session, |state| state.idle_rounds = idle_rounds);
        self.save(session, &mut goal).await?;
        Ok(goal)
    }

    /// 模型工具专用的写入入口：对目标执行一个模型可以做的操作，然后立即写入。
    ///
    /// 模型能做的只有两个操作（设计 8.1 节）：[`GoalAction::DeclareComplete`]（声明完成）和
    /// [`GoalAction::RequestPause`]（请求暂停）。
    ///
    /// 写入流程见设计 5.4.2 节：读出目标并核对它的版本号是 `expected_revision`，在内存里做状态
    /// 迁移，写入，再重读确认。操作被拒绝（包括模型不能做的操作）时返回 [`GoalError::Rejected`]，
    /// 不写入。目标已经不是调用方读到的那个版本时返回 [`Rejection::Stale`]，不写入。
    ///
    /// 请求暂停写入成功之后，记下“这次 Run 里模型请求了暂停”和它的理由：续推监听器在这次 Run
    /// 结算时据此调用暂停验证器（见 [`GoalService::pause_requested_in_run`]）。
    pub async fn mark_model_update(
        &self,
        session: &SessionId,
        expected_revision: u64,
        action: GoalAction,
    ) -> Result<Goal, GoalError> {
        if !matches!(
            action,
            GoalAction::DeclareComplete | GoalAction::RequestPause { .. }
        ) {
            // 模型不能做的操作：当作对当前状态不成立，不写入。
            return Err(GoalError::Rejected(Rejection::NotActive));
        }
        // 先取出暂停理由：`action` 随后被移交给状态迁移。
        let pause_reason = match &action {
            GoalAction::RequestPause { reason } => Some(reason.clone()),
            _ => None,
        };
        let goal = self
            .commit(session, expected_revision, |current| {
                transition(current, action)
            })
            .await?;
        if let Some(reason) = pause_reason {
            self.set_pause_requested_in_run(session, &reason);
        } else {
            self.set_completion_declared_in_run(session, &goal.goal_id, goal.revision);
        }
        Ok(self.with_idle_rounds(session, goal))
    }

    /// 把一次评估或暂停验证的结论写到目标上（设计 7.2.3 节、7.3.4 节）。
    ///
    /// `apply` 是把结论应用到目标上的纯函数（见 `evaluation` 模块的 `apply_evaluation`、
    /// `apply_evaluation_failure`、`apply_pause_validation`）。它收到的目标是元数据里的目标，不带还
    /// 没有写入的用量；`now_ms` 是当前时间（毫秒），由本方法取，纯函数自己不读时钟。
    ///
    /// # 返回
    ///
    /// - [`Outcome::Written`]：结论已经写入。返回的目标带上了还没有写入的用量。
    /// - [`Outcome::Unchanged`]：结论对读到的目标不成立（例如评估完成时目标已经不是等待评估的
    ///   状态），目标没有被改动。评估结论不覆盖目标当前的状态。
    /// - [`GoalError::Rejected`]（[`Rejection::Stale`]）：目标的版本号不是 `expected_revision`，
    ///   调用方读到的版本已经被别的写入方改过。不写入。
    /// - [`GoalError::Store`]（[`StoreError::Overwritten`]）：写入之后被别的写入方覆盖，本次变更
    ///   没有生效。
    ///
    /// 区分前两种情况依据的是目标的版本号：`apply` 里的状态迁移成立时版本号加一，不成立时原样
    /// 返回读到的目标（约定见 `state` 模块的文档）。
    ///
    /// 写入之后按目标前后两个状态更新进程内的记录（[`GoalService::note_status_change`]）：目标转为
    /// 暂停时开始计暂停的时间；这次写入是一次评估通过时，连续空转的轮数从头开始计。
    pub async fn record(
        &self,
        session: &SessionId,
        expected_revision: u64,
        apply: impl FnOnce(Goal, u64) -> Goal,
    ) -> Result<Outcome, GoalError> {
        let current = self.load(session).await?;
        let Some(current) = current else {
            return Err(GoalError::Rejected(Rejection::NoGoal));
        };
        if current.revision != expected_revision {
            return Err(GoalError::Rejected(Rejection::Stale));
        }
        let previous = current.status;
        let mut goal = apply(current, self.now_ms());
        if goal.revision == expected_revision {
            // `apply` 没有改动目标：结论对读到的目标不成立。
            return Ok(Outcome::Unchanged);
        }
        self.save(session, &mut goal).await?;
        // 评估通过时连续空转从头开始计（设计 7.5.2 节）。评估通过的标志是目标在这次写入前后
        // 都是已声明完成：状态机里只有“评估通过”这一个操作让目标保持 `complete`，评估未通过和
        // 评估失败让它回到进行中，评估判定阻塞让它转为暂停。其余经这里写入的结论（评估未通过、
        // 评估失败、暂停验证的两种结论）都不在清零的时机里，连续空转照旧累计。
        let idle_count = if previous == GoalStatus::Complete && goal.status == GoalStatus::Complete
        {
            IdleCount::StartsAgain
        } else {
            IdleCount::Continues
        };
        self.note_status_change(session, Some(&goal), idle_count);
        Ok(Outcome::Written(self.with_idle_rounds(session, goal)))
    }

    /// 读出目标，对它做一次状态迁移，然后写入并重读确认。模型工具的写入经过这里。
    ///
    /// 迁移被拒绝时返回 [`GoalError::Rejected`]，不写入。目标的版本号不等于 `expected_revision` 时
    /// 同样返回 [`GoalError::Rejected`]（[`Rejection::Stale`]）：期间有别的写入方改过目标，调用方
    /// 据以计算的版本已经不是当前版本。写入之后被别人覆盖时返回 [`StoreError::Overwritten`]
    /// （见 [`GoalStore::save`]）。这几种情况下本次变更都没有生效。
    ///
    /// 写入之后按目标前后两个状态更新进程内的记录，原因同 [`GoalService::record`]。
    async fn commit(
        &self,
        session: &SessionId,
        expected_revision: u64,
        change: impl FnOnce(Option<&Goal>) -> GoalTransition,
    ) -> Result<Goal, GoalError> {
        let current = self.load(session).await?;
        if current.as_ref().map(|goal| goal.revision) != Some(expected_revision) {
            return Err(GoalError::Rejected(Rejection::Stale));
        }
        let goal = match change(current.as_ref()) {
            GoalTransition::Applied(goal) => goal,
            GoalTransition::Rejected(reason) => return Err(GoalError::Rejected(reason)),
        };
        // 经由这里的迁移都不删除目标：模型工具只改现有目标的状态。
        let mut goal = goal.ok_or(GoalError::Rejected(Rejection::NoGoal))?;
        self.save(session, &mut goal).await?;
        // 模型声明完成或请求暂停不在连续空转清零的时机里（设计 7.5.2 节）。
        self.note_status_change(session, Some(&goal), IdleCount::Continues);
        Ok(goal)
    }

    /// 这次 Run 里模型请求暂停时给出的理由；模型没有在这次 Run 里请求暂停时返回 `None`。
    ///
    /// 读取即清除：续推监听器在每次续推询问的开头调用它一次，同一次暂停请求不会被验证两次。
    /// 这条记录只在进程内保留，进程重启后不存在，旧的暂停不会被重复验证（设计 7.3 节）。
    pub fn pause_requested_in_run(&self, session: &SessionId) -> Option<String> {
        self.with_state(session, |state| state.pause_requested.take())
    }

    /// 记下“这次 Run 里模型请求了暂停”和它的理由。
    ///
    /// 生产代码里只有 [`GoalService::mark_model_update`] 在请求暂停写入成功之后调用它；测试基座
    /// 直接调用它，相当于模型在这次 Run 里已经调用过 `update_goal(paused)`。
    pub fn set_pause_requested_in_run(&self, session: &SessionId, reason: &str) {
        self.with_state(session, |state| {
            state.pause_requested = Some(reason.to_owned());
        });
    }

    /// 这次 Run 里模型成功声明完成时留下的版本记录；没有成功声明时返回 `None`。
    ///
    /// 读取即清除：续推监听器在 Run 结算时调用它一次。这样同一次声明不会被评估两次，后续普通
    /// Run 也不会因为历史上目标已是 `complete` 而再次进入评估。
    pub fn completion_declared_in_run(
        &self,
        session: &SessionId,
    ) -> Option<CompletionDeclaration> {
        self.with_state(session, |state| state.completion_declared.take())
    }

    /// 记下“这次 Run 里模型成功声明了完成”。
    ///
    /// 生产代码里只有 [`GoalService::mark_model_update`] 在声明完成写入成功之后调用它；测试基座
    /// 直接调用它，相当于模型在这次 Run 里已经成功调用过 `update_goal(complete)`。
    pub fn set_completion_declared_in_run(
        &self,
        session: &SessionId,
        goal_id: &str,
        revision: u64,
    ) {
        self.with_state(session, |state| {
            state.completion_declared = Some(CompletionDeclaration {
                goal_id: goal_id.to_owned(),
                revision,
            });
        });
    }

    /// 清空全部进程内状态。插件代次退出时调用（设计 10.5.2 节）。
    pub fn clear_in_memory_state(&self) {
        self.sessions
            .lock()
            .expect("the goal service state lock is not poisoned")
            .clear();
    }

    /// 创建一个新目标并写入。上一个目标已完成时，它留下的待替换记录一并清除。
    async fn create(
        &self,
        session: &SessionId,
        current: Option<&Goal>,
        objective: &str,
        token_budget: Option<u64>,
    ) -> Result<Goal, GoalError> {
        let mut goal = fresh(transition(
            current,
            GoalAction::Create {
                objective: objective.to_owned(),
                token_budget,
                checkpoint_policy: checkpoint_policy_from_objective(objective),
            },
        ))?;
        goal.thread_id = session.as_str().to_owned();
        let created_at = self.now_ms();
        goal.created_at = created_at;
        goal.updated_at = created_at;
        // 先清掉上一个目标留下的待替换记录，再写入新的目标：新的目标不属于任何待替换的请求，
        // 那条记录不能再被确认。清理失败时目标还没有写入，会话里什么都没有变。
        if self.store.load_pending(session).await?.is_some() {
            self.store.clear_pending(session).await?;
        }
        // 新目标从零开始，没有要补上的用量，所以不经过 `save`：那条路径会把上一个目标尚未写入的
        // 用量加到这个目标上。
        self.store.save(session, &goal).await?;
        self.note_new_goal(session, &goal);
        self.notify(session, Some(&goal));
        Ok(goal)
    }

    /// 会话里写入了一个新目标（新建或替换）之后，更新这个会话的进程内状态。
    ///
    /// 新目标不继承上一个目标的记录：尚未写入的用量、暂停计时和连续空转的轮数都清掉，已用
    /// 时长从现在起算。保留的两样记录见 [`SessionState::restart`]。然后按新目标的状态更新暂停
    /// 计时，与其他写入目标之后的处理保持一致（新目标处于进行中，这一步不会留下暂停计时）。
    ///
    /// 只在写入成功之后调用：写入失败时上一个目标保持不变，它的记录也要保留。
    fn note_new_goal(&self, session: &SessionId, created: &Goal) {
        let now = self.now_ms();
        self.with_state(session, |state| state.restart(now));
        self.note_status_change(session, Some(created), IdleCount::StartsAgain);
    }

    /// 按用户的确认替换目标，并清除待替换记录。
    async fn replace(
        &self,
        session: &SessionId,
        current: Option<&Goal>,
        objective: &str,
        token_budget: Option<u64>,
    ) -> Result<Goal, GoalError> {
        let Some(pending) = self.store.load_pending(session).await? else {
            return Err(GoalError::NoPendingReplacement);
        };
        let checkpoint_policy = checkpoint_policy_from_objective(objective);
        let replaces_current_goal =
            current.is_some_and(|goal| goal.goal_id == pending.existing_goal_id);
        let same_request = pending.objective == objective
            && pending.token_budget == token_budget
            && same_policy(
                pending.checkpoint_policy.as_ref(),
                checkpoint_policy.as_ref(),
            );
        if !(replaces_current_goal && same_request) {
            return Err(GoalError::PendingMismatch);
        }
        let mut goal = fresh(transition(
            current,
            GoalAction::Replace {
                objective: objective.to_owned(),
                token_budget,
                checkpoint_policy,
            },
        ))?;
        let created_at = self.now_ms();
        goal.created_at = created_at;
        goal.updated_at = created_at;
        // 待替换记录只用于这一次确认：无论接下来写入目标是否成功，它都不能再被用一次。
        // 写入失败时旧目标保持不变，用户重新提交替换请求即可。
        self.store.clear_pending(session).await?;
        // 与创建相同：新目标不经过 `save`，没有要补上的用量。
        self.store.save(session, &goal).await?;
        self.note_new_goal(session, &goal);
        self.notify(session, Some(&goal));
        Ok(goal)
    }

    /// 目标文本相同时更新现有目标：改预算，两个连续计数清零，并让目标继续进行。
    ///
    /// 让目标继续进行的做法与 [`GoalService::resume`] 相同：暂停的目标回到进行中；预算触顶的
    /// 目标在新预算允许时回到进行中，仍然触顶时保持 `budget_limited`。后一种情况不算错误：
    /// 预算的修改是有效的，照常保存，两个连续计数照样清零。
    async fn update(
        &self,
        session: &SessionId,
        current: &Goal,
        token_budget: Option<u64>,
    ) -> Result<Goal, GoalError> {
        let staged = with_budget(current, token_budget);
        let mut next = match current.status {
            // 恢复自己把 `revision` 加一，并且清零两个连续计数。
            GoalStatus::Paused => resumed(&staged)?,
            GoalStatus::BudgetLimited => resumed(&staged).unwrap_or_else(|error| match error {
                GoalError::Rejected(Rejection::BudgetNotRaised) => restarted(&staged),
                other => {
                    unreachable!("only an unraised budget stops a budget-limited goal: {other:?}")
                }
            }),
            GoalStatus::Active | GoalStatus::Complete => restarted(&staged),
        };
        self.save(session, &mut next).await?;
        // 目标被修改（设计 7.5.2 节）：连续空转从头开始计。目标此时可能一直是进行中的，没有
        // 发生状态变化，所以清零不能依赖状态变化，要由这条入口自己说明。
        self.note_status_change(session, Some(&next), IdleCount::StartsAgain);
        Ok(self.with_idle_rounds(session, next))
    }

    /// 把目标上的连续空转轮数换成进程内当前的值。
    ///
    /// 连续空转的轮数只在进程内保留。写入目标之后它可能已经改变（例如用户重新提交了目标），
    /// 返回给调用方的目标应当带上当前的值，与随后读到的目标一致。
    fn with_idle_rounds(&self, session: &SessionId, mut goal: Goal) -> Goal {
        goal.idle_rounds = self.with_state(session, |state| state.idle_rounds);
        goal
    }

    /// 写入目标：先带上还没有写入的用量，填上更新时间，写入并重读确认。
    ///
    /// 任何一次写入都带上这部分用量。元数据里的目标被整体替换，不带上的话这部分用量就丢了。
    /// 写入成功后内存里的新增量清零；写入失败时保持不变，留给下一次写入。
    ///
    /// 写入成功之后通知目标更新：所有写入都经过这里，事件里的目标因此总是完整的。
    async fn save(&self, session: &SessionId, goal: &mut Goal) -> Result<(), GoalError> {
        self.add_unwritten(session, goal);
        goal.updated_at = self.now_ms();
        self.store.save(session, goal).await?;
        self.with_state(session, |state| {
            state.unwritten_tokens = 0;
            state.unwritten_seconds = 0;
        });
        self.notify(session, Some(goal));
        Ok(())
    }
}

/// 创建或替换的结果是一个新目标；被拒绝时返回拒绝理由。
fn fresh(result: GoalTransition) -> Result<Goal, GoalError> {
    match result {
        GoalTransition::Applied(Some(goal)) => Ok(goal),
        // 创建和替换只会得到一个新目标，不会删除目标。
        GoalTransition::Applied(None) => unreachable!("creating or replacing yields a goal"),
        GoalTransition::Rejected(reason) => Err(GoalError::Rejected(reason)),
    }
}

/// 把新的预算写进目标，其余字段不变。`revision` 不在这里加一：随后的恢复会加，没有恢复时由
/// [`with_new_revision`] 或 [`restarted`] 加。
fn with_budget(goal: &Goal, token_budget: Option<u64>) -> Goal {
    let mut next = goal.clone();
    next.token_budget = token_budget;
    next
}

/// 把目标的 `revision` 加一，其余字段不变。
fn with_new_revision(mut goal: Goal) -> Goal {
    goal.revision += 1;
    goal
}

/// 把目标的 `revision` 加一并清零两个连续计数，状态与其余字段不变。
///
/// 用户重新提交同一个目标时使用：连续的拒绝和评估失败从这一次重新计数。
fn restarted(goal: &Goal) -> Goal {
    let mut next = with_new_revision(goal.clone());
    next.consecutive_completion_rejections = Some(0);
    next.consecutive_evaluation_failures = Some(0);
    next.pause_reason = None;
    next
}

/// 对已经改过预算的目标执行恢复。
fn resumed(goal: &Goal) -> Result<Goal, GoalError> {
    match transition(Some(goal), GoalAction::Resume) {
        GoalTransition::Applied(Some(next)) => Ok(next),
        GoalTransition::Applied(None) => unreachable!("resuming never deletes the goal"),
        GoalTransition::Rejected(reason) => Err(GoalError::Rejected(reason)),
    }
}
