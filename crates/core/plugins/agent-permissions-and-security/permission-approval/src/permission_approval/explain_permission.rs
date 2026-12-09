//! SDK HTTP 接口 permission.explain：调用模型，对一次待审批的操作生成风险解释。
use crate::contracts::permission_approval::{
    ExplainPermission, ManagePermissionApproval, PermissionExplainFailure,
    PermissionExplainOutcome, PermissionExplanation, PermissionRisk,
};
use crate::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission::contracts::permission::PermissionFuture;
use codeagent_plugin_permission::permission_evaluate::complete_model_text::{
    CompleteModelText, ModelTextError,
};
use codeagent_plugin_permission::permission_evaluate::config::ReadPermissionSettings;
use serde_json::Value;
use std::sync::Arc;

const SYSTEM_PROMPT: &str = "你是操作风险解释器。用户会给出 AI 助手准备执行的一次工具调用。\
说明这个操作会做什么、可能出什么问题，并给出风险等级。\
只输出一个 JSON 对象，不要输出其他内容，格式：\
{\"explanation\":\"这个操作会做什么\",\"reasoning\":\"为什么需要执行\",\"risk\":\"LOW\"}\
其中 risk 只能是 LOW、MEDIUM、HIGH 之一。";

/// 从模型的回复里取出风险解释；回复不是约定格式时返回 None。
pub fn parse_explanation(text: &str) -> Option<PermissionExplanation> {
    let value: Value = serde_json::from_str(text.trim()).ok()?;
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let risk = match value
        .get("risk")
        .and_then(Value::as_str)?
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "LOW" => PermissionRisk::Low,
        "MEDIUM" => PermissionRisk::Medium,
        "HIGH" => PermissionRisk::High,
        _ => return None,
    };
    let explanation = text("explanation")?;
    if explanation.trim().is_empty() {
        return None;
    }
    Some(PermissionExplanation {
        text: explanation,
        risk,
        risk_desc: text("reasoning").unwrap_or_default(),
    })
}

/// 用模型生成风险解释。
pub struct ModelPermissionExplainer {
    approval: cordis_plugin_sdk::Context,
    completion: Arc<dyn CompleteModelText>,
    // 读取配置开关 permissionExplainerEnabled。
    settings: Arc<dyn ReadPermissionSettings>,
}

impl ModelPermissionExplainer {
    /// 使用解释组件所在的上下文、生成文本的入口和配置读取入口创建。
    pub fn new(
        approval: cordis_plugin_sdk::Context,
        completion: Arc<dyn CompleteModelText>,
        settings: Arc<dyn ReadPermissionSettings>,
    ) -> Self {
        Self {
            approval,
            completion,
            settings,
        }
    }

    /// 读取功能开关；读取失败时不能当作已关闭。
    async fn enabled(&self) -> Result<bool, PermissionExplainFailure> {
        self.settings
            .read_permission_settings(None)
            .await
            .map(|settings| settings.explainer_enabled)
            .map_err(|_| PermissionExplainFailure::SettingsUnavailable)
    }

    /// 查询待审批请求，区分请求不存在和审批服务暂时不可用。
    async fn request(
        &self,
        request_id: String,
    ) -> Result<(Value, Option<String>), PermissionExplainFailure> {
        let service = self
            .approval
            .get::<PermissionApprovalService>()
            .map_err(|_| PermissionExplainFailure::ApprovalUnavailable)?;
        let view = service
            .call_async(
                move |service, _| async move { service.get_permission_ask(request_id).await },
            )
            .await
            .map_err(|_| PermissionExplainFailure::ApprovalUnavailable)?;
        match view {
            Ok(view) => Ok((view.presentation.details, view.scope.session)),
            Err(crate::contracts::permission_approval::ApprovalError::NotFound) => {
                Err(PermissionExplainFailure::RequestNotFound)
            }
            Err(_) => Err(PermissionExplainFailure::ApprovalUnavailable),
        }
    }

    fn completion_failure(error: ModelTextError) -> PermissionExplainFailure {
        match error {
            ModelTextError::Unavailable { .. } | ModelTextError::EmptyResponse => {
                PermissionExplainFailure::ModelUnavailable
            }
            ModelTextError::Failed => PermissionExplainFailure::ModelFailed,
            ModelTextError::Timeout => PermissionExplainFailure::Timeout,
        }
    }
}

impl ExplainPermission for ModelPermissionExplainer {
    fn explain_permission<'a>(
        &'a self,
        request_id: &'a str,
    ) -> PermissionFuture<'a, PermissionExplainOutcome> {
        Box::pin(async move {
            let unavailable = |failure| Ok(PermissionExplainOutcome::Unavailable(failure));
            match self.enabled().await {
                Ok(true) => {}
                Ok(false) => return unavailable(PermissionExplainFailure::Disabled),
                Err(failure) => return unavailable(failure),
            }
            let (details, session) = match self.request(request_id.to_owned()).await {
                Ok(found) => found,
                Err(failure) => return unavailable(failure),
            };
            let tool = details
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let user = format!(
                "工具名：{}\n工具入参：{}",
                tool,
                details.get("arguments").cloned().unwrap_or(Value::Null)
            );
            let user: String = user.chars().take(4_000).collect();
            let reply = match self
                .completion
                .complete_text(session.as_deref(), SYSTEM_PROMPT, &user)
                .await
            {
                Ok(reply) => reply,
                Err(error) => {
                    return unavailable(Self::completion_failure(error));
                }
            };
            // TODO(解释内容)：规格要求同时参考工具描述和最近 3 条助手消息，审批请求里目前没有这些内容，
            // 上游提供后加入提示。
            match parse_explanation(&reply) {
                Some(explanation) => Ok(PermissionExplainOutcome::Generated(explanation)),
                None => unavailable(PermissionExplainFailure::InvalidResponse),
            }
        })
    }
}
