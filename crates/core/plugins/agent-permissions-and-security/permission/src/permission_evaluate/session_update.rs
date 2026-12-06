//! 处理 `session.update.pre` 里由权限插件拥有的会话更新字段。

use crate::contracts::permission::{EvaluationScope, ManageSessionPermissionMode, ModeSelection};
use crate::contracts::services::permission::SessionPermissionModeService;
use context_management_contracts::session::session_update::SessionUpdatePayload;
use cordis_plugin_sdk::Context;
use serde_json::json;

/// 对外 API 上权限模式字段的名字；模式名与内置模式的 ID 一致。
pub(crate) const PERMISSION_MODE_FIELD: &str = "permission_mode";

/// 请求里带权限模式时切换会话模式，并把实际生效的模式登记到请求上；
/// 请求里没有这个字段时不做任何事。失败时返回给调用方的原因。
pub(crate) async fn apply(context: &Context, payload: &SessionUpdatePayload) -> Result<(), String> {
    let Some(value) = payload.field(PERMISSION_MODE_FIELD) else {
        return Ok(());
    };
    let mode = value
        .as_str()
        .filter(|mode| !mode.is_empty())
        .ok_or_else(|| "permission_mode must be a mode name".to_owned())?;
    let sessions = context
        .get::<SessionPermissionModeService>()
        .map_err(|_| "permission session service is unavailable".to_owned())?;
    let scope = EvaluationScope {
        subject: tool_caller_subject(&payload.subject),
        workspace: payload.workspace.clone(),
        session: payload.session_id.to_string(),
    };
    let snapshot = sessions
        .call_async(|service, _| {
            let command = ModeSelection::new(scope, mode);
            async move { service.set_session_permission_mode(command).await }
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    payload
        .applied
        .record(PERMISSION_MODE_FIELD, json!(snapshot.binding.mode_id));
    Ok(())
}

/// 工具执行时调用方使用的主体。对话运行时以自己的插件标识发起工具调用，会话更新沿用同一主体，
/// 才能切换到工具执行读取的同一条权限记录；请求带有主体时以请求为准。
fn tool_caller_subject(requested: &str) -> String {
    if !requested.trim().is_empty() {
        return requested.to_owned();
    }
    core_plugin_catalog::find("agent_runtime")
        .expect("agent_runtime is a built-in plugin")
        .plugin_id
        .to_owned()
}
