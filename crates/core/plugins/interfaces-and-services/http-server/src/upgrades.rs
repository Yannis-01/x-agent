//! Ownership of upgraded connections on dynamic routes.
use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use axum::extract::Request;
use cordis_plugin_sdk::GenerationCancellation;
use core_runtime_services::edge::{UpgradeLifecycle, UpgradeOwner};
use futures_util::future::BoxFuture;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Shared by requests on one listener. Closing the gate waits for upgraded handlers too.
#[derive(Clone, Default)]
pub(crate) struct ServingUpgrades {
    pub(crate) stop: CancellationToken,
    pub(crate) handlers: DetachedWrites,
}

struct Owner {
    route: GenerationCancellation,
    _route_permit: DetachedWritePermit,
    stop: CancellationToken,
    _server_permit: Option<DetachedWritePermit>,
}

pub(crate) fn attach(
    request: &mut Request,
    route: GenerationCancellation,
    handlers: &DetachedWrites,
) -> Option<()> {
    let server = request.extensions().get::<ServingUpgrades>();
    let (stop, server_permit) = match server {
        Some(server) => (server.stop.clone(), Some(server.handlers.admit()?)),
        None => (CancellationToken::new(), None),
    };
    let owner = Owner {
        route,
        _route_permit: handlers.admit()?,
        stop,
        _server_permit: server_permit,
    };
    request
        .extensions_mut()
        .insert(UpgradeOwner(Arc::new(owner)));
    Some(())
}

impl UpgradeLifecycle for Owner {
    fn run(&self, handler: BoxFuture<'static, ()>) -> BoxFuture<'static, ()> {
        let route = self.route.clone();
        let stop = self.stop.clone();
        Box::pin(async move {
            tokio::select! {
                biased;
                _ = route.cancelled() => {},
                _ = stop.cancelled() => {},
                _ = handler => {},
            }
        })
    }
}
