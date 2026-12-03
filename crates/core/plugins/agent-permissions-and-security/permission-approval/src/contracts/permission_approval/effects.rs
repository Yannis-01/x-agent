use super::{ApprovalFuture, CreateAskRequest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::Arc};

/// Frozen business plan; contains no plugin publication identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AlwaysAuthorizationPlan {
    /// Business handler identifier.
    pub handler_id: String,
    /// Format that the current handler must support.
    pub plan_schema: String,
    /// Immutable server-supplied authorization data.
    pub parameters: Value,
    /// User-visible authorization scope.
    pub authorization_summary: String,
}

/// Validated plans retain the original immutable semantics.
pub type ValidatedEffectPlan = AlwaysAuthorizationPlan;

/// Descriptor used to check business compatibility.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalEffectDescriptor {
    /// Business handler name.
    pub handler_id: String,
    /// Supported plan format.
    pub plan_schema: String,
}

/// Completion differs from the request's single-call approval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AlwaysEffectState {
    /// No long-term effect requested.
    NotRequested,
    /// Accepted and awaiting actual completion.
    Pending,
    /// Business commit confirmed.
    Applied {
        /// Backend's business receipt.
        business_receipt: Value,
    },
    /// Business commit confirmed absent.
    NotApplied {
        /// Explanation.
        reason: String,
    },
    /// Local work ended but external commit outcome cannot be established.
    OutcomeUnknown {
        /// Explanation.
        reason: String,
    },
}

/// Result returned by a business handler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EffectApplyOutcome {
    /// Confirmed committed.
    Applied(Value),
    /// Confirmed not committed.
    NotApplied(String),
    /// Unknown business outcome after local work ended.
    OutcomeUnknown(String),
}

/// Cooperative cancellation supplied by a host or Cordis adapter.
pub trait EffectCancellation: Send + Sync {
    /// Current cancellation flag.
    fn is_cancelled(&self) -> bool;
    /// Complete once cancellation is signalled.
    fn cancelled(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// Shareable business cancellation signal.
pub type EffectSignal = Arc<dyn EffectCancellation>;

/// Optional authorization strategy; the generic approval core knows no rule types.
pub trait ApprovalEffectHandler: Send + Sync {
    /// Identity and supported business format.
    fn descriptor(&self) -> ApprovalEffectDescriptor;
    /// Validate without applying any effect.
    fn validate<'a>(
        &'a self,
        plan: &'a AlwaysAuthorizationPlan,
        request: &'a CreateAskRequest,
    ) -> ApprovalFuture<'a, ValidatedEffectPlan>;
    /// Apply or replay the same effect ID and immutable plan.
    fn apply<'a>(
        &'a self,
        effect_id: String,
        plan: &'a ValidatedEffectPlan,
        signal: EffectSignal,
    ) -> ApprovalFuture<'a, EffectApplyOutcome>;
}

/// Business query view backed by Cordis contributions.
pub trait GetPermissionApprovalHandler: Send + Sync {
    /// Current handler descriptors.
    fn get_permission_approval_handlers(&self)
    -> ApprovalFuture<'_, Vec<ApprovalEffectDescriptor>>;
    /// Resolve a current handler.
    fn get_permission_approval_handler<'a>(
        &'a self,
        id: &'a str,
    ) -> ApprovalFuture<'a, Arc<dyn ApprovalEffectHandler>>;
}
