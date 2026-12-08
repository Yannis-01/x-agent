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

/// 没有生成解释的原因；只表示类别，不携带模型原文。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionExplainFailure {
    /// 配置里没有开启审批风险解释。
    Disabled,
    /// 无法读取配置，不能判断功能是否开启。
    SettingsUnavailable,
    /// 审批请求不存在。
    RequestNotFound,
    /// 审批服务暂时不能查询。
    ApprovalUnavailable,
    /// 模型服务缺失，或无法准备模型请求。
    ModelUnavailable,
    /// 模型调用返回错误。
    ModelFailed,
    /// 模型调用超过等待上限。
    Timeout,
    /// 模型回复不是可用的解释。
    InvalidResponse,
    /// 未预期的内部错误。
    Internal,
}

impl PermissionExplainFailure {
    /// 返回给接口使用的固定原因字符串。
    pub fn code(self) -> &'static str {
        match self {
            Self::Disabled => "permission.explain.disabled",
            Self::SettingsUnavailable => "permission.explain.settings_unavailable",
            Self::RequestNotFound => "permission.explain.request_not_found",
            Self::ApprovalUnavailable => "permission.explain.approval_unavailable",
            Self::ModelUnavailable => "permission.explain.model_unavailable",
            Self::ModelFailed => "permission.explain.model_failed",
            Self::Timeout => "permission.explain.timeout",
            Self::InvalidResponse => "permission.explain.invalid_response",
            Self::Internal => "permission.explain.internal_error",
        }
    }
}

/// 解释请求的业务结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PermissionExplainOutcome {
    /// 已生成解释。
    Generated(PermissionExplanation),
    /// 没有生成解释及原因。
    Unavailable(PermissionExplainFailure),
}

/// 生成审批风险解释。
pub trait ExplainPermission: Send + Sync {
    /// 按请求 ID 生成解释；没有生成时给出原因类别。
    fn explain_permission<'a>(
        &'a self,
        request_id: &'a str,
    ) -> PermissionFuture<'a, PermissionExplainOutcome>;
}
