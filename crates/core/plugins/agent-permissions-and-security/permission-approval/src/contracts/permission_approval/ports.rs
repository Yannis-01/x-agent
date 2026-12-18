use super::*;
use std::{future::Future, pin::Pin, sync::Arc};

/// Object-safe asynchronous approval operation.
pub type ApprovalFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ApprovalError>> + Send + 'a>>;

/// 列表接口默认返回的待审批请求数量上限。
pub const DEFAULT_PENDING_PAGE_SIZE: usize = 100;

/// Public independent approval business service.
pub trait ManagePermissionApproval: Send + Sync {
    /// Create a request or return its retained semantic equivalent.
    fn create_permission_ask(
        &self,
        request: CreateAskRequest,
    ) -> ApprovalFuture<'_, CreateAskReceipt>;
    /// Read the current record.
    fn get_permission_ask(&self, id: String) -> ApprovalFuture<'_, AskRequestView>;
    /// 按会话范围列出待审批请求。
    fn get_pending_permission_asks(
        &self,
        query: PendingAskQuery,
    ) -> ApprovalFuture<'_, PendingAskPage>;
    /// 按 session ID 统计所有主体和工作区下仍在等待用户决定的 ask 数量。
    /// 不受分页限制；已回复、取消或到期的请求不计入，无待办时返回 0。
    /// 空 session ID 返回 InvalidRequest。调用权限由宿主控制。
    fn count_pending_permission_asks(&self, session_id: String) -> ApprovalFuture<'_, usize>;
    /// Submit or replay a user decision.
    fn reply_permission_approval(&self, command: ReplyAsk) -> ApprovalFuture<'_, ReplyReceipt>;
    /// SDK HTTP 接口 permission.list：返回全部待审批请求，字段与接口规格一致。
    /// directory 和 workspace 目前只是兼容字段。
    fn list_pending_permissions(
        &self,
        q: ListPendingPermissionsQuery,
    ) -> ApprovalFuture<'_, PendingPermissions>;
    /// SDK HTTP 接口 permission.reply：允许一次、始终允许或拒绝。
    /// 首次决定与同一决定的幂等重试返回 true。相反决定或变更已提交的回复返回冲突。
    /// 请求不存在返回 NotFound，请求已取消或过期返回 Gone。
    fn reply_permission(&self, command: ReplyPermission) -> ApprovalFuture<'_, bool> {
        Box::pin(async move {
            // Replay and finalization must be decided in the same transaction.
            // Reading the terminal state first would accept an opposite decision.
            let choice = command.reply.unwrap_or(ReplyChoice::Reject);
            self.reply_permission_approval(ReplyAsk {
                request_id: command.request_id,
                command_id: format!("sdk.reply:{choice:?}"),
                choice,
                message: command.message,
            })
            .await
            .map(|_| true)
            .map_err(|err| match err {
                ApprovalError::AlreadyFinalized(
                    state @ (AskState::Cancelled | AskState::Expired),
                ) => ApprovalError::Gone(state),
                other => other,
            })
        })
    }
    /// Observe until the request and any effect are complete.
    fn wait_permission_approval(&self, id: String) -> ApprovalFuture<'_, AskResolution>;
    /// Cancel one Pending request.
    fn cancel_permission_ask(&self, command: CancelAsk) -> ApprovalFuture<'_, CancelReceipt>;
    /// 取消某个会话范围内的待审批请求。
    fn cancel_scope_permission_asks(
        &self,
        scope: AskScope,
    ) -> ApprovalFuture<'_, CancelScopeReceipt>;
}

/// Clock is read inside business storage transactions.
pub trait ApprovalClock: Send + Sync {
    /// Monotonic milliseconds from an arbitrary fixed origin.
    fn monotonic_ms(&self) -> u64;
    /// Wall-clock milliseconds for display.
    fn wall_ms(&self) -> u64;
}

/// Injected random business ID source.
pub trait AskIdSource: Send + Sync {
    /// Generate a non-repeating unpredictable request ID or fail explicitly.
    fn next_id(&self) -> Result<String, ApprovalError>;
}

/// Internal record includes immutable creation input and monotonic deadlines.
#[derive(Clone, Debug)]
pub struct AskRecord {
    /// Current observable business state.
    pub view: AskRequestView,
    /// Original semantic creation request.
    pub creation: CreateAskRequest,
    /// Monotonic request deadline.
    pub deadline_mono: u64,
    /// Effect processing deadline once accepted.
    pub effect_deadline_mono: Option<u64>,
    /// Retention origin once all work ends.
    pub completed_mono: Option<u64>,
}

/// Internal atomic decision input.
#[derive(Clone, Debug)]
pub enum AskCommand {
    /// User reply and preflighted effect availability.
    Reply(ReplyAsk, EffectPreparation),
    /// Applicant cancellation.
    Cancel(CancelAsk),
    /// Business deadline processing.
    Expire,
}

/// Effect acceptance branch; stored records contain no runtime handles.
#[derive(Clone, Debug)]
pub enum EffectPreparation {
    /// Validated plan can be processed.
    Queue,
    /// Known unavailable before any effect starts.
    NotApplied(String),
    /// No effect needed for this choice.
    None,
}

/// Atomic creation input.
#[derive(Clone, Debug)]
pub struct StoreCreate {
    /// Proposed random ID.
    pub id: String,
    /// Original semantic input.
    pub request: CreateAskRequest,
    /// Whether Always was validated.
    pub allow_always: bool,
}

/// A uniquely claimed effect record.
#[derive(Clone, Debug)]
pub struct ClaimedEffect {
    /// Request identity.
    pub request_id: String,
    /// Stable business idempotency key.
    pub effect_id: String,
    /// Frozen validated plan.
    pub plan: ValidatedEffectPlan,
    /// Monotonic processing deadline.
    pub deadline_mono: u64,
}

/// Backend-owned observation; no Tokio type leaks into the contract.
pub trait AskObservation: Send {
    /// Latest complete record.
    fn latest(&self) -> Arc<AskRecord>;
    /// Wait for a business revision after the supplied version.
    fn changed(&mut self, observed: u64) -> ApprovalFuture<'_, Arc<AskRecord>>;
}

/// Replaceable backend preserving decision, job, idempotency and observation atomicity.
/// Facts accompany domain errors too, because expiry may commit before rejecting a new reply.
pub struct StoreOutcome<T> {
    /// Domain result after any committed maintenance transitions.
    pub result: Result<T, ApprovalError>,
    /// Committed facts for the permission_approval to project after releasing storage locks.
    pub events: Vec<ApprovalEvent>,
}

/// Replaceable atomic approval backend.
pub trait ApprovalStore: Send + Sync {
    /// 按条件列出全部待审批请求；三个条件都可选，同时给出时取交集。默认实现返回空列表。
    fn list_pending(
        &self,
        session: Option<&str>,
        workspace: Option<&str>,
        directory: Option<&std::path::Path>,
    ) -> ApprovalFuture<'_, StoreOutcome<Vec<AskRequestView>>> {
        let _ = (session, workspace, directory);
        Box::pin(async move {
            Ok(StoreOutcome {
                result: Ok(Vec::new()),
                events: Vec::new(),
            })
        })
    }
    /// Look up retained semantic creation before validating new handler availability.
    fn lookup_creation(&self, request: &CreateAskRequest) -> ApprovalFuture<'_, Option<AskRecord>>;
    /// Atomically insert or replay a semantic equivalent.
    fn create_if_absent(
        &self,
        command: StoreCreate,
    ) -> ApprovalFuture<'_, StoreOutcome<CreateAskReceipt>>;
    /// Read and apply due-request expiry.
    fn get(&self, id: String) -> ApprovalFuture<'_, StoreOutcome<AskRecord>>;
    /// Read an exact-scope pending page.
    fn get_pending_permission_asks(
        &self,
        query: PendingAskQuery,
    ) -> ApprovalFuture<'_, StoreOutcome<PendingAskPage>>;
    /// 在同一事务中处理到期请求并统计指定 session 的 Pending 数量，不受分页限制。
    fn count_pending_permission_asks(
        &self,
        session_id: String,
    ) -> ApprovalFuture<'_, StoreOutcome<usize>>;
    /// Deduplicate and atomically decide a request.
    fn transition(
        &self,
        id: String,
        command: AskCommand,
    ) -> ApprovalFuture<'_, StoreOutcome<ReplyReceipt>>;
    /// Atomically read and subscribe.
    fn observe(&self, id: String) -> ApprovalFuture<'_, StoreOutcome<Box<dyn AskObservation>>>;
    /// Atomically claim one unstarted effect for a request.
    fn claim_effect(&self, id: String) -> ApprovalFuture<'_, StoreOutcome<Option<ClaimedEffect>>>;
    /// List business jobs still waiting to start; wakeups are only hints.
    fn pending_effects(&self) -> ApprovalFuture<'_, Vec<String>>;
    /// Archive the claimed effect's actual result.
    fn complete_effect(
        &self,
        claim: ClaimedEffect,
        result: EffectApplyOutcome,
    ) -> ApprovalFuture<'_, StoreOutcome<AskRequestView>>;
    /// Expire due business records and collect retained completions.
    fn collect(&self) -> ApprovalFuture<'_, StoreOutcome<()>>;
    /// Cancel pending business requests, optionally limited to one scope.
    /// `cause` 是引起级联取消的请求 ID；普通批量取消传 None。
    fn close_pending(
        &self,
        scope: Option<AskScope>,
        cause: Option<String>,
    ) -> ApprovalFuture<'_, StoreOutcome<CancelScopeReceipt>>;
}

/// Factory allows later replacement without instance identity in business data.
pub trait ApprovalStoreFactory: Send + Sync {
    /// Open a backend; the default implementation creates an empty memory store.
    fn open(&self) -> ApprovalFuture<'_, Arc<dyn ApprovalStore>>;
}

/// Recorded business facts for external projections.
#[derive(Clone, Debug)]
pub enum ApprovalEvent {
    /// New request.
    Asked(AskRequestView),
    /// First terminal decision.
    Resolved(AskRequestView),
    /// Long-term authorization finished.
    EffectResolved(AskRequestView),
}

/// Event delivery cannot roll back the record.
pub trait ApprovalEventSink: Send + Sync {
    /// Best-effort delivery of a committed business fact.
    fn publish(&self, event: ApprovalEvent);
}
