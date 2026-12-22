//! 实际监听入口的来源和凭据校验。

use super::maintenance_credentials::{MaintenanceCredentials, MaintenanceOperator};
use super::rate_limit::{AdmitError, Exhaustion, TokenBucket};
use super::scoped_operator_token::ScopedOperatorToken;
use super::stop_control::{self, TrustedLauncher};
use crate::{
    ErrorResponse, RequestIdentity, ServerState, browser_auth, device_credentials::TokenScope,
};
use axum::{
    Json,
    extract::Request,
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use core_runtime_services::http_server::{
    DeviceIdentity, NativeResidentClient, RequestPrincipal, TrustedTraceClient,
};
use std::{
    fs::File,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::{Semaphore, watch};

impl From<&RequestIdentity> for RequestPrincipal {
    fn from(identity: &RequestIdentity) -> Self {
        match identity {
            // 未配置启动器口令时服务把请求一律鉴别为 Launcher，这里保持同样的语义。
            RequestIdentity::Launcher => Self::Launcher,
            RequestIdentity::Device { owner_id, .. } => Self::Device {
                owner_id: owner_id.clone(),
            },
        }
    }
}

impl core_bootstrap_transport::media::MediaReadAccess for LocalAccess {
    fn can_read(&self, headers: &HeaderMap, session: &str) -> bool {
        LocalAccess::can_read(self, headers, session)
    }
}

mod business;
pub(super) mod detached_writes;
mod rate_audit;
mod resources;
use detached_writes::{DetachedWritePermit, DetachedWrites};

#[derive(Clone)]
pub(super) struct SdkHealthRoutes;

type WriteRejection = (StatusCode, Box<ErrorResponse>);

#[derive(Clone)]
pub(crate) enum TrustedPluginOperator {
    Launcher,
    Managed(String),
    Device(String),
}

#[derive(Clone)]
pub(crate) enum TrustedProfileOperator {
    Launcher,
    Managed(String),
}

fn profile_operator_route(method: &Method, path: &str) -> bool {
    (*method == Method::GET
        && matches!(
            path,
            "/api/v1/admin/profile" | "/api/v1/admin/model-credential"
        ))
        || (*method == Method::POST
            && matches!(
                path,
                "/api/v1/admin/profile/update"
                    | "/api/v1/admin/profile/rollback"
                    | "/api/v1/admin/model-credential/rotate"
            ))
}

#[derive(Clone)]
pub(crate) struct LocalAccess {
    pub(crate) gate: super::host_activity::Gate,
    authority: String,
    origin: String,
    standard_authority: Option<String>,
    state: Arc<ServerState>,
    writes: Arc<Mutex<TokenBucket>>,
    browser_exchanges: Arc<Mutex<TokenBucket>>,
    rate_audit_inflight: Arc<Semaphore>,
    detached_writes: DetachedWrites,
    business_writes: DetachedWrites,
    maintenance: bool,
    maintenance_credentials: Option<MaintenanceCredentials>,
    emergency_credentials: Option<ScopedOperatorToken>,
    _instance_lock: Arc<File>,
    shutdown: watch::Receiver<bool>,
}

fn session_visible(state: &ServerState, session_id: &str) -> bool {
    state
        .lifecycle_context()
        .and_then(|context| {
            context
                .get::<context_management_contracts::session::service::SessionService>()
                .ok()
        })
        .and_then(|sessions| {
            sessions
                .call(|service, _| {
                    service
                        .api
                        .get_cwd(&core_contracts::SessionId::from(session_id.to_owned()))
                        .is_ok()
                })
                .ok()
        })
        .unwrap_or(false)
}

impl LocalAccess {
    pub(super) fn origin(&self) -> &str {
        &self.origin
    }

    pub(super) fn resident_device(&self) -> Option<&super::host_activity::ResidentDevice> {
        self.state.host.resident.as_ref()
    }

    pub(crate) fn instance_lease(&self) -> Arc<File> {
        self._instance_lock.clone()
    }

    pub(crate) fn is_maintenance(&self) -> bool {
        self.maintenance || self.has_primary_fault() || self.business_writes.is_paused()
    }

    pub(super) fn pending_writes(&self) -> usize {
        self.detached_writes.in_flight() + self.business_writes.in_flight()
    }

    pub(super) fn business_writes(&self) -> DetachedWrites {
        self.business_writes.clone()
    }

    fn has_primary_fault(&self) -> bool {
        self.state
            .storage
            .as_ref()
            .is_some_and(|store| store.runtime_fault().is_some())
    }

    pub(super) fn new(
        addr: SocketAddr,
        state: ServerState,
        mut bucket: TokenBucket,
        maintenance: bool,
        instance_lock: Arc<File>,
        shutdown: watch::Receiver<bool>,
    ) -> Self {
        let authority = addr.to_string();
        // 浏览器序列化默认 HTTP 端口时会省略 :80。
        let standard_authority = (addr.port() == 80).then(|| {
            authority
                .strip_suffix(":80")
                .expect("socket address contains port")
                .to_owned()
        });
        let origin = format!(
            "http://{}",
            standard_authority.as_deref().unwrap_or(&authority)
        );
        if maintenance {
            bucket.freeze_profile();
        }
        Self {
            gate: Default::default(),
            authority,
            origin,
            standard_authority,
            state: Arc::new(state),
            browser_exchanges: Arc::new(Mutex::new(bucket.clone())),
            rate_audit_inflight: Arc::new(Semaphore::new(1)),
            writes: Arc::new(Mutex::new(bucket)),
            detached_writes: DetachedWrites::default(),
            business_writes: DetachedWrites::default(),
            maintenance,
            maintenance_credentials: None,
            emergency_credentials: None,
            _instance_lock: instance_lock,
            shutdown,
        }
    }

    pub(super) fn with_maintenance_credentials(
        mut self,
        credentials: Option<MaintenanceCredentials>,
    ) -> Self {
        self.maintenance_credentials = credentials;
        self
    }

    pub(super) fn with_emergency_credentials(
        mut self,
        credentials: Option<ScopedOperatorToken>,
    ) -> Self {
        self.emergency_credentials = credentials;
        self
    }

    pub(super) fn authorizes_managed_emergency(&self, headers: &HeaderMap) -> bool {
        self.emergency_credentials
            .as_ref()
            .is_some_and(|token| token.authorizes(headers))
    }

    /// 升级后的 WebSocket 写入与 HTTP 写入共用维护、停机和限流状态。
    pub(crate) fn authorize_ws_write(
        &self,
        headers: &HeaderMap,
        session_id: &str,
    ) -> Result<DetachedWritePermit, WriteRejection> {
        if self.has_primary_fault() {
            return Err(primary_fault_rejection());
        }
        let actor = self.authorize_live_session(headers, session_id, TokenScope::Write)?;
        if let Some(journal) = &self.state.host.execution_recovery
            && journal
                .requires_activation(session_id)
                .map_err(|_| writes_paused())?
        {
            let status = StatusCode::FORBIDDEN;
            return Err((
                status,
                Box::new(
                    ErrorResponse::new(
                        "permission_denied",
                        "work item commands require an HTTP activation",
                        false,
                    )
                    .with_status(status),
                ),
            ));
        }
        self.authorize_mutation(&self.writes, false, |sample| {
            rate_audit::log(&sample, "websocket");
            let scope = rate_audit::ResourceScope::for_session(session_id);
            self.schedule_rate_audit(actor, scope, sample, "websocket", false);
        })?;
        self.business_writes.admit().ok_or_else(writes_paused)
    }

    pub(crate) fn admit_emergency_write(&self) -> Option<DetachedWritePermit> {
        if *self.shutdown.borrow() {
            return None;
        }
        self.detached_writes.admit()
    }

    pub(super) fn emergency_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown.clone()
    }

    /// 等待升级连接和已提交的紧急撤销，覆盖客户端提前断开的写入。
    pub(crate) async fn drain_detached_writes(&self) {
        tokio::join!(
            self.detached_writes.close_and_drain(),
            self.business_writes.close_and_drain(),
        );
    }

    pub(crate) fn can_read(&self, headers: &HeaderMap, session_id: &str) -> bool {
        self.authorize_ws_read(headers, session_id).is_ok()
    }

    pub(crate) fn authorize_ws_read(
        &self,
        headers: &HeaderMap,
        session_id: &str,
    ) -> Result<(), WriteRejection> {
        self.authorize_live_session(headers, session_id, TokenScope::Read)
            .map(|_| ())
    }

    pub(crate) fn credential_revocations(&self) -> Option<tokio::sync::watch::Receiver<()>> {
        self.state
            .devices
            .as_ref()
            .map(|devices| devices.revocations())
    }

    fn authorize_live_session(
        &self,
        headers: &HeaderMap,
        session_id: &str,
        scope: TokenScope,
    ) -> Result<RequestIdentity, WriteRejection> {
        let Some(identity) = self.state.identify(headers, scope) else {
            let status = StatusCode::UNAUTHORIZED;
            return Err((
                status,
                Box::new(
                    ErrorResponse::new("permission_denied", "Bearer token required", false)
                        .with_status(status),
                ),
            ));
        };
        // 控制帧没有 HTTP 请求头，因此浏览器写入使用握手时携带的 CSRF proof。
        if scope == TokenScope::Write
            && matches!(&identity, RequestIdentity::Device { .. })
            && headers.contains_key(header::ORIGIN)
            && !browser_auth::csrf_matches(&self.state, headers)
        {
            let status = StatusCode::FORBIDDEN;
            return Err((
                status,
                Box::new(
                    ErrorResponse::new("permission_denied", "browser CSRF proof required", false)
                        .with_status(status),
                ),
            ));
        }
        let identity_allowed =
            matches!(identity, RequestIdentity::Launcher) || identity.session_owner().is_some();
        let visible = identity_allowed && session_visible(&self.state, session_id);
        if !visible {
            return Err((
                StatusCode::NOT_FOUND,
                Box::new(ErrorResponse::new("not_found", "resource not found", false)),
            ));
        }
        Ok(identity)
    }

    fn authorize_mutation(
        &self,
        bucket: &Mutex<TokenBucket>,
        maintenance_allowed: bool,
        observe: impl FnOnce(Exhaustion),
    ) -> Result<(), WriteRejection> {
        let unavailable = |detail| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Box::new(ErrorResponse::new("unavailable", detail, true)),
            )
        };
        if *self.shutdown.borrow() {
            return Err(unavailable("local service is shutting down"));
        }
        if self.has_primary_fault() && !maintenance_allowed {
            return Err(primary_fault_rejection());
        }
        if self.maintenance && !maintenance_allowed {
            return Err(unavailable("startup recovery requires maintenance"));
        }
        if self.business_writes.is_paused() && !maintenance_allowed {
            return Err(writes_paused());
        }
        let (admission, evidence) = {
            let mut bucket = bucket
                .lock()
                .map_err(|_| unavailable("local write limiter unavailable"))?;
            let admission = bucket.admit(Instant::now());
            let evidence = match admission {
                Err(AdmitError::Exhausted(retry_after)) => bucket.observe_exhaustion(retry_after),
                _ => None,
            };
            (admission, evidence)
        };
        match admission {
            Ok(()) => Ok(()),
            Err(AdmitError::Exhausted(retry_after)) => {
                if let Some(evidence) = evidence {
                    observe(evidence);
                }
                let mut problem =
                    ErrorResponse::new("rate_limited", "local write rate exceeded", true);
                problem.retry_after = Some(retry_after);
                Err((StatusCode::TOO_MANY_REQUESTS, Box::new(problem)))
            }
            Err(AdmitError::ProfileUnavailable) => {
                Err(unavailable("local profile service unavailable"))
            }
        }
    }
}

fn writes_paused() -> WriteRejection {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Box::new(ErrorResponse::new(
            "unavailable",
            "local service is not accepting writes",
            true,
        )),
    )
}

fn request_source(
    access: &LocalAccess,
    headers: &HeaderMap,
) -> Result<(bool, bool), Box<Response>> {
    let mut hosts = headers.get_all(header::HOST).iter();
    let expected_host = hosts
        .next()
        .and_then(|host| host.to_str().ok())
        .is_some_and(|host| {
            host == access.authority || access.standard_authority.as_deref() == Some(host)
        })
        && hosts.next().is_none();
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let browser_origin = origins.next();
    let expected_origin = browser_origin.is_none_or(|origin| origin == access.origin.as_str())
        && origins.next().is_none();
    let native_request = browser_origin.is_none()
        && !headers
            .keys()
            .any(|name| name.as_str().starts_with("sec-fetch-"));
    if !expected_host || !expected_origin {
        let status = StatusCode::FORBIDDEN;
        return Err(agent_plugin_http::ApiError::from_status(
            status,
            "permission_denied",
            "local origin or host rejected",
        )
        .into_response()
        .into());
    }
    Ok((native_request, browser_origin.is_some()))
}

fn maintenance_write(
    access: &LocalAccess,
    parts: &axum::http::request::Parts,
) -> Option<super::operator_maintenance::MaintenanceWrite> {
    access
        .business_writes
        .paused_epoch()
        .filter(|_| {
            parts.method == Method::POST
                && (parts.uri.path() == super::manual_backup::PATH
                    || parts
                        .extensions
                        .get::<axum::extract::MatchedPath>()
                        .is_some_and(|pattern| {
                            crate::plugin_admin::is_operator_route(&parts.method, pattern.as_str())
                        }))
        })
        .map(super::operator_maintenance::MaintenanceWrite)
}

fn matched_route(parts: &axum::http::request::Parts, route: &str) -> bool {
    parts
        .extensions
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|pattern| pattern.as_str() == route)
}

fn path_matches_template(actual: &str, template: &str) -> bool {
    let mut actual = actual.trim_matches('/').split('/');
    let mut template = template.trim_matches('/').split('/');
    loop {
        match (actual.next(), template.next()) {
            (None, None) => return true,
            (Some(actual), Some(template))
                if template.starts_with('{') && template.ends_with('}') || actual == template =>
            {
                continue;
            }
            _ => return false,
        }
    }
}

pub(super) async fn check(access: LocalAccess, request: Request, next: Next) -> Response {
    // 使用实际监听地址验证 Host 和浏览器 Origin，避免其他站点借用回环服务。
    let (mut parts, body) = request.into_parts();
    let headers = &parts.headers;
    let (native_request, has_origin) = match request_source(&access, headers) {
        Ok(source) => source,
        Err(response) => return *response,
    };
    let path = parts.uri.path();
    // 这个精确入口仅允许票据鉴权，由升级处理器核对会话及原设备。
    if parts.method == Method::GET
        && (matched_route(&parts, crate::browser_socket::SOCKET_PATH)
            // 浏览器套接字由插件代次登记，请求没有 MatchedPath；按路径模板识别。
            || path_matches_template(path, crate::browser_socket::SOCKET_PATH))
    {
        parts.extensions.insert(access);
        return next.run(Request::from_parts(parts, body)).await;
    }
    // These two immutable assets carry no user or workspace data. Matching
    // the registered route avoids authorizing a fallback handler by prefix.
    if parts.method == Method::GET
        && (matched_route(&parts, core_bootstrap_transport::web_client::PAGE)
            || matched_route(&parts, core_bootstrap_transport::web_client::SCRIPT))
    {
        parts
            .extensions
            .insert(codeagent_plugin_http_server::middleware::SkipRequestDirectory);
        return next.run(Request::from_parts(parts, body)).await;
    }
    let public_health = path == "/health"
        || (parts.method == Method::GET
            && parts.extensions.get::<SdkHealthRoutes>().is_some()
            && (matched_route(&parts, "/api/v1/global/health")
                || matched_route(&parts, "/api/v2/global/health")));
    let route = match BearerRoute::classify(&access, &parts, native_request, has_origin) {
        Ok(route) => route,
        Err(response) => return *response,
    };
    let is_exchange = parts.method == Method::POST && path == browser_auth::REDEEM_PATH;
    let mut audit_actor = None;
    if is_exchange {
        if !has_origin {
            return agent_plugin_http::ApiError::from_status(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "browser origin required",
            )
            .into_response();
        }
        // 未认证的引导兑换使用独立桶，失败尝试不会挤占现有客户端的写额度。
        if let Err(rejection) =
            access.authorize_mutation(&access.browser_exchanges, false, |sample| {
                rate_audit::log(&sample, "browser_exchange");
            })
        {
            return write_rejection(rejection);
        }
    } else if route.is_plugin_emergency && access.authorizes_managed_emergency(headers) {
        // 专用摘要只匹配应急路由，完全独立于主库和通用设备身份。
        parts
            .extensions
            .insert(super::plugin_emergency::NativeEmergencyOperator::Managed);
    } else if access.is_maintenance()
        && access
            .maintenance_credentials
            .as_ref()
            .is_some_and(|credentials| credentials.authorizes(&parts.method, path, headers))
    {
        parts.extensions.insert(MaintenanceOperator);
    } else if route.is_write || !public_health {
        audit_actor = match authorize_bearer(&access, &mut parts, route).await {
            Ok(identity) => Some(identity),
            Err(response) => return *response,
        };
    }
    // 状态面板是维护期间的退出入口。可信停机使用独立权限，不占普通写入限额。
    let mut exhaustion = None;
    let maintenance_allowed = route.is_maintenance_ack
        || route.is_maintenance_control
        || route.maintenance_write.is_some();
    if route.is_write
        && !is_exchange
        && !route.is_stop
        && !route.is_plugin_emergency
        && let Err(rejection) =
            access.authorize_mutation(&access.writes, maintenance_allowed, |sample| {
                exhaustion = Some(sample)
            })
    {
        if let Some(sample) = exhaustion {
            rate_audit::log(&sample, "http");
            if let Some(actor) = audit_actor {
                let scope = rate_audit::ResourceScope::from_http(&mut parts).await;
                access.schedule_rate_audit(actor, scope, sample, "http", maintenance_allowed);
            }
        }
        return write_rejection(rejection);
    }
    let lease = if public_health {
        None
    } else {
        use super::host_activity::AdmissionKind;
        let kind = if route.is_write && !route.is_stop {
            AdmissionKind::mutation(&parts.method, parts.uri.path())
        } else {
            AdmissionKind::Read
        };
        let Some(lease) = access
            .gate
            .enter_request(kind, access.state.host.handoff.as_deref())
        else {
            return agent_plugin_http::ApiError::from_status(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "service unavailable",
            )
            .into_response();
        };
        Some(lease)
    };
    parts.extensions.insert(if access.is_maintenance() {
        super::ServiceState::Maintenance
    } else {
        super::ServiceState::Ready
    });
    parts.extensions.insert(if access.is_maintenance() {
        core_bootstrap_transport::Readiness::Maintenance
    } else {
        core_bootstrap_transport::Readiness::Ready
    });
    if route.is_write
        && !route.is_stop
        && !route.is_plugin_emergency
        && !route.is_maintenance_control
        && route.maintenance_write.is_none()
        && !route.is_maintenance_ack
    {
        let response = business::run(access, Request::from_parts(parts, body), next).await;
        return match lease {
            Some(lease) => lease.hold(response),
            None => response,
        };
    }
    if public_health {
        parts
            .extensions
            .insert(codeagent_plugin_http_server::middleware::SkipRequestDirectory);
    }
    let principal = parts.extensions.get::<RequestPrincipal>().cloned();
    parts.extensions.insert(access);
    let response = core_runtime_services::llm::with_model_route_principal(
        principal,
        next.run(Request::from_parts(parts, body)),
    )
    .await;
    match lease {
        Some(lease) => lease.hold(response),
        None => response,
    }
}

#[derive(Clone, Copy)]
struct BearerRoute {
    is_browser_issue: bool,
    is_write: bool,
    is_credential_revocation: bool,
    is_ws_ticket: bool,
    native_request: bool,
    is_revoke_device: bool,
    is_logout: bool,
    is_stop: bool,
    is_maintenance_control: bool,
    is_plugin_emergency: bool,
    is_maintenance_ack: bool,
    is_status: bool,
    has_origin: bool,
    maintenance_write: Option<super::operator_maintenance::MaintenanceWrite>,
}

/// 只读旁路端点：契约把它们声明为 `sessions:read`（结果不写会话历史、不破坏前缀缓存），
/// 但传输层是 POST，通用的「写方法需要写作用域」规则会把只读令牌挡在外面。
///
/// 只承认精确匹配的路由模式，不做前缀/包含匹配，避免把其它 POST 路由一并降级。
fn is_read_only_side_channel(method: &Method, matched_path: &str) -> bool {
    *method == Method::POST
        && matches!(
            matched_path,
            "/api/v2/session/{sessionID}/suggestion" | "/api/v2/session/{sessionID}/recap"
        )
}

impl BearerRoute {
    fn classify(
        access: &LocalAccess,
        parts: &axum::http::request::Parts,
        native_request: bool,
        has_origin: bool,
    ) -> Result<Self, Box<Response>> {
        let path = parts.uri.path();
        let headers = &parts.headers;
        let is_write = matches!(
            parts.method,
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE
        );
        let is_ws_ticket = parts.method == Method::POST
            && (matched_route(parts, crate::browser_socket::TICKET_PATH)
                // 票据路由由插件代次登记，请求没有 MatchedPath；按路径模板识别。
                || path_matches_template(path, crate::browser_socket::TICKET_PATH));
        let is_browser_issue = parts.method == Method::POST && path == browser_auth::ISSUE_PATH;
        let sdk_stop = parts.method == Method::POST && matched_route(parts, stop_control::SDK_PATH);
        let host_stop =
            parts.method == Method::POST && matched_route(parts, stop_control::HOST_STOP);
        let is_stop =
            (parts.method == Method::POST && path == stop_control::PATH) || sdk_stop || host_stop;
        let is_maintenance_control = super::operator_maintenance::is_route(&parts.method, path);
        let maintenance_write = maintenance_write(access, parts);
        let native_operator = native_request
            && !headers.contains_key(header::COOKIE)
            && !headers.contains_key("x-codeagent-csrf");
        if (sdk_stop || host_stop || is_maintenance_control || maintenance_write.is_some())
            && !native_operator
        {
            return Err(stop_control::launcher_required().into());
        }
        let is_plugin_emergency =
            parts.method == Method::POST && matched_route(parts, super::plugin_emergency::PATH);
        if is_plugin_emergency && !native_operator {
            return Err(super::plugin_emergency::forbidden().into());
        }
        let is_status = parts.method == Method::GET && path == "/api/v1/status";
        let is_logout =
            parts.method == Method::POST && path == super::credential_revocation::LOGOUT;
        let is_revoke_device = parts.method == Method::POST
            && parts
                .extensions
                .get::<axum::extract::MatchedPath>()
                .is_some_and(|path| path.as_str() == super::credential_revocation::REVOKE_DEVICE);
        let is_credential_revocation = is_logout || is_revoke_device;
        if (is_revoke_device && !native_request) || (is_logout && !native_request && !has_origin) {
            return Err(super::credential_revocation::forbidden().into());
        }
        let is_maintenance_ack = access.is_maintenance()
            && parts.method == Method::POST
            && matched_route(parts, crate::notifications::ACKNOWLEDGE_PATH);
        if is_browser_issue && has_origin {
            return Err(browser_auth::native_required().into());
        }
        Ok(Self {
            is_browser_issue,
            is_write,
            is_credential_revocation,
            is_ws_ticket,
            native_request,
            is_revoke_device,
            is_logout,
            is_stop,
            is_maintenance_control,
            is_plugin_emergency,
            is_maintenance_ack,
            is_status,
            has_origin,
            maintenance_write,
        })
    }
}

// 插件由宿主的 fallback 派发。鉴权先于派发，尚无 Axum 路由模板，按同一份声明匹配。
fn model_management_path(parts: &axum::http::request::Parts) -> &str {
    use codeagent_plugin_http_server::DeclaredRoutes;
    static ROUTES: std::sync::LazyLock<DeclaredRoutes> = std::sync::LazyLock::new(|| {
        DeclaredRoutes::new(
            codeagent_plugin_model_custom::HTTP_ROUTES
                .iter()
                .chain(codeagent_plugin_model_selection::HTTP_ROUTES),
        )
        .expect("model route declarations must be unique")
    });
    if let Some(path) = parts.extensions.get::<axum::extract::MatchedPath>() {
        return path.as_str();
    }
    let method = if parts.method == Method::HEAD {
        &Method::GET
    } else {
        &parts.method
    };
    ROUTES
        .get(method, parts.uri.path())
        .map_or("", |route| route.path)
}

async fn authorize_bearer(
    access: &LocalAccess,
    parts: &mut axum::http::request::Parts,
    route: BearerRoute,
) -> Result<RequestIdentity, Box<Response>> {
    let BearerRoute {
        is_browser_issue,
        is_write,
        is_credential_revocation,
        is_ws_ticket,
        native_request,
        is_revoke_device,
        is_logout,
        is_stop,
        is_maintenance_control,
        is_plugin_emergency,
        is_maintenance_ack,
        is_status,
        has_origin,
        maintenance_write,
    } = route;
    let model_management_path = model_management_path(parts);
    let config_providers =
        codeagent_plugin_model_selection::is_config_providers_path(model_management_path);
    let needs_providers_read =
        codeagent_plugin_model_custom::is_provider_read(&parts.method, model_management_path)
            || matches!(parts.method, Method::GET | Method::HEAD)
                && (config_providers
                    || matches!(
                        model_management_path,
                        crate::model_http::MODELS_PATH | crate::model_http::DEFAULT_MODEL_PATH
                    ));
    let needs_providers_write =
        codeagent_plugin_model_custom::is_provider_write(&parts.method, model_management_path);
    let scope = if is_browser_issue {
        TokenScope::Bootstrap
    } else if needs_providers_read {
        TokenScope::ProvidersRead
    } else if needs_providers_write {
        TokenScope::ProvidersWrite
    } else if is_write
        && !is_credential_revocation
        && !is_ws_ticket
        && !is_read_only_side_channel(&parts.method, model_management_path)
    {
        TokenScope::Write
    } else {
        TokenScope::Read
    };
    let state = access.state.clone();
    let headers = parts.headers.clone();
    let matched_path = parts.extensions.get::<axum::extract::MatchedPath>();
    let plugin_route = matched_path.is_some_and(|pattern| {
        crate::plugin_admin::is_operator_route(&parts.method, pattern.as_str())
    });
    let can_manage_plugin = !has_origin && plugin_route;
    // 此路由的 Axum 模式允许任意操作名。专用令牌只识别可审计的精确方法和路径。
    let can_manage_profile =
        native_request && profile_operator_route(&parts.method, parts.uri.path());
    let can_approve = matched_path.is_some_and(|pattern| {
        let path = pattern.as_str();
        (parts.method == Method::POST
            && ((path == crate::approval::owner::RESPOND_PATH && !has_origin)
                || (path == "/api/v1/approvals/{approval_id}/renew" && native_request)))
            || (parts.method == Method::GET
                && path == crate::approval::renewal::CANDIDATES_PATH
                && native_request)
    });
    let identity = identify_bearer(
        state,
        headers,
        scope,
        is_credential_revocation,
        can_approve,
        can_manage_plugin,
        can_manage_profile,
    )
    .await;
    let Some((identity, authenticated_scope)) = identity else {
        let path = parts.uri.path();
        if path.starts_with("/api/v1/") || path.starts_with("/api/v2/") {
            let error = if parts.headers.contains_key(header::AUTHORIZATION) {
                agent_plugin_http::ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    agent_plugin_http::ApiErrorCode::Unauthorized,
                    "Bearer token required",
                )
                .expect("401 allows unauthorized")
                .with_error_code("auth.invalid_request")
            } else {
                agent_plugin_http::ApiError::bearer_required()
            };
            return Err(Box::new(error.into_response()));
        }
        let status = StatusCode::UNAUTHORIZED;
        return Err((
            status,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(
                ErrorResponse::new("permission_denied", "Bearer token required", false)
                    .with_status(status),
            ),
        )
            .into_response()
            .into());
    };
    let is_launcher =
        matches!(identity, RequestIdentity::Launcher) && access.state.auth_token.is_some();
    if needs_providers_read
        && authenticated_scope != scope
        && !(native_request
            && (config_providers || model_management_path == crate::model_http::DEFAULT_MODEL_PATH)
            && access
                .state
                .is_native_resident_client(&identity, &parts.headers))
    {
        return Err(crate::model_http::missing_catalog_scope().into());
    }
    if needs_providers_write && authenticated_scope != scope {
        return Err(agent_plugin_http::ApiError::from_status(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "providers:write is required",
        )
        .into_response()
        .into());
    }
    if (is_revoke_device && !is_launcher)
        || (is_logout && !matches!(&identity, RequestIdentity::Device { .. }))
    {
        return Err(super::credential_revocation::forbidden().into());
    }
    if (is_stop || is_maintenance_control || maintenance_write.is_some()) && !is_launcher {
        return Err(stop_control::launcher_required().into());
    }
    if is_plugin_emergency {
        if !is_launcher {
            return Err(super::plugin_emergency::forbidden().into());
        }
        if *access.shutdown.borrow() {
            return Err(super::plugin_emergency::unavailable().into());
        }
        // P0 使用独立撤销账本，主库停写和普通命令限流不能阻挡已鉴权的应急动作。
        parts
            .extensions
            .insert(super::plugin_emergency::NativeEmergencyOperator::Launcher);
    }
    if is_maintenance_ack {
        if !is_launcher || !native_request {
            return Err(stop_control::launcher_required().into());
        }
        // 维护告警不使用业务库鉴权或确认，只接纳原生启动器及专用凭据。
        parts.extensions.insert(MaintenanceOperator);
    }
    if is_browser_issue {
        let source = match &identity {
            RequestIdentity::Launcher if is_launcher => browser_auth::BrowserIssueSource::Launcher,
            RequestIdentity::Device { .. } => browser_auth::BrowserIssueSource::Bootstrap,
            _ => return Err(browser_auth::native_required().into()),
        };
        parts.extensions.insert(source);
    }
    if let RequestIdentity::Device {
        owner_id,
        device_id,
    } = &identity
        && authenticated_scope == scope
    {
        if is_write && has_origin && !browser_auth::csrf_matches(&access.state, &parts.headers) {
            return Err(agent_plugin_http::ApiError::from_status(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "browser CSRF proof required",
            )
            .into_response()
            .into());
        }
        if let Some(rejection) =
            resources::check_device_route(&access.state, parts, owner_id.clone()).await
        {
            return Err(rejection.into());
        }
        if plugin_route {
            // 验证 CSRF 和设备权限后，确认令牌绑定到这个设备而不是共享用户。
            parts
                .extensions
                .insert(TrustedPluginOperator::Device(device_id.clone()));
        }
        if !access.is_maintenance() && is_status {
            parts.extensions.insert(super::CanLogout);
        }
    }
    if is_launcher {
        parts.extensions.insert(TrustedLauncher);
        // An unauthenticated service also reports Launcher. Only mark a verified
        // native bearer here; transport still checks the accepted socket and proxy headers.
        if native_request {
            parts.extensions.insert(TrustedTraceClient);
        }
        if let Some(marker) = maintenance_write {
            parts.extensions.insert(marker);
        }
        if can_manage_profile {
            parts.extensions.insert(TrustedProfileOperator::Launcher);
        }
        if can_manage_plugin {
            parts.extensions.insert(TrustedPluginOperator::Launcher);
        }
    }
    // 诊断句柄和确认必须使用通过当前请求鉴权及浏览器检查的同一设备。
    if authenticated_scope == scope
        && parts
            .extensions
            .get::<axum::extract::MatchedPath>()
            .is_some_and(|path| {
                super::diagnostics::is_diagnostic_route(&parts.method, path.as_str())
            })
    {
        parts
            .extensions
            .insert(super::diagnostics::Principal::from(&identity));
    }
    if authenticated_scope == TokenScope::ProfileManage
        && let RequestIdentity::Device { device_id, .. } = &identity
    {
        parts
            .extensions
            .insert(TrustedProfileOperator::Managed(device_id.clone()));
    }
    if authenticated_scope == TokenScope::PluginManage
        && let RequestIdentity::Device { device_id, .. } = &identity
    {
        parts
            .extensions
            .insert(TrustedPluginOperator::Managed(device_id.clone()));
    }
    // 令牌与 CSRF 检查到此已全部通过，把鉴别结果交给需要按调用者限制范围的插件路由。
    parts.extensions.insert(RequestPrincipal::from(&identity));
    if let RequestIdentity::Device {
        owner_id,
        device_id,
    } = &identity
        && authenticated_scope == TokenScope::Write
    {
        parts.extensions.insert(DeviceIdentity {
            owner_id: owner_id.clone(),
            device_id: device_id.clone(),
        });
    }
    if access
        .state
        .is_native_resident_client(&identity, &parts.headers)
    {
        parts.extensions.insert(NativeResidentClient);
    }
    Ok(identity)
}

async fn identify_bearer(
    state: Arc<ServerState>,
    headers: HeaderMap,
    scope: TokenScope,
    is_credential_revocation: bool,
    can_approve: bool,
    can_manage_plugin: bool,
    can_manage_profile: bool,
) -> Option<(RequestIdentity, TokenScope)> {
    tokio::task::spawn_blocking(move || {
        if let Some(identity) = state.identify(&headers, scope) {
            return Some((identity, scope));
        }
        if matches!(
            scope,
            TokenScope::ProvidersRead | TokenScope::ProvidersWrite
        ) {
            return crate::model_http::identify_other_scope(&state, &headers)
                .map(|identity| (identity, TokenScope::Read));
        }
        if is_credential_revocation {
            return state
                .identify(&headers, TokenScope::Write)
                .map(|identity| (identity, scope));
        }
        let operator_scope = if can_approve {
            TokenScope::Approve
        } else if can_manage_plugin {
            TokenScope::PluginManage
        } else if can_manage_profile {
            TokenScope::ProfileManage
        } else {
            return None;
        };
        state
            .identify(&headers, operator_scope)
            .map(|identity| (identity, operator_scope))
    })
    .await
    .ok()
    .flatten()
}

fn primary_fault_rejection() -> WriteRejection {
    let status = StatusCode::SERVICE_UNAVAILABLE;
    (
        status,
        Box::new(
            ErrorResponse::new("unavailable", "primary storage requires maintenance", false)
                .with_status(status),
        ),
    )
}

fn write_rejection((status, problem): WriteRejection) -> Response {
    let retry_after = problem.retry_after;
    let error = agent_plugin_http::ApiError::from((*problem).with_status(status));
    match retry_after {
        Some(retry_after) => {
            ([(header::RETRY_AFTER, retry_after.to_string())], error).into_response()
        }
        None => error.into_response(),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/access/tests.rs"]
mod tests;
