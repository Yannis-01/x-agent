//! 对消费端公开 HTTP、WebSocket 与 SSE 的接入插件。

use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, future::Future, io, sync::Arc};
use tokio::net::TcpListener;

pub(super) struct EdgePlugin;

pub(super) struct EdgeService {
    generation: GenerationCancellation,
}

impl Service for EdgeService {
    const NAME: &'static str = "codeagent.edge";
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

    async fn apply(&self, ctx: ApplyContext, _: &()) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(EdgeService {
            generation: ctx.cancellation(),
        }))?;
        Ok(())
    }
}

impl EdgeService {
    fn protect(&self, router: Router) -> Router {
        router.layer(middleware::from_fn_with_state(
            self.generation.clone(),
            admit_request,
        ))
    }

    pub(super) async fn serve(
        &self,
        listener: TcpListener,
        router: Router,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        let generation = self.generation.clone();
        axum::serve(listener, self.protect(router))
            .with_graceful_shutdown(async move {
                // 服务端负责正常排空，插件退役则关闭新请求入口。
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
    State(generation): State<GenerationCancellation>,
    request: Request,
    next: Next,
) -> Response {
    if generation.is_cancelled() {
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    } else {
        next.run(request).await
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/edge_plugin/tests.rs"]
mod tests;
