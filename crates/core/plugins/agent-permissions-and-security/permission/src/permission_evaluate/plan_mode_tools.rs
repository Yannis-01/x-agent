//! plan 模式的两个内置工具：进入 plan 模式、退出 plan 模式。
//! 工具切换的是调用方所在会话的权限模式；会话来自工具运行时给出的调用上下文，不取模型输入。
//! 两个工具由权限插件自己提供，执行前不经过权限判断（见 handle_tool_execute_before）。
use crate::contracts::permission::*;
use crate::permission_evaluate::session_permission_mode::PLAN_MODE_ID;
use cordis_plugin_sdk::PluginRunContext;
use serde_json::json;
use std::sync::Arc;
use tool_execution_contracts::{
    ScopeKey, ToolBodyOutput, ToolCallContext, ToolCatalog, ToolDefinition, ToolExecution,
    ToolExecutor, ToolName, ToolRawOutput, ToolRegistrationOptions, ToolRegistrationOwner,
    ToolResult, ToolRuntimeError, ToolRuntimeFuture, ToolRuntimeService, ToolSourceId,
};

/// 进入 plan 模式的工具名。
pub const ENTER_PLAN_MODE: &str = "EnterPlanMode";
/// 退出 plan 模式的工具名。
pub const EXIT_PLAN_MODE: &str = "ExitPlanMode";

/// 这个工具是否是 plan 模式的内置工具。
pub fn is_plan_mode_tool(name: &str) -> bool {
    matches!(name, ENTER_PLAN_MODE | EXIT_PLAN_MODE)
}

/// 提供进入和退出 plan 模式的两个工具。
pub struct PlanModeTools {
    sessions: Arc<dyn ManageSessionPermissionMode>,
}

impl PlanModeTools {
    /// 使用会话权限模式服务创建。
    pub fn new(sessions: Arc<dyn ManageSessionPermissionMode>) -> Self {
        Self { sessions }
    }

    /// 把一个会话切换到 plan 模式，返回实际生效的模式。
    pub async fn enter(&self, scope: EvaluationScope) -> Result<String, PermissionError> {
        let snapshot = self
            .sessions
            .set_session_permission_mode(ModeSelection::new(scope, PLAN_MODE_ID))
            .await?;
        Ok(snapshot.binding.mode_id)
    }

    /// 让一个会话退出 plan 模式，恢复进入前的模式，返回实际生效的模式。
    pub async fn exit(&self, scope: EvaluationScope) -> Result<String, PermissionError> {
        let snapshot = self.sessions.restore_session_permission_mode(scope).await?;
        Ok(snapshot.binding.mode_id)
    }

    /// 两个工具的定义。工具运行时提供注册服务后，由插件装配时交给它注册。
    pub fn definitions(&self) -> Result<Vec<ToolDefinition>, ToolRuntimeError> {
        Ok(vec![
            self.definition(
                ENTER_PLAN_MODE,
                "Switch the current session to plan mode. No approval is required.",
                true,
            )?,
            self.definition(
                EXIT_PLAN_MODE,
                "Leave plan mode and restore the permission mode used before entering it. No approval is required.",
                false,
            )?,
        ])
    }

    fn definition(
        &self,
        name: &str,
        description: &str,
        enter: bool,
    ) -> Result<ToolDefinition, ToolRuntimeError> {
        let sessions = self.sessions.clone();
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let sessions = sessions.clone();
            let switched: ToolRuntimeFuture<'static, ToolBodyOutput> = Box::pin(async move {
                // 会话取自工具运行时的调用上下文；没有会话的调用无法切换模式。
                let Some(scope) = tool_scope(execution.prepared().context()) else {
                    return Err(ToolRuntimeError::Unavailable);
                };
                let switched = if enter {
                    sessions
                        .set_session_permission_mode(ModeSelection::new(scope, PLAN_MODE_ID))
                        .await
                } else {
                    sessions.restore_session_permission_mode(scope).await
                };
                Ok(match switched {
                    Ok(snapshot) => ToolBodyOutput::Produced(ToolRawOutput::new(json!({
                        "mode": snapshot.binding.mode_id,
                    }))),
                    Err(error) => ToolBodyOutput::Denied {
                        reason: error.to_string(),
                        code: Some("plan_mode_unavailable".to_owned()),
                    },
                })
            });
            switched
        });
        ToolDefinition::new(
            ToolName::new(name)?,
            description,
            // 两个工具没有入参：会话来自调用上下文。
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
            Vec::new(),
            None,
            executor,
            // 工具的输出是一段 JSON，原样作为结果返回。
            Arc::new(|raw: &ToolRawOutput| {
                Ok(ToolResult {
                    content: raw.value().to_string(),
                    structured: Some(raw.value().clone()),
                    is_error: false,
                    truncated: false,
                })
            }),
        )
    }
}

/// 把两个工具登记到工具运行时；权限插件停止时自动注销。
/// `scope` 是装配方从工具运行时取得的授权范围。
pub fn register(
    context: &PluginRunContext,
    runtime: &Arc<ToolRuntimeService>,
    scope: &ScopeKey,
    tools: &PlanModeTools,
) -> Result<(), ToolRuntimeError> {
    let options = ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new("codeagent/permission")?,
    );
    let mut registrations = Vec::new();
    for definition in tools.definitions()? {
        registrations.push(runtime.register(scope, definition, options.clone())?);
    }
    let runtime = runtime.clone();
    context
        .defer("plan-mode-tools", move || async move {
            for registration in registrations {
                match runtime.unregister(&registration) {
                    Ok(_) | Err(ToolRuntimeError::Unavailable) => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    Ok(())
}

/// 调用方所在会话的作用域，和工具执行前事件里权限判断使用的作用域相同。
fn tool_scope(context: &ToolCallContext) -> Option<EvaluationScope> {
    let request = context.request();
    let session = context.access().caller().session_id().to_string();
    if session.is_empty() {
        return None;
    }
    Some(EvaluationScope {
        subject: request.subject_id.to_string(),
        workspace: request.workspace_id.as_ref().map(|id| id.to_string()),
        session,
    })
}
