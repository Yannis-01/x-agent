//! Ask 插件的公开服务入口：把请求管理方法转发给业务实现。
//! 外部通过服务方法创建请求和提交回复，状态事件用于通知已发生的变化。
use crate::permission_approval::*;
use cordis_rs::Service;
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
    fn create_permission_ask(
        &self,
        a: ApprovalAccess,
        r: CreateAskRequest,
    ) -> ApprovalFuture<'_, CreateAskReceipt> {
        // 接收创建请求后进入协调器：校验、判重、保存，再返回创建回执。
        self.0.create_permission_ask(a, r)
    }
    fn get_permission_ask(
        &self,
        a: ApprovalAccess,
        id: String,
    ) -> ApprovalFuture<'_, AskRequestView> {
        self.0.get_permission_ask(a, id)
    }
    fn get_pending_permission_asks(
        &self,
        a: ApprovalAccess,
        q: PendingAskQuery,
    ) -> ApprovalFuture<'_, PendingAskPage> {
        self.0.get_pending_permission_asks(a, q)
    }
    /// 列出全部待审批请求，转发给业务实现。
    fn list_pending_permissions(
        &self,
        a: ApprovalAccess,
        q: ListPendingPermissionsQuery,
    ) -> ApprovalFuture<'_, PendingPermissions> {
        self.0.list_pending_permissions(a, q)
    }
    fn reply_permission_approval(
        &self,
        a: ApprovalAccess,
        r: ReplyAsk,
    ) -> ApprovalFuture<'_, ReplyReceipt> {
        // 回复由协调器处理 Once / Always / Reject 及状态竞争。
        self.0.reply_permission_approval(a, r)
    }
    fn wait_permission_approval(
        &self,
        a: ApprovalAccess,
        id: String,
    ) -> ApprovalFuture<'_, AskResolution> {
        self.0.wait_permission_approval(a, id)
    }
    fn cancel_permission_ask(
        &self,
        a: ApprovalAccess,
        c: CancelAsk,
    ) -> ApprovalFuture<'_, CancelReceipt> {
        self.0.cancel_permission_ask(a, c)
    }
    fn cancel_scope_permission_asks(
        &self,
        a: ApprovalAccess,
        s: AskScope,
    ) -> ApprovalFuture<'_, CancelScopeReceipt> {
        self.0.cancel_scope_permission_asks(a, s)
    }
}
