//! HTTP 写接纳以完整正文为边界，已经接纳的请求由写闸门跟踪至处理结束。

use super::{LocalAccess, primary_fault_rejection, write_rejection, writes_paused};
use crate::ErrorResponse;
use axum::{
    body::{Body, Bytes},
    extract::{FromRequest, Request},
    middleware::Next,
    response::Response,
};

pub(super) async fn run(access: LocalAccess, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let mut shutdown = access.shutdown.clone();
    let Some(epoch) = access.business_writes.body_epoch() else {
        return write_rejection(writes_paused());
    };
    // 尚未收到完整正文的连接不占维护排空名额。路由仍使用各自的正文限制和 JSON 校验。
    let bytes = tokio::select! {
        biased;
        _ = shutdown.wait_for(|stopped| *stopped) => return write_rejection(writes_paused()),
        () = access.business_writes.wait_until_paused(epoch) => return write_rejection(writes_paused()),
        bytes = Bytes::from_request(Request::new(body), &()) => match bytes {
            Ok(bytes) => bytes,
            Err(error) => {
                let status = error.status();
                return write_rejection((status, Box::new(ErrorResponse::new("validation", "invalid request body", false).with_status(status))));
            }
        },
    };
    if access.has_primary_fault() {
        return write_rejection(primary_fault_rejection());
    }
    let Some(permit) = access.business_writes.admit_at(epoch) else {
        return write_rejection(writes_paused());
    };
    let turn = match super::super::execution_recovery::work_items::prepare(
        &access.state,
        &mut parts,
        &bytes,
    )
    .await
    {
        Ok(turn) => turn,
        Err(response) => return response,
    };
    let managed_write = parts
        .extensions
        .remove::<std::sync::Arc<super::super::execution_recovery::work_items::MutationLease>>();
    parts.extensions.insert(access);
    let principal = parts
        .extensions
        .get::<core_runtime_services::http_server::RequestPrincipal>()
        .cloned();
    let device = match &principal {
        Some(core_runtime_services::http_server::RequestPrincipal::Device { owner_id }) => parts
            .headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(|token| codeagent_plugin_agent_runtime::DeviceAdmission {
                owner: owner_id.clone(),
                digest: crate::device_credentials::token_digest(token),
            }),
        _ => None,
    };
    let identity =
        core_runtime_services::llm::ModelRouteIdentity::from_extensions(&parts.extensions);
    let request = Request::from_parts(parts, Body::from(bytes));
    // 客户端断开后，已接纳的持久写入仍计入排空。
    tokio::spawn(async move {
        let _permit = (permit, managed_write);
        let serve =
            core_runtime_services::llm::with_model_route_identity(identity, next.run(request));
        let serve = codeagent_plugin_agent_runtime::with_device_admission(device, serve);
        core_runtime_services::recovery::with_work_item_turn(turn, serve).await
    })
    .await
    .unwrap_or_else(|_| write_rejection(writes_paused()))
}
