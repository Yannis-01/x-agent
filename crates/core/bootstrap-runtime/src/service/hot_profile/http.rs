//! 可信本机启动器显式预览并确认 Profile 写操作。

use super::{Action, Command, Failure, HotProfile};
use crate::{
    ErrorResponse,
    service::{ShutdownSignal, access::TrustedProfileOperator},
    write_json::WriteJson,
};
use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, Path},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;

const BASE: &str = "/api/v1/admin/profile";
const MAX_YAML: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    request_id: String,
    idempotency_key: String,
    expected_revision: u64,
    yaml: Option<String>,
    confirmation_token: Option<String>,
}

pub(in crate::service) fn routes() -> agent_plugin_http::HostRoutes {
    agent_plugin_http::HostRoutes::new()
        .route(BASE, agent_plugin_http::HostMethod::get(read))
        .route(
            "/api/v1/admin/profile/{action}",
            agent_plugin_http::HostMethod::post(change),
        )
        .layer(DefaultBodyLimit::max(MAX_YAML * 2))
}

async fn read(
    operator: Option<Extension<TrustedProfileOperator>>,
    profile: Option<Extension<HotProfile>>,
    headers: HeaderMap,
) -> Response {
    let profile = match authorized(operator, profile, &headers) {
        Ok((profile, _)) => profile,
        Err(status) => return error(status),
    };
    respond(
        StatusCode::OK,
        tokio::task::spawn_blocking(move || profile.read())
            .await
            .ok()
            .unwrap_or(Err(Failure::Unavailable)),
    )
}

async fn change(
    Path(action): Path<String>,
    operator: Option<Extension<TrustedProfileOperator>>,
    profile: Option<Extension<HotProfile>>,
    shutdown: Option<Extension<ShutdownSignal>>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<Input>,
) -> Response {
    let (profile, device_id) = match authorized(operator, profile, &headers) {
        Ok(authorized) => authorized,
        Err(status) => return error(status),
    };
    let action = match (action.as_str(), input.yaml) {
        ("update", Some(yaml)) if !yaml.is_empty() && yaml.len() <= MAX_YAML => {
            Action::Apply { yaml }
        }
        ("rollback", None) => Action::Rollback,
        ("update" | "rollback", _) => return error(StatusCode::UNPROCESSABLE_ENTITY),
        _ => return error(StatusCode::NOT_FOUND),
    };
    if !valid_key(&input.request_id)
        || !valid_key(&input.idempotency_key)
        || input.expected_revision == 0
        || input.confirmation_token.as_ref().is_some_and(|token| {
            token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return error(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let command = Command {
        action,
        request_id: input.request_id,
        idempotency_key: input.idempotency_key,
        expected_revision: input.expected_revision,
        confirmation_token: input.confirmation_token,
        device_id,
    };
    respond(
        StatusCode::ACCEPTED,
        tokio::task::spawn_blocking(move || {
            if shutdown.is_some_and(|Extension(signal)| *signal.0.borrow()) {
                return Err(Failure::Unavailable);
            }
            profile.change(command)
        })
        .await
        .ok()
        .unwrap_or(Err(Failure::Unavailable)),
    )
}

fn authorized(
    operator: Option<Extension<TrustedProfileOperator>>,
    profile: Option<Extension<HotProfile>>,
    headers: &HeaderMap,
) -> Result<(HotProfile, Option<String>), StatusCode> {
    if headers.contains_key(header::ORIGIN) {
        return Err(StatusCode::FORBIDDEN);
    }
    let device_id = match operator.map(|Extension(operator)| operator) {
        Some(TrustedProfileOperator::Launcher) => None,
        Some(TrustedProfileOperator::Managed(device_id)) => Some(device_id),
        None => return Err(StatusCode::FORBIDDEN),
    };
    profile
        .map(|Extension(profile)| (profile, device_id))
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

fn respond(status: StatusCode, result: Result<serde_json::Value, Failure>) -> Response {
    match result {
        Ok(receipt) => {
            (status, [(header::CACHE_CONTROL, "no-store")], Json(receipt)).into_response()
        }
        Err(failure) => error(match failure {
            Failure::Invalid => StatusCode::UNPROCESSABLE_ENTITY,
            Failure::Conflict => StatusCode::CONFLICT,
            Failure::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }),
    }
}

fn error(status: StatusCode) -> Response {
    // 操作错误不回传 YAML 值、路径、令牌或数据库源错误。
    let (code, detail) = match status {
        StatusCode::FORBIDDEN => (
            "permission_denied",
            "profile management requires a trusted local launcher",
        ),
        StatusCode::NOT_FOUND => ("not_found", "profile management operation not found"),
        StatusCode::CONFLICT => (
            "conflict",
            "profile revision, confirmation or hot-update policy rejected the operation",
        ),
        StatusCode::UNPROCESSABLE_ENTITY => ("validation", "invalid profile command or YAML"),
        _ => ("unavailable", "profile management is unavailable"),
    };
    (
        status,
        Json(ErrorResponse::new(code, detail, status.is_server_error()).with_status(status)),
    )
        .into_response()
}

fn valid_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|byte| byte.is_ascii_graphic())
}
