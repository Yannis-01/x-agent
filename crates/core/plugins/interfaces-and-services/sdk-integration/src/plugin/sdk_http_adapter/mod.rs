//! Forward SDK requests to configured endpoints on the same host.
/// Domain-specific forwarding rules registered at startup.
pub mod conversions;
mod error;
/// Typed helpers for mapping request parameters and JSON responses.
pub mod json;
mod target;

use agent_plugin_http::{Method, RequestDirectory, StatusCode};
use axum::{
    Router,
    extract::{FromRequestParts, Request},
    http::{Extensions, Uri},
    response::Response,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::http_server::HttpServerService;
use futures_util::future::BoxFuture;
use std::{convert::Infallible, io};
use tower::ServiceExt;

#[derive(Clone)]
struct Forwarded;

#[derive(Clone, Copy)]
struct StreamSdkErrors;

/// Registers SDK entry points that dispatch to the local plugin HTTP route table.
pub struct SdkHttpAdapterPlugin;

/// Maps the incoming request or returns an early response to the SDK caller.
pub type RequestMapper = fn(Request) -> BoxFuture<'static, Result<Request, Response>>;

/// An alias streams the original bodies. Set a mapper only when the contracts differ.
#[derive(Clone)]
pub struct ForwardRoute {
    /// HTTP method accepted by the SDK entry point.
    pub method: Method,
    /// SDK route template, including any named path captures.
    pub path: &'static str,
    /// HTTP method used to look up the target plugin route.
    pub target_method: Method,
    /// Local target template. A full segment such as `{id}` copies an encoded capture from A.
    pub target_path: &'static str,
    /// Runs with A's path captures and query, before rewriting the route.
    pub request: Option<RequestMapper>,
    /// Runs for successful responses, including empty ones, except for HEAD targets. Errors pass through unchanged.
    pub response: Option<fn(Response) -> BoxFuture<'static, Response>>,
    context: Vec<fn(&Extensions, &mut Extensions)>,
    stream_sdk_errors: bool,
}

impl ForwardRoute {
    /// Creates a forwarding rule that passes request and response bodies through unchanged.
    pub fn alias(
        method: Method,
        path: &'static str,
        target_method: Method,
        target_path: &'static str,
    ) -> Self {
        Self {
            method,
            path,
            target_method,
            target_path,
            request: None,
            response: None,
            context: Vec::new(),
            stream_sdk_errors: false,
        }
    }
    /// Declare that this route's mappers and extractors supply SDK envelopes for all JSON
    /// errors. Forward these responses without inspecting the body, so clients can receive
    /// headers before the first data frame or trailers. Other routes validate by default.
    pub fn stream_sdk_errors(mut self) -> Self {
        self.stream_sdk_errors = true;
        self
    }

    /// Carry a typed middleware extension (such as the authenticated caller) to B.
    pub fn inherit_extension<T: Clone + Send + Sync + 'static>(mut self) -> Self {
        self.context.push(|entry, target| {
            if let Some(value) = entry.get::<T>() {
                target.insert(value.clone());
            }
        });
        self
    }
}

impl SdkHttpAdapterPlugin {
    /// Cordis plugin name used for registration.
    pub const NAME: &'static str = "sdk.http.adapter";
}

impl Plugin for SdkHttpAdapterPlugin {
    type Config = Vec<ForwardRoute>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        Self::NAME
    }
    fn prepare(&self, routes: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(routes)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<HttpServerService>()
    }
    async fn apply(&self, ctx: PluginRunContext, routes: &Self::Input) -> io::Result<()> {
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        let targets = http.0.clone().with_plugin_routes(Router::new());
        for route in routes {
            let path = std::sync::Arc::new(target::Target::new(
                route.path,
                route.target_path,
                route.request.is_some(),
            )?);
            let targets = targets.clone();
            let rule = route.clone();
            registrar.register(
                &ctx,
                route.method.clone(),
                route.path,
                move |request: Request| {
                    let rule = rule.clone();
                    let targets = targets.clone();
                    let path = path.clone();
                    async move { rule.forward(targets, &path, request).await }
                },
            )?;
        }
        Ok(())
    }
}

impl ForwardRoute {
    async fn forward(&self, targets: Router, path: &target::Target, request: Request) -> Response {
        if request.extensions().get::<Forwarded>().is_some() {
            return error::response(StatusCode::LOOP_DETECTED);
        }
        let (entry, body) = request.into_parts();
        let mut request = Request::from_parts(entry.clone(), body);
        if self.stream_sdk_errors {
            request.extensions_mut().insert(StreamSdkErrors);
        }
        let mut request = match self.request {
            Some(map) => match map(request).await {
                Ok(request) => request,
                Err(response) => return error::normalize(response, self.stream_sdk_errors).await,
            },
            None => request,
        };
        let path = match path.render(
            entry.uri.path(),
            request.uri().query(),
            request.extensions().get::<target::MappedTarget>(),
        ) {
            Ok(path) => path,
            Err(status) => return error::response(status),
        };
        *request.method_mut() = self.target_method.clone();
        *request.uri_mut() = Uri::from(path);
        // B must extract its own path captures. Resolve the plugin directory against
        // A's original host context only if B asks for it.
        request.extensions_mut().clear();
        for inherit in &self.context {
            inherit(&entry.extensions, request.extensions_mut());
        }
        RequestDirectory::insert_resolver(request.extensions_mut(), move |_| {
            let mut parts = entry.clone();
            Box::pin(async move {
                RequestDirectory::from_request_parts(&mut parts, &())
                    .await
                    .map(|dir| dir.as_path().to_owned())
            })
        });
        request.extensions_mut().insert(Forwarded);
        let response = targets
            .oneshot(request)
            .await
            .unwrap_or_else(|never| match never {});
        match (response.status(), self.response) {
            (status, Some(map)) if status.is_success() && self.target_method != Method::HEAD => {
                error::normalize(map(response).await, self.stream_sdk_errors).await
            }
            _ => response,
        }
    }
}
