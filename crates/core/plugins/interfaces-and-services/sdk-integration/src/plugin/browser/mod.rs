//! 浏览器认证与浏览器事件连接的 HTTP 协议边界。
//!
//! 宿主访问中间件负责令牌、Origin、CSRF 与限流；这里的处理器只读取请求扩展里的
//! [`RequestPrincipal`] 和 [`BrowserIssueSource`]，并通过契约服务在运行时取得设备凭据
//! 与会话服务。迁移前两组接口的语义如下，迁移后逐项保持：
//!
//! - `POST /api/v1/auth/browser/redeem` 不要求 Bearer 身份，但要求浏览器 Origin，并使用
//!   独立的兑换限流桶。一次性引导码重复使用、过期或不匹配时返回 401
//!   `permission_denied`（`browser exchange rejected`）；设备凭据服务缺席或签发失败返回
//!   503 `unavailable`。
//! - `POST /api/v1/auth/browser/issue` 要求 Bootstrap 作用域，且不得带 Origin。只有真实的
//!   启动器令牌或设备 Bootstrap 令牌可以签发；其他情况返回 403 `permission_denied`
//!   （`native browser bootstrap permission required`）。成功返回 201 与 `no-store`。
//! - `POST /api/v1/sessions/{session_id}/events/ws-ticket` 要求 Read 作用域的设备令牌，
//!   并校验 Origin、CSRF 与会话归属。启动器令牌返回 401 `permission_denied`
//!   （`browser device required`）；会话不存在或无归属返回 404 `not_found`；票据池满返回
//!   429 `rate_limited`。
//! - `GET /api/v1/sessions/{session_id}/events/browser-ws` 只接受一次性票据。票据必须属于
//!   同一会话和原设备，且原设备仍具备 Read 权限；否则返回 401 `permission_denied`
//!   （`valid browser WebSocket ticket required`）。升级与连接生命周期由宿主提供的事件流
//!   处理器负责，本组件只完成票据校验并移交连接。

mod auth;
mod tickets;

use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use axum::{
    extract::{DefaultBodyLimit, Request},
    handler::Handler,
    http::HeaderMap,
    response::Response,
};
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use futures_util::future::BoxFuture;
use identity_and_credentials_contracts::services::DeviceCredentials;
use std::{convert::Infallible, io, sync::Arc};

pub use auth::{BrowserIssueSource, ISSUE_PATH, REDEEM_PATH, csrf_matches, native_required};
pub(crate) use auth::LauncherIssuer;
pub use tickets::{
    BrowserConnection, BrowserLease, PROTOCOL, SOCKET_PATH, TICKET_PATH, invalid_ticket,
};

/// 浏览器认证与连接接口在插件未挂载时仍然对外声明，返回与迁移前一致的 503。
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::POST,
        path: REDEEM_PATH,
        plugin_id: "codeagent.browser-routes",
        unavailable_message: "browser exchange is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: ISSUE_PATH,
        plugin_id: "codeagent.browser-routes",
        unavailable_message: "browser exchange is unavailable",
    },
    DeclaredRoute {
        method: Method::POST,
        path: TICKET_PATH,
        plugin_id: "codeagent.browser-routes",
        unavailable_message: "browser WebSocket unavailable",
    },
    DeclaredRoute {
        method: Method::GET,
        path: SOCKET_PATH,
        plugin_id: "codeagent.browser-routes",
        unavailable_message: "browser WebSocket unavailable",
    },
];

/// 读取宿主中间件已经鉴别过的 Bearer 令牌。这里不重复校验令牌。
pub(super) fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// 宿主提供的 WebSocket 升级与事件流处理器。
///
/// 组件在票据校验通过后把 [`BrowserConnection`] 放入请求扩展，再把原始请求交给该处理器；
/// 升级响应、游标错误与连接内的撤销检查仍由宿主实现。
pub type BrowserStreamHandler =
    Arc<dyn Fn(Request) -> BoxFuture<'static, Response> + Send + Sync>;

/// 浏览器路由组件的配置。
#[derive(Clone)]
pub struct BrowserRoutesConfig {
    pub stream: BrowserStreamHandler,
    /// 是否登记浏览器 WebSocket 票据与升级路由；与宿主的 `transport.websocket` 一致。
    pub websocket: bool,
}

/// 一个已激活代次的浏览器路由状态。
#[derive(Clone)]
pub(super) struct BrowserState {
    pub(super) context: Context,
    pub(super) origin: String,
    pub(super) issuer: LauncherIssuer,
    pub(super) tickets: tickets::BrowserTickets,
}

/// 登记浏览器认证与浏览器连接路由的插件组件。
pub struct BrowserRoutesPlugin;

impl BrowserRoutesPlugin {
    /// 浏览器路由组件在 Cordis 目录中的名称。
    pub const NAME: &'static str = "codeagent.browser-routes";
}

impl Plugin for BrowserRoutesPlugin {
    type Config = BrowserRoutesConfig;
    type Input = BrowserRoutesConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        Self::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<HttpServerService>()
            .optional::<DeviceCredentials>()
            .optional::<SessionService>()
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> io::Result<()> {
        let Ok(http) = ctx.service_snapshot::<HttpServerService>() else {
            return Ok(());
        };
        let registrar = http.registrar_for(&ctx)?;
        let state = BrowserState {
            context: ctx.context().clone(),
            origin: local_origin(&http)?,
            issuer: LauncherIssuer::default(),
            tickets: tickets::BrowserTickets::default(),
        };
        register(
            &ctx,
            &registrar,
            state,
            config.stream.clone(),
            config.websocket,
        )
    }
}

/// 按实际监听地址计算浏览器 Origin；默认 HTTP 端口省略 `:80`。
fn local_origin(http: &HttpServerService) -> io::Result<String> {
    let address = http.0.local_addr()?;
    let authority = address.to_string();
    let standard_authority = (address.port() == 80).then(|| {
        authority
            .strip_suffix(":80")
            .expect("socket address contains port")
            .to_owned()
    });
    Ok(format!(
        "http://{}",
        standard_authority.as_deref().unwrap_or(&authority)
    ))
}

/// 为当前代次登记全部浏览器路由。任何一条登记失败都会阻止插件激活。
fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    state: BrowserState,
    stream: BrowserStreamHandler,
    websocket: bool,
) -> io::Result<()> {
    let redeem = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        REDEEM_PATH,
        (move |headers: HeaderMap, body: axum::Json<auth::BrowserExchange>| {
            let state = redeem.clone();
            async move { auth::redeem(state, headers, body.0).await }
        })
        .layer(DefaultBodyLimit::max(2048)),
    )?;

    let issue = state.clone();
    registrar.register(
        ctx,
        Method::POST,
        ISSUE_PATH,
        (move |headers: HeaderMap,
               source: Option<axum::Extension<BrowserIssueSource>>,
               body: auth::WriteJson<auth::IssueBrowserCode>| {
            let state = issue.clone();
            async move {
                auth::issue(
                    state,
                    headers,
                    source.map(|axum::Extension(source)| source),
                    body.0,
                )
                .await
            }
        })
        .layer(DefaultBodyLimit::max(128)),
    )?;

    if websocket {
        let ticket = state.clone();
        registrar.register(
            ctx,
            Method::POST,
            TICKET_PATH,
            (move |path: axum::extract::Path<String>,
                   headers: HeaderMap,
                   principal: Option<axum::Extension<RequestPrincipal>>,
                   body: auth::WriteJson<tickets::TicketRequest>| {
                let state = ticket.clone();
                async move {
                    tickets::issue(
                        state,
                        path.0,
                        headers,
                        principal.map(|axum::Extension(principal)| principal),
                        body.0,
                    )
                    .await
                }
            })
            .layer(DefaultBodyLimit::max(64)),
        )?;

        let socket = state;
        registrar.register(
            ctx,
            Method::GET,
            SOCKET_PATH,
            move |path: axum::extract::Path<String>,
                  headers: HeaderMap,
                  request: Request| {
                let state = socket.clone();
                let stream = stream.clone();
                async move { tickets::socket(state, stream, path.0, headers, request).await }
            },
        )?;
    }

    Ok(())
}
