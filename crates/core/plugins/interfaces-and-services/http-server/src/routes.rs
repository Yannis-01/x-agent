//! Dynamic route table for one HTTP server generation.
use agent_plugin_http::{DeclaredRoute, HttpMount, HttpRegistrar, RouteDeclaration, Version};
use agent_runtime_activity::DetachedWrites;
use axum::{
    Router,
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::{GenerationCancellation, PluginRunContext};
use core_runtime_services::http_server::RegisteredRoute;
use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

#[derive(Default)]
struct Table {
    host: Option<Router>,
    registrations: HashMap<(Method, Arc<str>), (RegisteredRoute, Route)>,
    methods: HashMap<Method, matchit::Router<Route>>,
    operations: HashMap<(&'static str, &'static str), (Route, &'static RouteDeclaration)>,
    declared: DeclaredRoutes,
}

type Routes = Mutex<Table>;

#[derive(Clone, Default)]
pub struct PluginHttpRoutes(Arc<Routes>);

#[derive(Clone)]
struct Route {
    plugin: Arc<str>,
    operation: Option<&'static str>,
    path: Arc<str>,
    router: Router,
    generation: GenerationCancellation,
    mount: HttpMount,
    upgrades: DetachedWrites,
}

impl Route {
    fn is_active(&self) -> bool {
        self.mount.is_active() && !self.generation.is_cancelled()
    }
}

/// Immutable method and path matcher shared by access checks and plugin fallback dispatch.
#[derive(Default)]
pub struct DeclaredRoutes(HashMap<Method, matchit::Router<&'static DeclaredRoute>>);

impl DeclaredRoutes {
    pub fn new(routes: impl IntoIterator<Item = &'static DeclaredRoute>) -> io::Result<Self> {
        let mut declared: HashMap<Method, matchit::Router<&'static DeclaredRoute>> = HashMap::new();
        for route in routes {
            declared
                .entry(route.method.clone())
                .or_default()
                .insert(route.path, route)
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "duplicate or conflicting declared HTTP route",
                    )
                })?;
        }
        Ok(Self(declared))
    }

    pub fn get(&self, method: &Method, path: &str) -> Option<&'static DeclaredRoute> {
        Some(*self.0.get(method)?.at(path).ok()?.value)
    }
}

impl PluginHttpRoutes {
    pub(crate) fn inventory(&self) -> Vec<RegisteredRoute> {
        let table = self.0.lock().unwrap();
        let mut rows: Vec<_> = table
            .registrations
            .values()
            .filter(|(_, route)| route.is_active())
            .map(|(row, _)| row.clone())
            .collect();
        rows.sort_unstable_by(|a, b| {
            (a.method.as_str(), &a.path).cmp(&(b.method.as_str(), &b.path))
        });
        rows
    }

    /// Replaces the routes that answer 503 while their plugin has no active
    /// registration. Active registrations always take precedence over these
    /// declarations, so mounting a plugin replaces its fallback without a
    /// duplicate route ever reaching Axum.
    pub fn declare_routes(
        &self,
        routes: impl IntoIterator<Item = &'static DeclaredRoute>,
    ) -> io::Result<()> {
        let declared = DeclaredRoutes::new(routes)?;
        self.0.lock().unwrap().declared = declared;
        Ok(())
    }

    /// Use the assembled Axum router as a method/path matcher. The probe replaces
    /// every service with an immediate response and never invokes host handlers.
    pub(crate) fn install_host(&self, router: &Router) -> io::Result<()> {
        let probe = router
            .clone()
            .layer(tower::layer::layer_fn(|_: axum::routing::Route| {
                tower::service_fn(|_: Request| async { Ok::<_, Infallible>(StatusCode::OK) })
            }))
            .method_not_allowed_fallback(|| async { StatusCode::NOT_FOUND })
            .fallback(|| async { StatusCode::NOT_FOUND });
        let mut table = self.0.lock().unwrap();
        for (route, declaration) in table.operations.values() {
            if let Err(error) = check_host_route(&probe, declaration) {
                let plugin = route.plugin.clone();
                let declaration = *declaration;
                drop(table);
                let method = declaration.1.method;
                log_conflict(&plugin, method, Some(declaration), "host_route", None);
                return Err(error);
            }
        }
        table.host = Some(probe);
        Ok(())
    }

    /// Creates a registration handle for one plugin mount.
    pub fn registrar(&self) -> (HttpRegistrar, HttpMount) {
        let routes = Arc::downgrade(&self.0);
        let mount = HttpMount::default();
        let owner = mount.clone();
        let registrar =
            HttpRegistrar::with_contracts(move |ctx, method, path, router, declaration| {
                let routes = routes
                    .upgrade()
                    .ok_or_else(|| io::Error::other("plugin HTTP routes are closed"))?;
                insert_route(
                    &routes,
                    ctx,
                    method,
                    path,
                    router,
                    owner.clone(),
                    declaration,
                )
            });
        (registrar, mount)
    }

    pub async fn dispatch(&self, request: Request) -> Response {
        self.dispatch_if_matched(request).await.unwrap_or_else(|| {
            agent_plugin_http::ApiError::not_found("route.not_found", "Route not found")
                .into_response()
        })
    }

    fn resolve_operation(&self, path: &str) -> Option<Response> {
        let (version, id) = [Version::V1, Version::V2].into_iter().find_map(|v| {
            Some((
                v,
                path.strip_prefix(v.prefix())?
                    .strip_prefix("/sdk/operations/")?,
            ))
        })?;
        let id = percent_encoding::percent_decode_str(id)
            .decode_utf8()
            .ok()?;
        let table = self.0.lock().unwrap();
        let contract = table
            .operations
            .get(&(version.prefix(), id.as_ref()))
            .and_then(|(route, declaration)| route.is_active().then_some(&declaration.1))
            .or_else(|| version.builtin_contracts().find(|c| c.id == id));
        drop(table);
        if contract.is_none() {
            agent_telemetry::event!(Debug, "SDK operation lookup failed");
            tracing::debug!(target: crate::LOG_TARGET, api_version = version_name(version),
                "error.type" = "operation_not_found", "SDK operation lookup failed");
        }
        Some(match contract {
            Some(c) if c.response.kind == "sse" => agent_plugin_http::ApiError::invalid_request(
                "sdk.stream_requires_subscription",
                "Use the SSE subscription API for this operation",
            )
            .into_response(),
            Some(c) => axum::Json((c.method, c.path)).into_response(),
            None => agent_plugin_http::ApiError::not_found(
                "sdk.operation_not_found",
                "Unknown operation",
            )
            .into_response(),
        })
    }

    /// Distinguishes a missing route from an HTTP response returned by a plugin.
    pub async fn dispatch_if_matched(&self, mut request: Request) -> Option<Response> {
        if request.method() == Method::GET
            && let Some(response) = self.resolve_operation(request.uri().path())
        {
            return Some(response);
        }
        let route = self
            .0
            .lock()
            .unwrap()
            .methods
            .get(request.method())
            .and_then(|routes| active_router(routes, request.uri().path()));

        let Some(route) = route else {
            return self.declared_response(request.method(), request.uri().path());
        };
        crate::middleware::record_owner(&request, &route.plugin, route.operation, &route.path);
        if !matches_operation(&mut request, &route.path, route.operation) {
            return Some(operation_changed());
        }
        if request.headers().contains_key(axum::http::header::UPGRADE)
            || request.method() == Method::CONNECT
        {
            crate::upgrades::attach(&mut request, route.generation.clone(), &route.upgrades)?;
        }
        let result = tokio::select! {
            biased;
            _ = route.generation.cancelled() => return None,
            result = route.router.oneshot(request) => result,
        };
        match result {
            Ok(response)
                if response.status() == StatusCode::SWITCHING_PROTOCOLS
                    && response
                        .extensions()
                        .get::<core_runtime_services::edge::ManagedUpgrade>()
                        .is_none() =>
            {
                Some(
                    agent_plugin_http::ApiError::internal("Unmanaged HTTP upgrade").into_response(),
                )
            }
            Ok(response) => Some(response),
            Err(never) => match never {},
        }
    }

    fn declared_response(&self, method: &Method, path: &str) -> Option<Response> {
        let table = self.0.lock().unwrap();
        let route = table.declared.get(method, path)?;
        Some(route.unavailable_response())
    }
}

const OPERATION_HEADER: &str = "x-codeagent-operation-id";

fn operation_changed() -> Response {
    agent_plugin_http::ApiError::new(
        StatusCode::CONFLICT,
        agent_plugin_http::ApiErrorCode::Conflict,
        "The requested operation no longer owns this route",
    )
    .unwrap()
    .with_error_code("sdk.operation_changed")
    .into_response()
}

fn matches_operation(request: &mut Request, template: &str, declared: Option<&str>) -> bool {
    let Some(header) = request.headers_mut().remove(OPERATION_HEADER) else {
        return true;
    };
    let Ok(id) = percent_encoding::percent_decode(header.as_bytes()).decode_utf8() else {
        return false;
    };
    if let Some(owner) = declared {
        return owner == id;
    }
    [Version::V1, Version::V2].into_iter().any(|v| {
        let Some(path) = template.strip_prefix(v.prefix()) else {
            return false;
        };
        v.builtin_contracts().any(|c| {
            c.id == id && c.method == request.method().as_str() && equivalent_path(c.path, path)
        })
    })
}

pub(crate) async fn guard_host(mut request: Request, next: axum::middleware::Next) -> Response {
    if request.headers().contains_key(OPERATION_HEADER) {
        let path = request
            .extensions()
            .get::<axum::extract::MatchedPath>()
            .cloned();
        if !matches_operation(&mut request, path.as_ref().map_or("", |p| p.as_str()), None) {
            return operation_changed();
        }
    }
    next.run(request).await
}

fn equivalent_path(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let mut route = matchit::Router::new();
    left.contains('{')
        && right.contains('{')
        && route.insert(left, ()).is_ok()
        && matches!(
            route.insert(right, ()),
            Err(matchit::InsertError::Conflict { .. })
        )
}

fn check_host_route(probe: &Router, declaration: &RouteDeclaration) -> io::Result<()> {
    use futures_util::FutureExt;
    let path = format!("{}{}", declaration.0.prefix(), declaration.1.path)
        .replace('{', "%7B")
        .replace('}', "%7D");
    let request = Request::builder()
        .method(declaration.1.method)
        .uri(path)
        .body(axum::body::Body::empty())
        .map_err(io::Error::other)?;
    match probe.clone().oneshot(request).now_or_never() {
        Some(Ok(response)) if response.status() == StatusCode::NOT_FOUND => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "host owns this HTTP route",
        )),
    }
}

fn active_router(routes: &matchit::Router<Route>, path: &str) -> Option<Route> {
    let first = routes.at(path).ok()?.value;
    if first.is_active() {
        return Some(first.clone());
    }

    // A staged or retiring route must not hide an active, less specific match.
    let mut candidates = routes.clone();
    while let Ok(matched) = candidates.at(path) {
        if matched.value.is_active() {
            return Some(matched.value.clone());
        }
        let path = matched.value.path.to_string();
        candidates.remove(path)?;
    }
    None
}

fn conflicts_with_builtin(route: &RouteDeclaration) -> bool {
    route.0.builtin_contracts().any(|builtin| {
        builtin.id == route.1.id
            || (builtin.method == route.1.method && equivalent_path(builtin.path, route.1.path))
    })
}

/// Plugin names and operation IDs are not validated by route registration.
pub(crate) fn log_id(id: &str) -> &str {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    let valid = (1..=128).contains(&id.len()) && id.bytes().all(allowed);
    if valid { id } else { "_OTHER" }
}

fn log_conflict(
    plugin: &str,
    method: &str,
    declaration: Option<&RouteDeclaration>,
    reason: &'static str,
    existing_plugin: Option<&str>,
) {
    agent_telemetry::event!(Warn, "HTTP route registration conflict");
    tracing::warn!(target: crate::LOG_TARGET, plugin = log_id(plugin), method,
        existing_plugin = existing_plugin.map(log_id),
        operation_id = declaration.map(|r| log_id(r.1.id)),
        api_version = declaration.map(|r| version_name(r.0)),
        "error.type" = reason, "HTTP route registration conflict");
}

fn version_name(version: Version) -> &'static str {
    match version {
        Version::V1 => "v1",
        Version::V2 => "v2",
    }
}

fn insert_route(
    routes: &Arc<Routes>,
    ctx: &PluginRunContext,
    method: Method,
    path: &str,
    router: Router,
    mount: HttpMount,
    declaration: Option<&'static RouteDeclaration>,
) -> io::Result<()> {
    let plugin_name = ctx
        .context()
        .fiber()
        .ok_or_else(|| io::Error::other("HTTP route owner is unavailable"))?
        .state()
        .plugin_name;
    let conflict = |reason, existing: Option<&str>| {
        log_conflict(&plugin_name, method.as_str(), declaration, reason, existing);
    };
    if method == Method::GET
        && [Version::V1, Version::V2].into_iter().any(|v| {
            path.strip_prefix(v.prefix())
                .is_some_and(|p| p.starts_with("/sdk/operations/"))
        })
    {
        conflict("reserved_endpoint", None);
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "operation discovery endpoint is reserved",
        ));
    }
    let path: Arc<str> = path.into();
    let registration = RegisteredRoute {
        method: method.clone(),
        path: path.clone(),
        plugin_name: plugin_name.clone(),
        operation_id: declaration.map(|r| r.1.id),
        auth: declaration.map(|r| r.1.auth),
    };
    let upgrades = DetachedWrites::default();
    let cleanup = (Arc::downgrade(routes), method.clone(), path.clone());
    let mut table = routes.lock().unwrap();
    let key = declaration.map(|r| (r.0.prefix(), r.1.id));
    let existing = key.and_then(|key| table.operations.get(&key));
    if existing.is_some() || declaration.is_some_and(conflicts_with_builtin) {
        let existing = existing.map(|(route, _)| route.plugin.clone());
        drop(table);
        let reason = if existing.is_some() {
            "duplicate_operation"
        } else {
            "builtin_conflict"
        };
        conflict(reason, existing.as_deref());
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "duplicate SDK operation ID or route",
        ));
    }
    if let (Some(host), Some(r)) = (&table.host, declaration)
        && let Err(error) = check_host_route(host, r)
    {
        drop(table);
        conflict("host_route", None);
        return Err(error);
    }
    let matched = table.methods.entry(method.clone()).or_default();
    let route = Route {
        plugin: plugin_name.clone(),
        operation: declaration.map(|r| r.1.id),
        path: path.clone(),
        router,
        generation: ctx.cancellation(),
        mount,
        upgrades: upgrades.clone(),
    };
    if let Err(error) = matched.insert(path.to_string(), route.clone()) {
        if let matchit::InsertError::Conflict { with } = &error {
            let existing = table
                .registrations
                .get(&(method.clone(), Arc::from(with.as_str())))
                .map(|(row, _)| row.plugin_name.clone());
            drop(table);
            conflict("duplicate_route", existing.as_deref());
        }
        return Err(io::Error::other(error));
    }
    let api_version = declaration.map(|r| version_name(r.0));
    let effect = ctx.defer("HTTP route", move || async move {
        let (routes, method, path) = cleanup;
        if let Some(routes) = routes.upgrade() {
            let mut table = routes.lock().unwrap();
            let registration = table.registrations.remove(&(method.clone(), path.clone()));
            if let Some(key) = key {
                table.operations.remove(&key);
            }
            let removed = table
                .methods
                .get_mut(&method)
                .and_then(|router| router.remove(path.to_string()));
            drop(table);
            drop(removed);
            if let Some((row, _)) = registration {
                agent_telemetry::event!(Debug, "HTTP route unregistered");
                tracing::debug!(target: crate::LOG_TARGET, plugin = log_id(&row.plugin_name),
                    method = row.method.as_str(), operation_id = row.operation_id.map(log_id), api_version,
                    "HTTP route unregistered");
            }
        }
        upgrades.close_and_drain().await;
        Ok::<(), Infallible>(())
    });
    if let Err(error) = effect {
        let removed = matched.remove(path.to_string());
        drop(table);
        drop(removed);
        return Err(io::Error::other(error));
    }
    table
        .registrations
        .insert((method.clone(), path), (registration, route.clone()));
    if let Some(r) = declaration {
        table.operations.insert((r.0.prefix(), r.1.id), (route, r));
    }
    drop(table);
    agent_telemetry::event!(Debug, "HTTP route registered");
    tracing::debug!(target: crate::LOG_TARGET, plugin = log_id(&plugin_name),
        method = method.as_str(), operation_id = declaration.map(|r| log_id(r.1.id)), api_version,
        "HTTP route registered");
    Ok(())
}
