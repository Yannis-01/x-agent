//! 获取本次权限判断要执行的可选检查规则数据，不执行权限判断。
use permission_approval_contracts::permission::*;
use std::sync::Arc;

/// 获取规则等可选检查项为本次判断准备好的数据，缺少必需检查项时返回错误。
/// 权限核心只依赖通用接口，不要求安装具体的权限规则组件。
pub async fn get_permission_check_rules(
    policies: &dyn GetPermissionCheckRules,
    scope: &EvaluationScope,
    required: &[String],
) -> Result<Vec<Arc<dyn PolicySnapshot>>, PermissionError> {
    let policies = policies.get_permission_check_rules().await?;
    for id in required {
        if !policies.iter().any(|p| p.descriptor().policy_id == *id) {
            return Err(PermissionError::PolicyUnavailable(id.clone()));
        }
    }
    let mut permission_check_rules = Vec::new();
    permission_check_rules
        .try_reserve(policies.len())
        .map_err(|e| PermissionError::StoreFailure(e.to_string()))?;
    // 各检查项自行固定本次使用的数据；没有接入检查项时返回空列表。
    for policy in policies {
        permission_check_rules.push(policy.snapshot(scope).await?);
    }
    Ok(permission_check_rules)
}
