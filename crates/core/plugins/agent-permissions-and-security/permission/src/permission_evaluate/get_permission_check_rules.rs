//! 获取本次权限判断要执行的可选检查项，不执行权限判断。
use crate::contracts::permission::*;
use std::sync::Arc;

/// 获取已接入的检查项，缺少必需检查项时返回错误。
/// 权限核心只依赖通用接口，不要求安装具体的权限规则组件。
pub async fn get_permission_check_rules(
    policies: &dyn GetPermissionCheckRules,
    required: &[String],
) -> Result<Vec<Arc<dyn PermissionPolicy>>, PermissionError> {
    let policies = policies.get_permission_check_rules().await?;
    for id in required {
        if !policies.iter().any(|p| p.descriptor().policy_id == *id) {
            return Err(PermissionError::PolicyUnavailable(id.clone()));
        }
    }
    // 没有接入检查项时返回空列表。
    Ok(policies)
}
