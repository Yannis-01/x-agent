//! 已提交领域事实的只读收件箱及当前主体的通知确认。

use crate::{
    ErrorResponse, RequestIdentity, ServerState,
    device_credentials::TokenScope,
    service::{
        LocalAccess,
        maintenance_credentials::MaintenanceOperator,
        maintenance_notice::{AcknowledgeError, MaintenanceNotices},
    },
    write_json::WriteJson,
};
use sdk_integration_contracts::{InboxNotification, NotificationStoreError, OwnerNotificationAck};

mod backend;
use axum::{
    Extension, Json,
    extract::{
        Path, Query, State,
        rejection::{PathRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
pub(crate) use backend::{NotificationPlugin, NotificationService};
use serde::{Deserialize, Serialize};

pub(crate) const LIST_PATH: &str = "/api/v1/notifications";
pub(crate) const ACKNOWLEDGE_PATH: &str = "/api/v1/notifications/{notification_id}/acknowledge";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PageQuery {
    after: Option<String>,
    limit: Option<u32>,
}

#[derive(Serialize)]
struct Page {
    notifications: Vec<InboxNotification>,
    next_after: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Acknowledgement {
    event_id: String,
    resource_version: i64,
    request_id: String,
    idempotency_key: String,
}

pub(crate) async fn list(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    maintenance_notice: Option<Extension<MaintenanceNotices>>,
    maintenance_operator: Option<Extension<MaintenanceOperator>>,
    headers: HeaderMap,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return problem(StatusCode::BAD_REQUEST, None);
    };
    let limit = query.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) || query.after.as_deref().is_some_and(|id| !valid_id(id)) {
        return problem(StatusCode::BAD_REQUEST, None);
    }
    let result = tokio::task::spawn_blocking(move || {
        let maintenance_mode = access
            .as_ref()
            .is_some_and(|access| access.is_maintenance());
        let owner = if maintenance_mode && maintenance_operator.is_some() {
            "local-user".to_owned()
        } else {
            identify(&state, access.as_ref(), &headers, TokenScope::Read)?.0
        };
        if maintenance_mode {
            // 恢复快照中的历史通知可以过时；维护收件箱只展示当前服务告警。
            let notice = maintenance_notice
                .and_then(|notices| notices.current())
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            let item = notice
                .pending()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            let notifications = item
                .into_iter()
                .filter(|item| {
                    query
                        .after
                        .as_ref()
                        .is_none_or(|after| &item.notification_id > after)
                })
                .collect();
            return Ok(Page {
                notifications,
                next_after: None,
            });
        }
        let Some(store) = state.notification_inbox() else {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        };
        let mut notifications = store
            .list(&owner, query.after.as_deref(), limit + 1)
            .map_err(storage_status)?;
        if store.check_health().is_err() {
            // 响应期间如果切换到维护，客户端重试后读取独立账本。
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let next_after = if notifications.len() > limit as usize {
            notifications.truncate(limit as usize);
            notifications
                .last()
                .map(|entry| entry.notification_id.clone())
        } else {
            None
        };
        Ok(Page {
            notifications,
            next_after,
        })
    })
    .await;
    respond(result.unwrap_or(Err(StatusCode::SERVICE_UNAVAILABLE)), None)
}

pub(crate) async fn acknowledge(
    State(state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    maintenance_notice: Option<Extension<MaintenanceNotices>>,
    maintenance_operator: Option<Extension<MaintenanceOperator>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<Acknowledgement>,
) -> Response {
    let Ok(Path(notification_id)) = path else {
        return problem(StatusCode::BAD_REQUEST, None);
    };
    if ![
        &notification_id,
        &input.event_id,
        &input.request_id,
        &input.idempotency_key,
    ]
    .into_iter()
    .all(|id| valid_id(id))
        || input.resource_version < 0
    {
        return problem(StatusCode::BAD_REQUEST, None);
    }
    let request_id = input.request_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        if access
            .as_ref()
            .is_some_and(|access| access.is_maintenance())
        {
            if maintenance_operator.is_none() {
                return Err(StatusCode::FORBIDDEN);
            }
            return maintenance_notice
                .and_then(|notices| notices.current())
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
                .acknowledge(
                    &notification_id,
                    &input.event_id,
                    input.resource_version,
                    &input.request_id,
                    &input.idempotency_key,
                )
                .map_err(maintenance_status);
        }
        let (owner, device) = identify(&state, access.as_ref(), &headers, TokenScope::Write)?;
        let Some(Extension(access)) = access else {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        };
        let store = state
            .notification_inbox()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        // 保留实例租约直到确认与审计事务完成；客户端断开不撤销已受理的写入。
        let _lease = access.instance_lease();
        store
            .acknowledge(OwnerNotificationAck {
                notification_id: &notification_id,
                event_id: &input.event_id,
                subject_id: &owner,
                device_id: device.as_deref(),
                resource_version: input.resource_version,
                request_id: &input.request_id,
                idempotency_key: &input.idempotency_key,
            })
            .map_err(storage_status)
    })
    .await;
    respond(
        result.unwrap_or(Err(StatusCode::SERVICE_UNAVAILABLE)),
        Some(&request_id),
    )
}

fn identify(
    state: &ServerState,
    access: Option<&Extension<LocalAccess>>,
    headers: &HeaderMap,
    scope: TokenScope,
) -> Result<(String, Option<String>), StatusCode> {
    match state.identify(headers, scope) {
        Some(RequestIdentity::Launcher) if state.auth_token.is_some() => {
            Ok(("local-user".into(), None))
        }
        Some(RequestIdentity::Device {
            owner_id,
            device_id,
        }) if access.is_some() => Ok((owner_id, Some(device_id))),
        _ => Err(StatusCode::UNAUTHORIZED),
    }
}

fn valid_id(value: &str) -> bool {
    value.len() <= 512 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn storage_status(error: NotificationStoreError) -> StatusCode {
    match error {
        NotificationStoreError::NotFound => StatusCode::NOT_FOUND,
        NotificationStoreError::Conflict => StatusCode::CONFLICT,
        NotificationStoreError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn maintenance_status(error: AcknowledgeError) -> StatusCode {
    match error {
        AcknowledgeError::NotFound => StatusCode::NOT_FOUND,
        AcknowledgeError::Conflict => StatusCode::CONFLICT,
        AcknowledgeError::Storage(error) => {
            tracing::warn!(kind = ?error.kind(), "maintenance acknowledgement unavailable");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

fn respond<T: Serialize>(result: Result<T, StatusCode>, request_id: Option<&str>) -> Response {
    match result {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(status) => problem(status, request_id),
    }
}

fn problem(status: StatusCode, request_id: Option<&str>) -> Response {
    let (code, detail) = match status {
        StatusCode::BAD_REQUEST => ("validation", "invalid notification request"),
        StatusCode::UNAUTHORIZED => ("permission_denied", "Bearer token required"),
        StatusCode::FORBIDDEN => ("permission_denied", "trusted launcher required"),
        StatusCode::NOT_FOUND => ("not_found", "notification not found"),
        StatusCode::CONFLICT => ("conflict", "notification or resource version changed"),
        _ => ("unavailable", "notifications unavailable"),
    };
    let mut problem =
        ErrorResponse::new(code, detail, status.is_server_error()).with_status(status);
    if let Some(request_id) = request_id {
        problem = problem.with_request_id(request_id);
    }
    (status, [(header::CACHE_CONTROL, "no-store")], Json(problem)).into_response()
}

#[cfg(test)]
#[path = "../tests/unit/notifications/tests.rs"]
mod tests;
