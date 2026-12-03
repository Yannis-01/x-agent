//! Dynamic route table for one HTTP server generation.
use agent_plugin_http::{HttpMount, HttpRegistrar};
use agent_runtime_activity::DetachedWrites;
use axum::{
    Router,
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::{GenerationCancellation, PluginRunContext};
use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

type Routes = Mutex<HashMap<Method, matchit::Router<Route>>>;

#[derive(Clone, Default)]
pub struct PluginHttpRoutes(Arc<Routes>);

#[derive(Clone)]
struct Route {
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

impl PluginHttpRoutes {
    /// Creates a registration handle for one plugin mount.
    pub fn registrar(&self) -> (HttpRegistrar, HttpMount) {
        let routes = Arc::downgrade(&self.0);
        let mount = HttpMount::default();
        let owner = mount.clone();
        let registrar = HttpRegistrar::new(move |ctx, method, path, router| {
            let routes = routes
                .upgrade()
                .ok_or_else(|| io::Error::other("plugin HTTP routes are closed"))?;
            insert_route(&routes, ctx, method, path, router, owner.clone())
        });
        (registrar, mount)
    }

    pub async fn dispatch(&self, request: Request) -> Response {
        self.dispatch_if_matched(request)
            .await
            .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
    }

    /// Distinguishes a missing route from an HTTP response returned by a plugin.
    pub async fn dispatch_if_matched(&self, mut request: Request) -> Option<Response> {
        let route = self
            .0
            .lock()
            .unwrap()
            .get(request.method())
            .and_then(|routes| active_router(routes, request.uri().path()));

        let route = route?;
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

fn insert_route(
    routes: &Arc<Routes>,
    ctx: &PluginRunContext,
    method: Method,
    path: &str,
    router: Router,
    mount: HttpMount,
) -> io::Result<()> {
    let path: Arc<str> = path.into();
    let upgrades = DetachedWrites::default();
    let cleanup = (Arc::downgrade(routes), method.clone(), path.clone());
    let mut table = routes.lock().unwrap();
    let matched = table.entry(method).or_default();
    matched
        .insert(
            path.to_string(),
            Route {
                path: path.clone(),
                router,
                generation: ctx.cancellation(),
                mount,
                upgrades: upgrades.clone(),
            },
        )
        .map_err(io::Error::other)?;
    let effect = ctx.defer("HTTP route", move || async move {
        let (routes, method, path) = cleanup;
        if let Some(routes) = routes.upgrade() {
            let removed = routes
                .lock()
                .unwrap()
                .get_mut(&method)
                .and_then(|router| router.remove(path.to_string()));
            drop(removed);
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
    Ok(())
}
