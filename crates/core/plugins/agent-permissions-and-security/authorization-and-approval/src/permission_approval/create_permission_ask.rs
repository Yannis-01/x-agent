//! 创建询问用户的权限请求：校验、重试判重和原子保存。
use super::{PermissionApproval, check_permission_approval_plan::check_permission_approval_plan};
use permission_approval_contracts::permission_approval::*;

pub(super) async fn create_permission_ask(
    permission_approval: &PermissionApproval,
    access: ApprovalAccess,
    request: CreateAskRequest,
) -> Result<CreateAskReceipt, ApprovalError> {
    // 1. 检查可信访问范围、请求身份、展示大小和超时配置。
    permission_approval.validate_request(&access, &request)?;
    // 2. 先查同一语义的旧请求，重试直接复用，避免重复创建。
    if let Some(old) = permission_approval.store.lookup_creation(&request).await? {
        match permission_approval.read(&access, old.view.id).await {
            Ok(old) => {
                return Ok(CreateAskReceipt {
                    request: old.view,
                    created: false,
                });
            }
            Err(ApprovalError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    // 3. 只校验长期授权计划是否可提供给用户；此时不会执行授权。
    let allow_always = if let Some(plan) = &request.always_plan {
        match permission_approval
            .handlers
            .get_permission_approval_handler(&plan.handler_id)
            .await
        {
            Ok(handler) if check_permission_approval_plan(handler.as_ref(), plan) => handler
                .validate(plan, &request)
                .await
                .is_ok_and(|validated| validated == *plan),
            _ => false,
        }
    } else {
        false
    };
    // 4. 为新请求生成 ID；最终仍由 Store 原子判重并提交记录。
    let id = permission_approval.ids.next_id()?;
    if id.trim().is_empty() {
        return Err(ApprovalError::RandomnessUnavailable);
    }
    permission_approval.project(
        permission_approval
            .store
            .create_if_absent(StoreCreate {
                id,
                request,
                allow_always,
            })
            .await?,
    )
}
