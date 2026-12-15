//! 通知收件箱的 HTTP 协议边界。
//!
//! 宿主访问中间件在请求到达这里之前完成令牌鉴别，并写入 [`RequestPrincipal`]。
//! 处理器只读取身份，不重复校验令牌。迁移前的语义逐项保持：
//!
//! - `GET /api/v1/notifications`：启动器或设备读身份；分页参数非法返回 400
//!   `validation`；服务不可用返回 503 `unavailable`；成功返回 200 和 `no-store`。
//! - `POST /api/v1/notifications/{notification_id}/acknowledge`：启动器或设备写身份；
//!   字段非法返回 400；通知不存在返回 404 `not_found`；版本或幂等冲突返回 409
//!   `conflict`；服务不可用返回 503 `unavailable`。
//! - 无凭据由宿主中间件返回 401 `permission_denied`；处理器在缺少身份时返回同样响应。
//! - 插件未挂载时，宿主按 [`HTTP_ROUTES`] 的声明返回 503 `notifications unavailable`。

use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use axum::{
    Extension, Json,
    extract::{
        DefaultBodyLimit, Path, Query, Request,
        rejection::{PathRejection, QueryRejection},
    },
    handler::Handler,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::ErrorResponse;
use sdk_integration_contracts::{
    InboxNotification, NotificationInbox, NotificationStoreError, OwnerNotificationAck,
    services::NotificationService,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::sync::Arc;

pub const LIST_PATH: &str = "/api/v1/notifications";
pub const ACKNOWLEDGE_PATH: &str = "/api/v1/notifications/{notification_id}/acknowledge";

/// 通知接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: LIST_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "notifications unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: ACKNOWLEDGE_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "notifications unavailable",
    },
];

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

#[derive(Clone)]
struct HttpState {
    service: Arc<NotificationService>,
}

/// 为当前代次登记全部通知路由。任何一条登记失败都会阻止插件激活。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    service: Arc<NotificationService>,
) -> std::io::Result<()> {
    let state = HttpState { service };

    let list_state = state.clone();
    registrar.register(
        ctx,
        Method::GET,
        LIST_PATH,
        move |principal: Option<Extension<RequestPrincipal>>,
              query: Result<Query<PageQuery>, QueryRejection>| {
            let state = list_state.clone();
            async move {
                list(
                    state,
                    principal.map(|Extension(principal)| principal),
                    query,
                )
                .await
            }
        },
    )?;

    let acknowledge_state = state;
    registrar.register(
        ctx,
        Method::POST,
        ACKNOWLEDGE_PATH,
        (move |principal: Option<Extension<RequestPrincipal>>,
               path: Result<Path<String>, PathRejection>,
               body: WriteJson<Acknowledgement>| {
            let state = acknowledge_state.clone();
            async move {
                acknowledge(
                    state,
                    principal.map(|Extension(principal)| principal),
                    path,
                    body,
                )
                .await
            }
        })
        .layer(DefaultBodyLimit::max(4096)),
    )?;

    Ok(())
}

async fn list(
    state: HttpState,
    principal: Option<RequestPrincipal>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return problem(StatusCode::BAD_REQUEST, None);
    };
    let limit = query.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) || query.after.as_deref().is_some_and(|id| !valid_id(id)) {
        return problem(StatusCode::BAD_REQUEST, None);
    }
    let owner = match owner(principal) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    let result = tokio::task::spawn_blocking(move || {
        let mut notifications = state
            .service
            .list(&owner, query.after.as_deref(), limit + 1)
            .map_err(storage_status)?;
        if state.service.check_health().is_err() {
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

async fn acknowledge(
    state: HttpState,
    principal: Option<RequestPrincipal>,
    path: Result<Path<String>, PathRejection>,
    body: WriteJson<Acknowledgement>,
) -> Response {
    let Ok(Path(notification_id)) = path else {
        return problem(StatusCode::BAD_REQUEST, None);
    };
    let input = body.0;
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
    let owner = match owner(principal) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    let request_id = input.request_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        state
            .service
            .acknowledge(OwnerNotificationAck {
                notification_id: &notification_id,
                event_id: &input.event_id,
                subject_id: &owner,
                // 宿主只向插件暴露设备所属用户；设备令牌已在中间件复核。
                device_id: None,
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

/// 宿主中间件鉴别后的身份。启动器对应本机用户，设备对应其所属用户。
fn owner(principal: Option<RequestPrincipal>) -> Result<String, Response> {
    match principal {
        Some(RequestPrincipal::Launcher) => Ok("local-user".to_owned()),
        Some(RequestPrincipal::Device { owner_id }) => Ok(owner_id),
        None => Err(problem(StatusCode::UNAUTHORIZED, None)),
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

/// 与宿主写接口一致的 JSON 请求体：解码失败返回 400 `validation`。
struct WriteJson<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> axum::extract::FromRequest<S> for WriteJson<T> {
    type Rejection = (StatusCode, Json<ErrorResponse>);

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Json(value) = Json::<T>::from_request(request, state)
            .await
            .map_err(|error| {
                let status = match error.status() {
                    StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
                    status => status,
                };
                (
                    status,
                    Json(
                        ErrorResponse::new("validation", "invalid JSON request body", false)
                            .with_status(status),
                    ),
                )
            })?;
        Ok(Self(value))
    }
}
