//! SDK HTTP 接口 permission.explain：调用模型，对一次待审批的操作生成风险解释。
use crate::contracts::permission_approval::{
    ExplainPermission, ManagePermissionApproval, PermissionExplanation, PermissionRisk,
};
use crate::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission::contracts::permission::PermissionFuture;
use codeagent_plugin_permission::permission_evaluate::complete_model_text::CompleteModelText;
use serde_json::Value;
use std::sync::Arc;

const SYSTEM_PROMPT: &str = "你是操作风险解释器。用户会给出 AI 助手准备执行的一次工具调用。\
说明这个操作会做什么、可能出什么问题，并给出风险等级。\
只输出一个 JSON 对象，不要输出其他内容，格式：\
{\"explanation\":\"这个操作会做什么\",\"reasoning\":\"为什么需要执行\",\"risk\":\"LOW\"}\
其中 risk 只能是 LOW、MEDIUM、HIGH 之一。";

/// 从模型的回复里取出风险解释。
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
    Some(PermissionExplanation {
        text: text("explanation")?,
        risk,
        risk_desc: text("reasoning").unwrap_or_default(),
    })
}

/// 用模型生成风险解释。
pub struct ModelPermissionExplainer {
    approval: cordis_plugin_sdk::Context,
    completion: Arc<dyn CompleteModelText>,
    // 读取配置开关 permissionExplainerEnabled；没有配置读取入口时视为关闭。
    settings: Option<
        Arc<dyn codeagent_plugin_permission::permission_evaluate::config::ReadPermissionSettings>,
    >,
}

impl ModelPermissionExplainer {
    /// 使用审批插件所在的上下文和生成文本的入口创建。
    pub fn new(
        approval: cordis_plugin_sdk::Context,
        completion: Arc<dyn CompleteModelText>,
    ) -> Self {
        Self {
            approval,
            completion,
            settings: None,
        }
    }

    /// 设置配置读取入口，用来判断审批风险解释是否启用。
    pub fn with_settings(
        mut self,
        settings: Arc<
            dyn codeagent_plugin_permission::permission_evaluate::config::ReadPermissionSettings,
        >,
    ) -> Self {
        self.settings = Some(settings);
        self
    }
}

impl ExplainPermission for ModelPermissionExplainer {
    fn explain_permission<'a>(
        &'a self,
        request_id: &'a str,
    ) -> PermissionFuture<'a, Option<PermissionExplanation>> {
        Box::pin(async move {
            // 功能开关关闭、请求不存在、模型调用失败或回复无法解析时都返回 None。
            if let Some(settings) = &self.settings {
                let enabled = settings
                    .read_permission_settings(None)
                    .await
                    .map(|settings| settings.explainer_enabled)
                    .unwrap_or(false);
                if !enabled {
                    return Ok(None);
                }
            } else {
                return Ok(None);
            }
            let request_id = request_id.to_owned();
            let view = async {
                let service = self.approval.get::<PermissionApprovalService>().ok()?;
                service
                    .call_async(move |s, _| async move { s.get_permission_ask(request_id).await })
                    .await
                    .ok()?
                    .ok()
            }
            .await;
            let Some(view) = view else {
                return Ok(None);
            };
            let details = view.presentation.details;
            let tool = details.get("tool").and_then(Value::as_str).unwrap_or("");
            let user = format!(
                "工具名：{}\n工具入参：{}",
                tool,
                details.get("arguments").cloned().unwrap_or(Value::Null)
            );
            let user: String = user.chars().take(4_000).collect();
            let reply = match self.completion.complete_text(SYSTEM_PROMPT, &user).await {
                Ok(reply) => reply,
                Err(_) => return Ok(None),
            };
            // TODO(解释内容)：规格要求同时参考工具描述和最近 3 条助手消息，审批请求里目前没有这些内容，
            // 上游提供后加入提示。
            Ok(parse_explanation(&reply))
        })
    }
}
