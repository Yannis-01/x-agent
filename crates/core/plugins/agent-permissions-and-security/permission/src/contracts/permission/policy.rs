use super::*;
use std::sync::Arc;

/// Generic policy identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyDescriptor {
    /// Unique business identifier.
    pub policy_id: String,
}

/// 可选判断策略的统一接口；规则模块通过实现它接入权限编排。
pub trait PermissionPolicy: Send + Sync {
    /// Business descriptor.
    fn descriptor(&self) -> PolicyDescriptor;
    /// 使用这个会话当前的数据判断本次请求；同一次权限判断里可能被调用多次。
    fn evaluate<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, VoteWithReason>;
}

/// Query currently available generic contributions.
pub trait GetPermissionCheckRules: Send + Sync {
    /// Current callable policies.
    fn get_permission_check_rules(&self) -> PermissionFuture<'_, Vec<Arc<dyn PermissionPolicy>>>;
}
