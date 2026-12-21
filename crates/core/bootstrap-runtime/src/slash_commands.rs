//! Turn 接纳协调的组合根适配器。
//!
//! 斜杠命令的 `execute` 路由已经归 `codeagent-plugin-slash-command`；这里不再
//! 包含 HTTP 处理器，只把已有的 `turns::execute_submit` 适配为
//! [`UserTurnSubmission`] 端口。接纳协调（幂等回放、排队、模型裁决、凭据
//! 作用域）仍由组合根持有，接纳编排迁出后替换本适配器即可。

use crate::{RequestIdentity, ServerState, SubmitTurnRequest};
use skill_command_contracts::{
    UserTurnReceipt, UserTurnRequest, UserTurnSubject, UserTurnSubmission,
};
use std::{future::Future, pin::Pin, sync::Weak};

/// 组合根内的端口实现：把端口请求转交给 `execute_submit`。
pub(crate) struct HostTurnSubmission {
    state: Weak<ServerState>,
}

impl HostTurnSubmission {
    pub(crate) fn new(state: Weak<ServerState>) -> Self {
        Self { state }
    }
}

impl UserTurnSubmission for HostTurnSubmission {
    fn submit(
        &self,
        request: UserTurnRequest,
    ) -> Pin<Box<dyn Future<Output = UserTurnReceipt> + Send + '_>> {
        Box::pin(async move {
            let Some(state) = self.state.upgrade() else {
                return admission_receipt(axum::http::StatusCode::SERVICE_UNAVAILABLE, &[]);
            };
            let identity = match request.subject {
                UserTurnSubject::Launcher => RequestIdentity::Launcher,
                UserTurnSubject::Device { owner_id } => RequestIdentity::Device {
                    owner_id,
                    // 接纳裁决只使用数据所有者；设备标识不参与作用域。
                    device_id: String::new(),
                },
            };
            let response = crate::turns::execute_submit(
                &state,
                &identity,
                request.session_id,
                SubmitTurnRequest {
                    request_id: request.idempotency_key.clone(),
                    idempotency_key: request.idempotency_key,
                    input: request.input,
                    branch_id: None,
                    model: None,
                    client_capabilities: Vec::new(),
                },
            );
            let (parts, body) = response.into_parts();
            let bytes = axum::body::to_bytes(body, 64 * 1024)
                .await
                .unwrap_or_default();
            admission_receipt(parts.status, &bytes)
        })
    }
}

/// 把接纳层的 HTTP 回答整理成端口回执；成功时只保留跟进用的 `turn_id`。
fn admission_receipt(status: axum::http::StatusCode, bytes: &[u8]) -> UserTurnReceipt {
    if status.is_success() {
        UserTurnReceipt::Accepted {
            turn_id: serde_json::from_slice::<serde_json::Value>(bytes)
                .ok()
                .and_then(|value| {
                    value
                        .get("turn_id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                }),
        }
    } else {
        UserTurnReceipt::Rejected {
            status: status.as_u16(),
            body: admission_error(status, bytes),
        }
    }
}

// Turn 接纳与 WebSocket 共用内部错误体，只在 HTTP 命令端口转换为 SDK 错误。
fn admission_error(status: axum::http::StatusCode, bytes: &[u8]) -> serde_json::Value {
    use serde_json::{Value, json};
    let mut body = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
    if body["error"]["code"].is_string() && body["error"]["message"].is_string() {
        return body;
    }
    let Some(problem) = body.as_object_mut() else {
        return json!({"error": agent_plugin_http::ApiError::from_status(status, "unavailable", "Turn admission unavailable")});
    };
    let mut details = match problem.remove("details") {
        Some(Value::Object(map)) => map,
        _ => Default::default(),
    };
    for key in ["request_id", "instance", "retryable", "retry_after"] {
        if let Some(value) = problem.remove(key).filter(|value| !value.is_null()) {
            details.insert(key.into(), value);
        }
    }
    let error = agent_plugin_http::ApiError::from_status(
        status,
        body["code"].as_str().unwrap_or("server.error"),
        body["detail"].as_str().unwrap_or("Turn admission failed"),
    )
    .with_details(details);
    json!({"error": error})
}

#[cfg(test)]
#[path = "../tests/unit/slash_commands/tests.rs"]
mod tests;
