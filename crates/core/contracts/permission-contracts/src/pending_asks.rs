//! 待审批权限请求的跨插件查询契约。
//!
//! 审批插件实现 [`CountPendingPermissionAsks`] 并发布 [`PendingPermissionAsksService`]；
//! 消费方（例如 Agent Runtime）只依赖本 crate，经 Cordis 服务引用查询，不依赖审批插件的实现。

use crate::BoxFuture;
use cordis_plugin_sdk::Service;
use std::sync::Arc;

/// 按会话统计仍在等待用户决定的权限请求数量。
pub trait CountPendingPermissionAsks: Send + Sync {
    /// 返回会话下所有主体与工作区的待审批数量，不受分页限制；
    /// 已回复、取消或到期的请求不计入，没有待办时返回 0。
    fn count_pending_permission_asks(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<usize, PendingAsksError>>;
}

/// 待审批计数查询失败的原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingAsksError {
    /// 审批存储当前不可用；载荷是供调用方记录的原因。
    Unavailable(String),
}

/// 审批插件发布的待审批计数服务槽。
pub struct PendingPermissionAsksService(Arc<dyn CountPendingPermissionAsks>);

impl PendingPermissionAsksService {
    /// 用审批插件的端口实现构造服务。
    pub fn new(backend: Arc<dyn CountPendingPermissionAsks>) -> Self {
        Self(backend)
    }
}

impl Service for PendingPermissionAsksService {
    const NAME: &'static str = "codeagent.approval.pending_asks";
}

impl CountPendingPermissionAsks for PendingPermissionAsksService {
    fn count_pending_permission_asks(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<usize, PendingAsksError>> {
        self.0.count_pending_permission_asks(session_id)
    }
}
