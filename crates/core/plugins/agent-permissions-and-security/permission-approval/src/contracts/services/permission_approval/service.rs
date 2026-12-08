//! Ask 插件的公开服务入口：把请求管理方法转发给业务实现。
//! 外部通过服务方法创建请求和提交回复，状态事件用于通知已发生的变化。
use crate::contracts::permission_approval::*;
use cordis_plugin_sdk::Service;
use permission_contracts::{
    BoxFuture as PendingAsksFuture, CountPendingPermissionAsks, PendingAsksError,
};
use std::sync::Arc;

/// 我们定义的 Cordis 服务包装类型，内部持有实现 ManagePermissionApproval 的协调器。
/// 它只提供公开调用入口，具体状态逻辑由后端完成。
pub struct PermissionApprovalService(Arc<dyn ManagePermissionApproval>);
impl PermissionApprovalService {
    /// Wrap request management without exposing an unguarded backend.
    pub fn new(backend: Arc<dyn ManagePermissionApproval>) -> Self {
        Self(backend)
    }
}
impl Service for PermissionApprovalService {
    const NAME: &'static str = "codeagent.approval.ask";
}
impl ManagePermissionApproval for PermissionApprovalService {
    fn create_permission_ask(&self, r: CreateAskRequest) -> ApprovalFuture<'_, CreateAskReceipt> {
        // 接收创建请求后进入协调器：校验、判重、保存，再返回创建回执。
        self.0.create_permission_ask(r)
    }
    fn get_permission_ask(&self, id: String) -> ApprovalFuture<'_, AskRequestView> {
        self.0.get_permission_ask(id)
    }
    fn get_pending_permission_asks(
        &self,
        q: PendingAskQuery,
    ) -> ApprovalFuture<'_, PendingAskPage> {
        self.0.get_pending_permission_asks(q)
    }
    fn count_pending_permission_asks(&self, session_id: String) -> ApprovalFuture<'_, usize> {
        self.0.count_pending_permission_asks(session_id)
    }
    /// 列出全部待审批请求，转发给业务实现。
    fn list_pending_permissions(
        &self,
        q: ListPendingPermissionsQuery,
    ) -> ApprovalFuture<'_, PendingPermissions> {
        self.0.list_pending_permissions(q)
    }
    fn reply_permission_approval(&self, r: ReplyAsk) -> ApprovalFuture<'_, ReplyReceipt> {
        // 回复由协调器处理 Once / Always / Reject 及状态竞争。
        self.0.reply_permission_approval(r)
    }
    fn wait_permission_approval(&self, id: String) -> ApprovalFuture<'_, AskResolution> {
        self.0.wait_permission_approval(id)
    }
    fn cancel_permission_ask(&self, c: CancelAsk) -> ApprovalFuture<'_, CancelReceipt> {
        self.0.cancel_permission_ask(c)
    }
    fn cancel_scope_permission_asks(&self, s: AskScope) -> ApprovalFuture<'_, CancelScopeReceipt> {
        self.0.cancel_scope_permission_asks(s)
    }
}
/// 把审批后端的待审批计数转换成共享契约里的错误类型，供 Agent Runtime 查询等待是否结束。
impl CountPendingPermissionAsks for PermissionApprovalService {
    fn count_pending_permission_asks(
        &self,
        session_id: String,
    ) -> PendingAsksFuture<'_, Result<usize, PendingAsksError>> {
        Box::pin(async move {
            ManagePermissionApproval::count_pending_permission_asks(&*self.0, session_id)
                .await
                .map_err(|error| PendingAsksError::Unavailable(error.to_string()))
        })
    }
}
