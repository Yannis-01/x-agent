use axum::{
    Router,
    extract::Request,
    handler::Handler,
    http::Method,
    response::IntoResponse,
    routing::{MethodRouter, Route, get, post},
};
use std::convert::Infallible;
use tower::{Layer, Service};

/// An Axum method registration with its method determined by construction.
pub struct HostMethod<S>(Method, MethodRouter<S>);

impl<S: Clone + Send + Sync + 'static> HostMethod<S> {
    pub fn get<H: Handler<T, S>, T: 'static>(handler: H) -> Self {
        Self(Method::GET, get(handler))
    }

    pub fn post<H: Handler<T, S>, T: 'static>(handler: H) -> Self {
        Self(Method::POST, post(handler))
    }

    pub fn layer<L>(self, layer: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        Self(self.0, self.1.layer(layer))
    }
}

/// Direct host routes and their templates as assembled for one listener.
#[derive(Clone)]
pub struct HostRoutes<S = ()> {
    router: Router<S>,
    inventory: Vec<(Method, String)>,
}

impl<S: Clone + Send + Sync + 'static> HostRoutes<S> {
    pub fn new() -> Self {
        Self {
            router: Router::new(),
            inventory: Vec::new(),
        }
    }

    pub fn route(mut self, path: &str, HostMethod(method, router): HostMethod<S>) -> Self {
        self.router = self.router.route(path, router);
        if method == Method::GET {
            self.inventory.push((Method::HEAD, path.into()));
        }
        self.inventory.push((method, path.into()));
        self
    }

    pub fn merge(mut self, other: Self) -> Self {
        self.router = self.router.merge(other.router);
        self.inventory.extend(other.inventory);
        self
    }

    pub fn layer<L>(self, layer: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        Self {
            router: self.router.layer(layer),
            inventory: self.inventory,
        }
    }

    pub fn route_layer<L>(self, layer: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        Self {
            router: self.router.route_layer(layer),
            inventory: self.inventory,
        }
    }

    pub fn with_state<T>(self, state: S) -> HostRoutes<T> {
        HostRoutes {
            router: self.router.with_state(state),
            inventory: self.inventory,
        }
    }

    pub fn into_parts(self) -> (Router<S>, Vec<(Method, String)>) {
        (self.router, self.inventory)
    }

    pub fn into_router(self) -> Router<S> {
        self.router
    }
}

impl<S: Clone + Send + Sync + 'static> Default for HostRoutes<S> {
    fn default() -> Self {
        Self::new()
    }
}
