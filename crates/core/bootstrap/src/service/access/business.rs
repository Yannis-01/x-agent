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
    parts.extensions.insert(access);
    let principal = parts
        .extensions
        .get::<core_runtime_services::http_server::RequestPrincipal>()
        .cloned();
    let request = Request::from_parts(parts, Body::from(bytes));
    // 客户端断开后，已接纳的持久写入仍计入排空。
    tokio::spawn(async move {
        let _permit = permit;
        core_runtime_services::llm::with_model_route_principal(principal, next.run(request)).await
    })
    .await
    .unwrap_or_else(|_| write_rejection(writes_paused()))
}
