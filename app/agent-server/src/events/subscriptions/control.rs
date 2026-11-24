//! 显式订阅只在握手绑定会话内切换持久位置，快照沿用 HTTP 投影。

use super::{EventReadError, Subscription, open_subscription};
use crate::{
    ErrorResponse, EventQuery,
    device_credentials::TokenScope,
    events::controls::{
        ControlSession, MAX_CONTROL_RESPONSE_BYTES, Subscribe, internal_error, problem,
        response_frame,
    },
    session_projection,
};
use axum::{Json, response::IntoResponse};
use serde_json::{Value, json};

pub(super) async fn subscribe(
    controls: &ControlSession,
    command: Subscribe,
) -> Result<(Value, Subscription), Value> {
    let request_id = command.request_id.as_deref();
    if command.session_id != controls.session_id {
        let response = problem(
            ErrorResponse::new("not_found", "resource not found", false),
            request_id,
        );
        return Err(response_frame(response, "snapshot", request_id).await);
    }
    let Some(identity) = controls.state.identify(&controls.headers, TokenScope::Read) else {
        return Err(response_frame(
            EventReadError::Unauthorized.into_response(),
            "snapshot",
            request_id,
        )
        .await);
    };
    let snapshot = match session_projection::read_snapshot(
        &controls.state,
        &controls.session_id,
        identity.session_owner(),
    )
    .await
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return Err(response_frame(error.into_response(), "snapshot", request_id).await);
        }
    };
    let query = EventQuery {
        cursor: Some(
            command
                .cursor
                .unwrap_or_else(|| format!("{}:{}", controls.session_id, snapshot.last_sequence)),
        ),
        limit: None,
    };
    let mut headers = controls.headers.clone();
    // 显式重订使用本次声明的游标，升级请求的 Last-Event-ID 仅用于首次读取。
    headers.remove("last-event-id");
    let opened = open_subscription(
        &controls.state,
        &controls.session_id,
        query,
        &headers,
        controls
            .access
            .as_ref()
            .is_none_or(|access| !access.is_maintenance()),
    )
    .await;
    if let Some(access) = &controls.access {
        let access = access.clone();
        let session_id = controls.session_id.clone();
        // 准备回放期间，授权或会话所有权可能改变，发送快照前再次读取当前权限。
        let current_headers = headers.clone();
        match tokio::task::spawn_blocking(move || {
            access.authorize_ws_read(&current_headers, &session_id)
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err((status, error))) => {
                let response = problem(error.with_status(status), request_id);
                return Err(response_frame(response, "snapshot", request_id).await);
            }
            Err(_) => return Err(internal_error(request_id)),
        }
    }
    let replacement = match opened {
        Ok(subscription) => subscription,
        Err(error) => {
            let response = error
                .response_for_headers(
                    &controls.state,
                    &controls.session_id,
                    &headers,
                    Some(MAX_CONTROL_RESPONSE_BYTES),
                )
                .await;
            return Err(response_frame(response, "snapshot", request_id).await);
        }
    };
    let mut reply = response_frame(Json(snapshot).into_response(), "snapshot", request_id).await;
    if reply["type"] != "snapshot" {
        return Err(reply);
    }
    let snapshot = reply["payload"].take();
    let cursor = format!(
        "{}:{}",
        controls.session_id, replacement.reader.after_sequence
    );
    reply["payload"] = json!({"snapshot": snapshot, "cursor": cursor});
    Ok((reply, replacement))
}
