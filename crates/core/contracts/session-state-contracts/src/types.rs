//! 会话状态、输入、申请和不透明的执行凭证。
use core_contracts::{CancellationToken, SessionId};
use std::{any::Any, fmt, sync::Arc};

pub type WorkId = String;
pub type CompatibilityKey = String;
pub type PrincipalKey = String;
pub type PluginId = String;
pub type CommandName = String;
pub type IntentDigest = String;
pub type StateResult<T> = Result<T, StateError>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionStatus {
    #[default]
    Idle,
    Busy,
    RequiresAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkSource {
    Client,
    Internal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkKind {
    Prompt,
    Command(CommandName),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkStatus {
    Pending,
    Running,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptMode {
    Steer,
    NextRun,
}

#[derive(Clone, Debug)]
pub enum WorkPayload {
    Prompt {
        /// 是否允许进入正在执行的轮次。
        mode: PromptMode,
        /// 提交时冻结的配置兼容键。
        key: CompatibilityKey,
        /// 由 Runtime 封装并校验的业务载荷。
        data: Arc<dyn Any + Send + Sync>,
    },
    Command {
        /// 规范化后用于二次授权的摘要。
        intent: IntentDigest,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkDisplay {
    /// 可向调用者展示的文字。
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct EnqueueRequest {
    /// 目标会话。
    pub session_id: SessionId,
    /// 稳定的提交标识。
    pub id: WorkId,
    /// 负责执行的插件。
    pub owner: PluginId,
    /// 已认证的调用主体。
    pub principal: PrincipalKey,
    /// 原始输入来源。
    pub source: WorkSource,
    /// 工作类型。
    pub kind: WorkKind,
    /// 领取时移交的冻结载荷。
    pub payload: WorkPayload,
    /// 公开投影，内部输入必须省略。
    pub display: Option<WorkDisplay>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct EnqueueReceipt {
    /// 本次受理的标识。
    pub id: WorkId,
    /// 主体可见队列中从一开始的位置。
    pub position: Option<usize>,
}

#[derive(Debug)]
pub struct AcquireRequest {
    /// 目标会话。
    pub session_id: SessionId,
    /// 申请执行的插件。
    pub owner: PluginId,
    /// 申请者的认证主体。
    pub principal: PrincipalKey,
    /// 领取方式与校验数据。
    pub target: AcquireTarget,
}

#[derive(Debug)]
pub enum AcquireTarget {
    StartPrompt {
        /// 期望的物理队首。
        head: WorkId,
        /// 本次运行的取消信号。
        cancel: CancellationToken,
    },
    Steer {
        /// 已领取前缀之后的首项。
        head: WorkId,
        /// 当前运行的配置兼容键。
        compatibility_key: CompatibilityKey,
        /// 当前运行的取消信号。
        cancel: CancellationToken,
    },
    Command {
        /// 服务端路由对应的命令名。
        name: CommandName,
        /// 重新计算的意图摘要。
        intent: IntentDigest,
    },
}

/// 服务实例独占的签发权，只有同一签发者能验证令牌。
#[derive(Default, Debug)]
pub struct TokenIssuer(
    /// 同一分区的令牌共享此身份，仅比较分配地址。
    Arc<()>,
);

/// 单次执行凭证，禁止复制。
#[derive(Debug)]
pub struct WorkToken {
    /// 绑定到本代次服务的凭据。
    issuer: Arc<()>,
    /// 令牌所属分区。
    session_id: SessionId,
    /// 工作标识。
    work_id: WorkId,
    /// 领取代次。
    generation: u64,
    /// 执行插件标识。
    owner: PluginId,
}

impl TokenIssuer {
    /// 在完成互斥校验后签发本次领取凭证。
    pub fn issue(
        &self,
        session_id: SessionId,
        work_id: WorkId,
        generation: u64,
        owner: PluginId,
    ) -> WorkToken {
        WorkToken {
            issuer: self.0.clone(),
            session_id,
            work_id,
            generation,
            owner,
        }
    }

    /// 同时校验服务代次、领取代次和插件归属。
    pub fn validates(&self, token: &WorkToken, generation: u64, owner: &str) -> bool {
        Arc::ptr_eq(&self.0, &token.issuer)
            && token.generation == generation
            && token.owner == owner
    }
}

impl WorkToken {
    /// 读取令牌所属会话。
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// 读取令牌关联的提交编号。
    pub fn work_id(&self) -> &str {
        &self.work_id
    }
}

#[derive(Debug)]
pub struct AcquiredWork {
    /// 已领取的提交。
    pub id: WorkId,
    /// 输入原始来源。
    pub source: WorkSource,
    /// 冻结的执行载荷。
    pub payload: WorkPayload,
    /// 本次领取的唯一令牌。
    pub work_token: WorkToken,
    /// 只指向本次执行的取消信号。
    pub cancellation_token: CancellationToken,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RemovedWork {
    /// 等待者结算所需的提交编号。
    pub id: WorkId,
    /// 被撤销的任务类型。
    pub kind: WorkKind,
    /// 任务的原始来源。
    pub source: WorkSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusView {
    /// 当前会话的运行状态。
    pub status: SessionStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchedulingView {
    /// 调度时核对的调用主体。
    pub principal: PrincipalKey,
    /// 注入或后继运行。
    pub mode: PromptMode,
    /// 本次提交的兼容键。
    pub key: CompatibilityKey,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkView {
    /// 工作标识。
    pub id: WorkId,
    /// 输入来源。
    pub source: WorkSource,
    /// 任务类型。
    pub kind: WorkKind,
    /// 执行插件。
    pub owner: PluginId,
    /// 当前领取状态。
    pub status: WorkStatus,
    /// 仅受信调度者可读的输入数据。
    pub scheduling: Option<SchedulingView>,
    /// 是否已确认接管。
    pub consumed: bool,
    /// 原始受理时间，Unix 毫秒。
    pub queued_at_ms: u64,
    /// 面向客户的展示数据。
    pub display: Option<WorkDisplay>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueView {
    /// 依受理顺序排列的记录。
    pub items: Vec<WorkView>,
    /// 已就绪、尚未领取的命令标识。
    pub ready_command: Option<WorkId>,
    /// 当前视图版本号。
    pub revision: u64,
}

#[derive(Debug)]
pub struct TokenError {
    /// 本次提交失败的原因。
    pub error: StateError,
    /// 交还调用者用于核查或重试的凭证。
    pub token: WorkToken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateError {
    NotFound,
    Forbidden,
    InvalidInput,
    QueueFull,
    CommandAlreadyQueued,
    NotReady,
    StaleToken,
    InvalidTransition,
    InvalidBatch,
    AlreadyConsumed,
    Closing,
    Unavailable,
}

impl fmt::Display for StateError {
    /// 仅输出错误类别，不泄漏队列内容。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for StateError {}
