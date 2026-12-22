//! HTTP 边界：五条契约路由的声明、登记与处理器。
//! 处理器只读宿主中间件的鉴别结果（`RequestPrincipal`）；输入用本 crate 的提取器，
//! 错误统一走 `ApiError` 信封。鉴权由宿主按方法分级（GET=读、POST=写）。

use crate::state::PerfState;
use agent_plugin_http::{ApiError, DeclaredRoute, HttpRegistrar, Json, Method, Query};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::perf::{PerfHotspotsQuery, PerfTimelineQuery};
use core_wire::responses::perf::{
    PerfDisableResponse, PerfEnableResponse, PerfStatusResponse,
};
use axum::{
    extract::Extension,
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::PluginRunContext;
use std::{io, sync::Arc};

/// 契约已在 core-openapi 内置目录声明（导出用）；路由按 command-management 先例
/// 用方法与路径直接登记——`register_contract` 对内置契约会判自冲突。
const STATUS_PATH: &str = "/api/v2/perf/status";
const ENABLE_PATH: &str = "/api/v2/perf/enable";
const DISABLE_PATH: &str = "/api/v2/perf/disable";
const TIMELINE_PATH: &str = "/api/v2/perf/timeline";
const HOTSPOTS_PATH: &str = "/api/v2/perf/hotspots";

#[cfg(test)]
#[path = "../tests/unit/http/tests.rs"]
mod tests;

/// 插件未挂载时五条路由的 503 回退声明。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: STATUS_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "perf monitor is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: ENABLE_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "perf monitor is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: DISABLE_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "perf monitor is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: TIMELINE_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "perf monitor is not mounted",
    },
    DeclaredRoute {
        method: Method::GET,
        path: HOTSPOTS_PATH,
        plugin_id: crate::PLUGIN_ID,
        unavailable_message: "perf monitor is not mounted",
    },
];

/// 未经授权的响应。`ApiError` 转换为响应时自带 `WWW-Authenticate` 头。
fn unauthorized() -> Response {
    ApiError::bearer_required().into_response()
}

/// 处理器读取宿主鉴别结果；未鉴别的请求按 401 信封拒绝。
fn authorize(principal: Option<Extension<RequestPrincipal>>) -> Result<(), Response> {
    principal.map(|Extension(_)| ()).ok_or_else(unauthorized)
}

/// limit 非正整数的 400：错误信封与旧 zod 拒绝的形状一致。
fn invalid_limit(limit: i64) -> Response {
    ApiError::invalid_request(
        "config.invalid_request",
        format!(
            "Validation failed: query field \"limit\" — {limit} (expected: a positive integer)"
        ),
    )
    .into_response()
}

/// 为当前代次登记五条 `/api/v2/perf/*` 路由。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    state: &Arc<PerfState>,
) -> io::Result<()> {
    registrar.register(ctx, Method::GET, STATUS_PATH, {
        let state = Arc::clone(state);
        move |principal: Option<Extension<RequestPrincipal>>| {
            let state = Arc::clone(&state);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                let body: PerfStatusResponse = state.status();
                Json(body).into_response()
            }
        }
    })?;
    registrar.register(ctx, Method::POST, ENABLE_PATH, {
        let state = Arc::clone(state);
        move |principal: Option<Extension<RequestPrincipal>>| {
            let state = Arc::clone(&state);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                state.enable();
                let body = PerfEnableResponse {
                    enabled: literal_true(),
                    message: "Perf monitor enabled.".to_string(),
                };
                Json(body).into_response()
            }
        }
    })?;
    registrar.register(ctx, Method::POST, DISABLE_PATH, {
        let state = Arc::clone(state);
        move |principal: Option<Extension<RequestPrincipal>>| {
            let state = Arc::clone(&state);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                state.disable();
                let body = PerfDisableResponse {
                    enabled: literal_false(),
                    message: "Perf monitor disabled.".to_string(),
                };
                Json(body).into_response()
            }
        }
    })?;
    registrar.register(ctx, Method::GET, TIMELINE_PATH, {
        let state = Arc::clone(state);
        move |principal: Option<Extension<RequestPrincipal>>,
              query: Query<PerfTimelineQuery>| {
            let state = Arc::clone(&state);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                if let Some(limit) = query.0.limit
                    && limit <= 0
                {
                    return invalid_limit(limit);
                }
                let body = state.timeline_query(query.0.last.as_deref(), query.0.limit);
                Json(body).into_response()
            }
        }
    })?;
    registrar.register(ctx, Method::GET, HOTSPOTS_PATH, {
        let state = Arc::clone(state);
        move |principal: Option<Extension<RequestPrincipal>>,
              query: Query<PerfHotspotsQuery>| {
            let state = Arc::clone(&state);
            async move {
                if let Err(response) = authorize(principal) {
                    return response;
                }
                if let Some(limit) = query.0.limit
                    && limit <= 0
                {
                    return invalid_limit(limit);
                }
                let body = state.hotspots_query(query.0.last.as_deref(), query.0.limit);
                Json(body).into_response()
            }
        }
    })?;
    Ok(())
}

/// 固定为 `true` 的字面量布尔。
fn literal_true() -> core_wire::LiteralBool<true> {
    true.try_into().expect("the literal value is true")
}

/// 固定为 `false` 的字面量布尔。
fn literal_false() -> core_wire::LiteralBool<false> {
    false.try_into().expect("the literal value is false")
}
