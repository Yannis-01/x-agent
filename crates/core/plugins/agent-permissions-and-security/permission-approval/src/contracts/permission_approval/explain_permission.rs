//! SDK HTTP 接口 permission.explain：对一次审批请求生成风险解释。
use codeagent_plugin_permission::contracts::permission::PermissionFuture;
use serde::{Deserialize, Serialize};

/// 操作的风险等级。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum PermissionRisk {
    /// 低风险。
    Low,
    /// 中风险。
    Medium,
    /// 高风险。
    High,
}

/// 一条审批风险解释。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PermissionExplanation {
    /// 这个操作会做什么。
    pub text: String,
    /// 风险等级。
    pub risk: PermissionRisk,
    /// 风险说明。
    #[serde(rename = "riskDesc")]
    pub risk_desc: String,
}

/// 生成审批风险解释。
/// TODO(权限解释接入)：实现需要调用小模型，并受 permissionExplainerEnabled 配置项控制，
/// 模型服务的调用方式确认后再提供实现；功能关闭或请求不存在时返回 None。
pub trait ExplainPermission: Send + Sync {
    /// 按请求 ID 生成解释；失败、功能关闭或请求不存在时返回 None。
    fn explain_permission<'a>(
        &'a self,
        request_id: &'a str,
    ) -> PermissionFuture<'a, Option<PermissionExplanation>>;
}
