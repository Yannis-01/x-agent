mod transport;
use agent_runtime_activity::DetachedWrites;
use core_runtime_services::edge::{EdgeBackend, EdgeService};
use futures_util::future::BoxFuture;
// 对消费端公开 HTTP、WebSocket 与 SSE 的接入插件。

use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use std::{convert::Infallible, future::Future, io, sync::Arc};
use tokio::net::TcpListener;

pub struct EdgePlugin;

#[derive(Clone)]
struct ManagedEdge {
    generation: GenerationCancellation,
    activity: DetachedWrites,
    connections: DetachedWrites,
}

impl Plugin for EdgePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        EdgeService::NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), ResourceError> {
        let activity = DetachedWrites::default();
        let retiring = activity.clone();
        let connections = DetachedWrites::default();
        let closing = connections.clone();
        ctx.defer("effect", move || async move {
            retiring.close_and_drain().await;
            closing.close_and_drain().await;
            Ok::<_, Infallible>(())
        })?;
        ctx.provide(Arc::new(EdgeService::new(ManagedEdge {
            generation: ctx.cancellation(),
            activity,
            connections,
        })))?;
        Ok(())
    }
}

impl ManagedEdge {
    fn protect(&self, router: Router) -> Router {
        router.layer(middleware::from_fn_with_state(self.clone(), admit_request))
    }

    async fn serve(
        &self,
        listener: TcpListener,
        router: Router,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        if self.generation.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "edge generation closed",
            ));
        }
        let generation = self.generation.clone();
        let listener = transport::RetiringListener {
            listener,
            generation: generation.clone(),
            activity: self.connections.clone(),
        };
        axum::serve(listener, self.protect(router))
            .with_graceful_shutdown(async move {
                // 插件退役同时关闭传输流，包括 SSE 与已升级的 WebSocket。
                tokio::select! {
                    biased;
                    _ = stop => {}
                    _ = generation.cancelled() => {}
                }
            })
            .await
    }
}

async fn admit_request(
    State(edge): State<ManagedEdge>,
    mut request: Request,
    next: Next,
) -> Response {
    if edge.generation.is_cancelled() {
        agent_plugin_http::ApiError::from_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "service unavailable",
        )
        .into_response()
    } else {
        request
            .extensions_mut()
            .insert(core_runtime_services::edge::UpgradeOwner(Arc::new(
                edge.clone(),
            )));
        request.extensions_mut().insert(edge.generation);
        request.extensions_mut().insert(edge.activity);
        let response = next.run(request).await;
        if response.status() == StatusCode::SWITCHING_PROTOCOLS
            && response
                .extensions()
                .get::<core_runtime_services::edge::ManagedUpgrade>()
                .is_none()
        {
            return agent_plugin_http::ApiError::internal("upgrade owner unavailable")
                .into_response();
        }
        response
    }
}

impl EdgeBackend for ManagedEdge {
    fn protect(&self, router: Router) -> Router {
        self.protect(router)
    }
    fn serve(
        &self,
        listener: TcpListener,
        router: Router,
        stop: BoxFuture<'static, ()>,
    ) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(self.serve(listener, router, stop))
    }
}

impl core_runtime_services::edge::UpgradeLifecycle for ManagedEdge {
    fn run(&self, handler: BoxFuture<'static, ()>) -> BoxFuture<'static, ()> {
        let generation = self.generation.clone();
        let operations = self.activity.clone();
        Box::pin(async move {
            // Keep polling accepted work while drain waits for its permits.
            // Once it is idle, dropping the handler drops the actual WebSocket.
            tokio::select! {
                () = handler => {},
                () = async { generation.cancelled().await; operations.close_and_drain().await; } => {},
            }
        })
    }
}
