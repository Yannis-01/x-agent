//! 已安装插件清单的 HTTP 边界。

//! 宿主访问中间件在请求到达这里之前完成令牌校验与浏览器来源检查；处理器只读取
//! `RequestPrincipal`，不接触令牌。响应形状与迁移前保持一致。

use crate::PluginInventoryService;
use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use axum::{
    Extension, Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::ErrorResponse;
use serde_json::{Value, json};
use std::io;

/// 插件未挂载时仍对外声明清单路由，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[DeclaredRoute {
    method: Method::GET,
    path: "/api/v1/plugins",
    plugin_id: crate::PLUGIN_ID,
    unavailable_message: "extension management is not mounted",
}];

fn unauthorized() -> Response {
    let status = StatusCode::UNAUTHORIZED;
    (
        status,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(
            ErrorResponse::new("permission_denied", "Bearer token required", false)
                .with_status(status),
        ),
    )
        .into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "plugin inventory is unavailable",
            true,
        )),
    )
        .into_response()
}

fn no_store(body: Json<Value>) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], body).into_response()
}

impl PluginInventoryService {
    /// `GET /api/v1/plugins`：任何已鉴别的调用者都可以读取清单。
    async fn list(&self, principal: Option<RequestPrincipal>) -> Response {
        if principal.is_none() {
            return unauthorized();
        }
        let Some(source) = self.source() else {
            return no_store(Json(json!({
                "configured": false,
                "verified": [],
                "rejected": [],
            })));
        };
        let source = source.clone();
        // 验签与目录读取在阻塞池执行，避免占住异步工作线程。
        let listed = tokio::task::spawn_blocking(move || source.list_verified()).await;
        let Ok(Ok(list)) = listed else {
            return unavailable();
        };
        no_store(Json(json!({
            "configured": true,
            "verified": list.verified,
            "rejected": list.rejected,
        })))
    }
}

/// 为当前代次登记清单路由。登记失败会阻止插件激活。
pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    service: PluginInventoryService,
) -> io::Result<()> {
    registrar.register(
        ctx,
        Method::GET,
        "/api/v1/plugins",
        move |principal: Option<Extension<RequestPrincipal>>| {
            let service = service.clone();
            async move {
                service
                    .list(principal.map(|Extension(principal)| principal))
                    .await
            }
        },
    )
}
