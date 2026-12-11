//! v1 执行内核的 mock 类型与端口。
//!
//! 公共端口类型继续来自 `core_contracts`；这里只保留宿主构造和匹配所需的本地类型，
//! 内核方法一律返回不可用，不产生模型调用或工具调用。

pub use core_contracts::{
    ApprovalCapability, ApprovalRisk, Budget, KernelMessage, KernelModelProvider,
    KernelModelRequest, KernelTextGateway, ModelAction, ModelFailure, ModelReply, ModelUsage,
    TextOperation, TextProviderIdentity, TextToolCall, TextToolFeedback, TextToolOutcome,
};
use core_contracts::{
    ApprovalId, CallContext, CancellationToken, ErrorCategory, KernelError, PublicModelError,
    SessionId, SubjectId, TurnId, TurnState, WorkspaceId,
};
use model_access_contracts::inference::LlmRuntimeApi;
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub use authorization_and_approval_contracts::services::KernelPrerequisite;
use cordis_plugin_sdk::Service;

/// 模型调用观测端口。宿主仍实现它，mock 内核从不调用。
pub type ObservationFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), ErrorCategory>> + Send + 'a>>;

/// 宿主记录每次模型调用的开始与结算。
pub trait ModelCallObserver: Send + Sync {
    fn started<'a>(
        &'a self,
        call: &'a CallContext,
        turn_version: i64,
        budget: TextBudgetSnapshot,
        request: &'a KernelModelRequest<'_>,
    ) -> ObservationFuture<'a>;

    fn finished<'a>(
        &'a self,
        call: &'a CallContext,
        turn_version: i64,
        step: u32,
        result: Result<(), ErrorCategory>,
        settled_budget: Option<TextBudgetSnapshot>,
    ) -> ObservationFuture<'a>;
}

/// 把本轮模型路由和剩余预算绑定到一次模型调用。
pub trait TurnModelRuntime: Sync {
    fn bind(
        &self,
        request: &KernelModelRequest<'_>,
        context: CallContext,
    ) -> Box<dyn LlmRuntimeApi + '_>;
}

/// 纯文本内核的空工具端口，任何模型发出的工具请求都返回拒绝。
pub struct EmptyToolGateway;

impl KernelTextGateway for EmptyToolGateway {
    async fn invoke(
        &self,
        _: &TextToolCall,
        _: Option<&ApprovalId>,
        _: CallContext,
    ) -> Result<TextToolOutcome, ErrorCategory> {
        Ok(TextToolOutcome::Denied)
    }
}

const TURN_TIMEOUT: Duration = Duration::from_secs(1800);
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(120);
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// 本机调用时限与资源上限。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelLimits {
    pub max_context_bytes: usize,
    pub max_tokens: u64,
    pub max_cost_micros: u64,
    pub turn_timeout: Duration,
    pub provider_timeout: Duration,
    pub tool_timeout: Duration,
}

impl KernelLimits {
    pub fn new(max_context_bytes: usize, max_tokens: u64, max_cost_micros: u64) -> Self {
        Self {
            max_context_bytes,
            max_tokens,
            max_cost_micros,
            turn_timeout: TURN_TIMEOUT,
            provider_timeout: PROVIDER_TIMEOUT,
            tool_timeout: TOOL_TIMEOUT,
        }
    }
}

/// 已发生的模型用量。mock 从不产生用量。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelUsage {
    pub input_tokens: u128,
    pub output_tokens: u128,
    pub cached_input_tokens: u128,
    pub cost_micros: u128,
}

/// 一次 Turn 的执行输入。
pub struct KernelTurnInput {
    pub messages: Vec<KernelMessage>,
}

/// 本轮模型调用使用的调用作用域和限额。
pub struct KernelContext {
    pub call: CallContext,
    pub limits: KernelLimits,
}

/// 内核执行结果。
#[derive(Debug)]
pub enum KernelOutcome {
    Completed {
        text: String,
        usage: KernelUsage,
    },
    WaitingApproval {
        approval_id: ApprovalId,
        checkpoint: TurnCheckpoint,
    },
}

/// 内核失败。
#[derive(Debug, Eq, PartialEq)]
pub struct KernelRunError {
    pub category: ErrorCategory,
    pub usage: KernelUsage,
    model_error: Option<PublicModelError>,
}

impl KernelRunError {
    pub fn new(category: ErrorCategory, usage: KernelUsage) -> Self {
        Self {
            category,
            usage,
            model_error: None,
        }
    }

    pub fn model_error(&self) -> Option<PublicModelError> {
        self.model_error
    }
}

impl fmt::Display for KernelRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.category.code())
    }
}

impl std::error::Error for KernelRunError {}

/// 预算快照：mock 只承载预算本身，供宿主的观测端口序列化。
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextBudgetSnapshot {
    pub budget: Budget,
    usage: KernelUsage,
    max_tokens: u64,
    max_cost_micros: u64,
}

/// 文本调用重试预算。
pub enum TextRetryBudget {
    Legacy(Budget),
    Recorded(TextBudgetSnapshot),
}

impl From<Budget> for TextRetryBudget {
    fn from(budget: Budget) -> Self {
        Self::Legacy(budget)
    }
}

impl TextRetryBudget {
    pub fn dispatch_deadline(
        &self,
        limits: KernelLimits,
        deadline: Instant,
    ) -> Result<Instant, ErrorCategory> {
        Ok(deadline.min(Instant::now() + limits.turn_timeout))
    }
}

/// 单个 Turn 的合法状态迁移。
#[derive(Debug)]
pub struct TurnMachine {
    pub turn_id: TurnId,
    pub state: TurnState,
    pub state_version: i64,
    pub budget: Budget,
    cancellation: CancellationToken,
    execution_claimed: AtomicBool,
}

impl TurnMachine {
    pub fn new(turn_id: TurnId, budget: Budget) -> Self {
        Self {
            turn_id,
            state: TurnState::Created,
            state_version: 0,
            budget,
            cancellation: CancellationToken::new(),
            execution_claimed: AtomicBool::new(false),
        }
    }

    pub fn consume_step(&mut self) -> Result<(), KernelError> {
        if self.budget.used_steps >= self.budget.max_steps {
            return Err(KernelError::BudgetExceeded);
        }
        self.budget.used_steps += 1;
        Ok(())
    }

    pub fn consume_tool_call(&mut self) -> Result<(), KernelError> {
        if self.budget.used_tool_calls >= self.budget.max_tool_calls {
            return Err(KernelError::BudgetExceeded);
        }
        self.budget.used_tool_calls += 1;
        Ok(())
    }

    pub fn claim_execution(&self) -> Option<Self> {
        if self.state != TurnState::Running || self.execution_claimed.swap(true, Ordering::AcqRel) {
            return None;
        }
        Some(Self {
            turn_id: self.turn_id.clone(),
            state: self.state,
            state_version: self.state_version,
            budget: self.budget,
            cancellation: self.cancellation.clone(),
            execution_claimed: AtomicBool::new(true),
        })
    }

    pub fn has_execution_claim(&self) -> bool {
        self.execution_claimed.load(Ordering::Acquire)
    }

    pub fn release_waiting_execution(&self) {
        if self.state == TurnState::WaitingApproval {
            self.execution_claimed.store(false, Ordering::Release);
        }
    }

    pub fn transition(&mut self, next: TurnState) -> Result<(), KernelError> {
        self.transition_path(&[next])
    }

    pub fn transition_path(&mut self, path: &[TurnState]) -> Result<(), KernelError> {
        let mut state = self.state;
        let mut state_version = self.state_version;
        for &next in path {
            if !allowed(state, next) {
                return Err(KernelError::InvalidTransition {
                    from: state,
                    to: next,
                });
            }
            state_version = state_version
                .checked_add(1)
                .ok_or(KernelError::StateVersionExhausted)?;
            state = next;
        }
        self.state = state;
        self.state_version = state_version;
        Ok(())
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub fn check_cancelled(&self) -> Result<(), KernelError> {
        if self.is_cancelled() {
            Err(KernelError::Cancelled)
        } else {
            Ok(())
        }
    }
}

fn allowed(from: TurnState, to: TurnState) -> bool {
    use TurnState::*;
    matches!(
        (from, to),
        (Created, Admitted)
            | (Admitted, Running)
            | (
                Running,
                Committing | WaitingApproval | Failed | Cancelled | Suspended | Reconcile
            )
            | (WaitingApproval, Running | Failed | Cancelled | Suspended)
            | (Committing, Completed | Failed | Cancelled | Suspended)
            | (Failed, Recovering)
            | (Cancelled, Recovering)
            | (Suspended, Recovering | WaitingApproval)
            | (Recovering, Running | Reconcile | Suspended | Failed)
            | (Reconcile, Running | Suspended | Failed)
    )
}

/// 检查点封存密钥。mock 只保存原始材料，不做签名。
#[derive(Clone)]
pub struct CheckpointSealKey([u8; 32]);

impl CheckpointSealKey {
    pub fn new(key: [u8; 32]) -> Self {
        Self(key)
    }

    /// 返回原始密钥材料，供宿主核对配置来源。
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// 等待审批时的校验绑定。
pub struct WaitingCheckpointBinding<'a> {
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub workspace_id: &'a str,
    pub subject_id: &'a str,
    pub waiting_version: i64,
}

/// 检查点编解码失败。
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum CheckpointError {
    #[error("checkpoint is invalid")]
    Invalid,
    #[error("checkpoint has expired")]
    Expired,
}

/// mock 检查点：只保留宿主核对审批所需的字段。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnCheckpoint(Box<CheckpointData>);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CheckpointData {
    approval_id: ApprovalId,
    approval_binding: Option<[u8; 32]>,
    expiry_seconds: Option<u64>,
    usage: KernelUsage,
    call: TextToolCall,
    turn_id: TurnId,
    session_id: Option<SessionId>,
    workspace_id: Option<WorkspaceId>,
    subject_id: SubjectId,
    pause_version: i64,
}

impl TurnCheckpoint {
    pub fn approval_id(&self) -> &ApprovalId {
        &self.0.approval_id
    }

    pub fn pending_tool_call(&self) -> &TextToolCall {
        &self.0.call
    }

    pub fn approval_binding(&self) -> Option<[u8; 32]> {
        self.0.approval_binding
    }

    pub fn approval_expiry_limit(&self) -> Option<u64> {
        self.0.expiry_seconds
    }

    pub fn bind_approval(&mut self, binding: [u8; 32]) {
        self.0.approval_binding = Some(binding);
    }

    pub fn usage(&self) -> KernelUsage {
        self.0.usage
    }

    /// mock 检查点序列化为 JSON；密钥只留在 API 形状里。
    pub fn encode(&self, _key: &CheckpointSealKey) -> Result<String, CheckpointError> {
        serde_json::to_string(&self.0).map_err(|_| CheckpointError::Invalid)
    }

    pub fn decode(key: &CheckpointSealKey, sealed: &str) -> Result<Self, CheckpointError> {
        let _ = key;
        serde_json::from_str(sealed)
            .map(|data| Self(Box::new(data)))
            .map_err(|_| CheckpointError::Invalid)
    }

    /// mock 只核对 Turn 身份和版本。
    pub fn validate_waiting(
        &self,
        turn: &TurnMachine,
        context: &KernelContext,
    ) -> Result<(), CheckpointError> {
        self.validate_owner(turn, context)
    }

    pub fn validate_resuming(
        &self,
        turn: &TurnMachine,
        context: &KernelContext,
    ) -> Result<(), CheckpointError> {
        self.validate_owner(turn, context)
    }

    fn validate_owner(
        &self,
        turn: &TurnMachine,
        context: &KernelContext,
    ) -> Result<(), CheckpointError> {
        if self.0.turn_id != turn.turn_id
            || context.call.turn_id.as_ref() != Some(&self.0.turn_id)
            || context.call.session_id != self.0.session_id
        {
            return Err(CheckpointError::Invalid);
        }
        Ok(())
    }

    /// 从封存内容恢复待审批标识，并核对等待版本绑定。
    pub fn waiting_runtime_approval_id(
        _key: &CheckpointSealKey,
        sealed: &str,
        binding: WaitingCheckpointBinding<'_>,
    ) -> Result<ApprovalId, CheckpointError> {
        let data: CheckpointData =
            serde_json::from_str(sealed).map_err(|_| CheckpointError::Invalid)?;
        check_binding(&data, &binding)?;
        Ok(data.approval_id)
    }

    /// mock 不提供绝对时限：等待中的审批不会因检查点过期而被回收。
    pub fn waiting_deadline(
        _key: &CheckpointSealKey,
        sealed: &str,
        binding: WaitingCheckpointBinding<'_>,
    ) -> Result<Option<Instant>, CheckpointError> {
        let data: CheckpointData =
            serde_json::from_str(sealed).map_err(|_| CheckpointError::Invalid)?;
        check_binding(&data, &binding)?;
        Ok(None)
    }

    /// 续期前核对封存内容确实对应这条审批。
    pub fn validate_renewal_candidate(
        _key: &CheckpointSealKey,
        sealed: &str,
        binding: WaitingCheckpointBinding<'_>,
        approval_id: &str,
    ) -> Result<(), CheckpointError> {
        let data: CheckpointData =
            serde_json::from_str(sealed).map_err(|_| CheckpointError::Invalid)?;
        check_binding(&data, &binding)?;
        if data.approval_id.as_str() != approval_id {
            return Err(CheckpointError::Invalid);
        }
        Ok(())
    }

    /// 续期只替换待审批标识，其余字段保持不变。
    pub fn renew_approval(
        &mut self,
        _active: &TurnMachine,
        _context: &KernelContext,
        proposed: ApprovalId,
    ) -> Result<(), CheckpointError> {
        self.0.approval_id = proposed;
        Ok(())
    }
}

/// 核对检查点与持久记录中的等待绑定。
fn check_binding(
    data: &CheckpointData,
    binding: &WaitingCheckpointBinding<'_>,
) -> Result<(), CheckpointError> {
    if data.turn_id.as_str() != binding.turn_id
        || data.session_id.as_ref().map(SessionId::as_str) != Some(binding.session_id)
        || data
            .workspace_id
            .as_ref()
            .map(WorkspaceId::as_str)
            .is_some_and(|id| id != binding.workspace_id)
        || data.subject_id.as_str() != binding.subject_id
        || data.pause_version != binding.waiting_version
    {
        return Err(CheckpointError::Invalid);
    }
    Ok(())
}

/// 执行内核。mock 版本不执行任何模型或工具调用。
pub struct Kernel<'a, P, G> {
    provider: &'a P,
    gateway: &'a G,
    model_runtime: Option<&'a dyn TurnModelRuntime>,
    model_observer: Option<&'a dyn ModelCallObserver>,
}

impl<'a, P: KernelModelProvider> Kernel<'a, P, EmptyToolGateway> {
    pub fn text_only(provider: &'a P) -> Self {
        Self::new(provider, &EmptyToolGateway)
    }
}

impl<'a, P: KernelModelProvider, G: KernelTextGateway> Kernel<'a, P, G> {
    pub fn new(provider: &'a P, gateway: &'a G) -> Self {
        Self {
            provider,
            gateway,
            model_runtime: None,
            model_observer: None,
        }
    }

    pub fn with_model_runtime(mut self, runtime: &'a dyn TurnModelRuntime) -> Self {
        self.model_runtime = Some(runtime);
        self
    }

    pub fn with_model_observer(mut self, observer: &'a dyn ModelCallObserver) -> Self {
        self.model_observer = Some(observer);
        self
    }

    pub fn approval_capability(
        &self,
        _checkpoint: &TurnCheckpoint,
        _context: &KernelContext,
    ) -> Option<(ApprovalCapability, TextProviderIdentity)> {
        None
    }

    pub async fn run_turn(
        &self,
        _turn: &mut TurnMachine,
        _input: KernelTurnInput,
        _context: &KernelContext,
    ) -> Result<KernelOutcome, KernelRunError> {
        Err(self.unavailable())
    }

    pub async fn retry_turn(
        &self,
        _turn: &mut TurnMachine,
        _input: KernelTurnInput,
        _context: &KernelContext,
        _budget: TextRetryBudget,
    ) -> Result<KernelOutcome, KernelRunError> {
        Err(self.unavailable())
    }

    pub async fn continue_turn(
        &self,
        _turn: &mut TurnMachine,
        _checkpoint: TurnCheckpoint,
        _context: &KernelContext,
    ) -> Result<KernelOutcome, KernelRunError> {
        Err(self.unavailable())
    }

    fn unavailable(&self) -> KernelRunError {
        let _ = (
            &self.provider,
            &self.gateway,
            self.model_runtime,
            self.model_observer,
        );
        KernelRunError::new(ErrorCategory::Unavailable, KernelUsage::default())
    }
}

impl<'a, P, G> fmt::Debug for Kernel<'a, P, G> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Kernel(mock)")
    }
}

/// 所选内核代次或其必需依赖已停止接纳。
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("agent kernel is unavailable")]
pub struct KernelUnavailable;

/// 已发布的内核服务。mock 只保留“是否可用”和一个恒为不可用的 Factory。
pub struct KernelService {
    generation: cordis_plugin_sdk::GenerationCancellation,
    policy: std::sync::Weak<dyn KernelPrerequisite>,
    storage: std::sync::Weak<dyn std::any::Any + Send + Sync>,
}

impl cordis_plugin_sdk::Service for KernelService {
    const NAME: &'static str = "codeagent.kernel";
}

impl KernelService {
    pub fn kernel<'a, P: KernelModelProvider, G: KernelTextGateway>(
        &self,
        provider: &'a P,
        gateway: &'a G,
    ) -> Result<Kernel<'a, P, G>, KernelUnavailable> {
        if !self.is_available() {
            return Err(KernelUnavailable);
        }
        Ok(Kernel::new(provider, gateway))
    }

    /// 代次、授权或持久化任一退役后都不再接纳新的执行。
    pub fn is_available(&self) -> bool {
        !self.generation.is_cancelled()
            && self
                .policy
                .upgrade()
                .is_some_and(|policy| policy.is_active())
            && self.storage.upgrade().is_some()
    }
}

/// 按授权和持久化服务声明依赖，发布 mock 内核。
pub struct KernelPlugin<P, S> {
    dependencies: std::marker::PhantomData<fn() -> (P, S)>,
}

impl<P, S> KernelPlugin<P, S> {
    pub const fn new() -> Self {
        Self {
            dependencies: std::marker::PhantomData,
        }
    }
}

impl<P, S> Default for KernelPlugin<P, S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P, S> cordis_plugin_sdk::Plugin for KernelPlugin<P, S>
where
    P: cordis_plugin_sdk::Service + KernelPrerequisite,
    S: cordis_plugin_sdk::Service,
{
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        KernelService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &()) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
            .require::<P>()
            .require::<S>()
    }

    async fn apply(
        &self,
        context: cordis_plugin_sdk::PluginRunContext,
        (): &(),
    ) -> Result<(), std::io::Error> {
        let policy = context
            .service_snapshot::<P>()
            .map_err(std::io::Error::other)?;
        let storage = context
            .service_snapshot::<S>()
            .map_err(std::io::Error::other)?;
        let policy: std::sync::Arc<dyn KernelPrerequisite> = policy;
        let storage: std::sync::Arc<dyn std::any::Any + Send + Sync> = storage;
        context
            .provide(std::sync::Arc::new(KernelService {
                generation: context.cancellation(),
                policy: std::sync::Arc::downgrade(&policy),
                storage: std::sync::Arc::downgrade(&storage),
            }))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}
