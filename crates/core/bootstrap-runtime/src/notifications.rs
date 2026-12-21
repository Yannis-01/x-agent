//! 维护模式下的通知入口；正常模式的通知协议由 sdk-integration 插件提供。
//!
//! 维护模式不挂载业务插件，通知插件的路由不在当前代次。宿主保留这两条路由，
//! 只用于展示和确认维护告警；其它情况返回 503，与插件未挂载时的声明一致。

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
use axum::{
    Extension, Json,
    extract::{
        Path, Query, State,
        rejection::{PathRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use sdk_integration_contracts::InboxNotification;
use serde::{Deserialize, Serialize};

pub(crate) use core_bootstrap_transport::notifications::{
    ACKNOWLEDGE_PATH, LIST_PATH, NotificationPlugin,
};
pub(crate) use sdk_integration_contracts::services::NotificationService;

/// 维护模式使用的通知路由。正常模式由 sdk-integration 插件登记同名路由。
pub(crate) fn maintenance_routes(state: ServerState) -> agent_plugin_http::HostRoutes {
    agent_plugin_http::HostRoutes::new()
        .route(LIST_PATH, agent_plugin_http::HostMethod::get(list))
        .route(
            ACKNOWLEDGE_PATH,
            agent_plugin_http::HostMethod::post(acknowledge)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .with_state(state)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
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
struct Acknowledgement {
    event_id: String,
    resource_version: i64,
    request_id: String,
    idempotency_key: String,
}

async fn list(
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
        if !access
            .as_ref()
            .is_some_and(|access| access.is_maintenance())
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if maintenance_operator.is_none() {
            identify(&state, access.as_ref(), &headers, TokenScope::Read)?;
        }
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
        Ok(Page {
            notifications,
            next_after: None,
        })
    })
    .await;
    respond(result.unwrap_or(Err(StatusCode::SERVICE_UNAVAILABLE)), None)
}

async fn acknowledge(
    State(_state): State<ServerState>,
    access: Option<Extension<LocalAccess>>,
    maintenance_notice: Option<Extension<MaintenanceNotices>>,
    maintenance_operator: Option<Extension<MaintenanceOperator>>,
    path: Result<Path<String>, PathRejection>,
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
        if !access
            .as_ref()
            .is_some_and(|access| access.is_maintenance())
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if maintenance_operator.is_none() {
            return Err(StatusCode::FORBIDDEN);
        }
        maintenance_notice
            .and_then(|notices| notices.current())
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
            .acknowledge(
                &notification_id,
                &input.event_id,
                input.resource_version,
                &input.request_id,
                &input.idempotency_key,
            )
            .map_err(maintenance_status)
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
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        agent_plugin_http::ApiError::from(problem),
    )
        .into_response()
}
