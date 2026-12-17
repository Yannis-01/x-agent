use std::sync::Arc;

use agent_plugin_http::{HostMethod, HostRoutes};
use axum::{Extension, extract::Request};

use crate::transport::Transport;

#[derive(Clone)]
pub struct RouteState<S>(pub Arc<S>);

pub struct RouterBuilder<S> {
    state: S,
    transport: Transport,
    routes: HostRoutes<S>,
    extensions: Vec<Box<dyn Fn(&mut axum::http::Extensions) + Send + Sync + 'static>>,
}

impl<S: Clone + Send + Sync + 'static> RouterBuilder<S> {
    pub fn new(state: S, transport: Transport) -> Self {
        Self {
            state,
            transport,
            routes: HostRoutes::new(),
            extensions: Vec::new(),
        }
    }

    pub fn merge(mut self, routes: HostRoutes<S>) -> Self {
        self.routes = self.routes.merge(routes);
        self
    }

    pub fn route(mut self, path: &str, method: HostMethod<S>) -> Self {
        self.routes = self.routes.route(path, method);
        self
    }

    pub fn with_extensions(
        mut self,
        insert: impl Fn(&mut axum::http::Extensions) + Send + Sync + 'static,
    ) -> Self {
        self.extensions.push(Box::new(insert));
        self
    }

    pub fn into_routes(self) -> HostRoutes<()> {
        let Self {
            state,
            transport,
            mut routes,
            extensions,
        } = self;

        routes = routes.layer(Extension(transport));
        for insert in extensions {
            let insert = Arc::new(insert);
            routes = routes.layer(axum::middleware::map_request(
                move |mut request: Request| {
                    insert(request.extensions_mut());
                    std::future::ready(request)
                },
            ));
        }
        routes.with_state(state)
    }

    pub fn into_router(self) -> axum::Router {
        self.into_routes().into_router()
    }
}

pub fn with_extensions(
    app: axum::Router,
    insert: impl Fn(&mut axum::http::Extensions) + Send + Sync + 'static,
) -> axum::Router {
    let insert = Arc::new(insert);
    app.layer(axum::middleware::map_request(
        move |mut request: Request| {
            insert(request.extensions_mut());
            std::future::ready(request)
        },
    ))
}

#[cfg(test)]
#[path = "../tests/unit/router.rs"]
mod tests;
