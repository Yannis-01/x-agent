use super::*;
use std::sync::Arc;

/// Generic policy identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyDescriptor {
    /// Unique business identifier.
    pub policy_id: String,
}

/// 某个策略为本次权限检查固定下来的业务数据视图。
/// 例如规则策略提供一整套确定版本的规则，并通过 evaluate 检查本次请求。
pub trait PolicySnapshot: Send + Sync {
    /// 使用这份快照中的数据进行判断，避免混入稍后更新的数据。
    fn evaluate<'a>(&'a self, eval: &'a Evaluation) -> PermissionFuture<'a, VoteWithReason>;
}

/// 可选判断策略的统一接口；规则模块通过实现它接入权限编排。
pub trait PermissionPolicy: Send + Sync {
    /// Business descriptor.
    fn descriptor(&self) -> PolicyDescriptor;
    /// 为指定主体/工作区/会话取得本次检查所需的完整策略数据快照。
    fn snapshot<'a>(
        &'a self,
        scope: &'a EvaluationScope,
    ) -> PermissionFuture<'a, Arc<dyn PolicySnapshot>>;
}

/// Query currently available generic contributions.
pub trait GetPermissionCheckRules: Send + Sync {
    /// Current callable policies.
    fn get_permission_check_rules(&self) -> PermissionFuture<'_, Vec<Arc<dyn PermissionPolicy>>>;
}
