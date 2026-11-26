use axum::{Router, http::StatusCode};
use cordis_kernel::Service;
// 接入代次回收后，旧路由不能继续接受新请求。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use agent_contracts::PluginId;
use axum::{body::Body, http::Request, routing::get};
use tower::ServiceExt;

#[tokio::test]
async fn router_accepts_requests_only_while_its_edge_generation_is_active() {
    let mut runtime = BuiltinRuntime::new();
    let edge = runtime
        .mount_service::<_, EdgeService>(EdgePlugin, ())
        .await
        .unwrap();
    let protected =
        edge.protect(Router::new().route("/probe", get(|| async { StatusCode::NO_CONTENT })));

    let send = || {
        protected.clone().oneshot(
            Request::builder()
                .uri("/probe")
                .body(Body::empty())
                .unwrap(),
        )
    };
    assert_eq!(send().await.unwrap().status(), StatusCode::NO_CONTENT);
    runtime
        .unmount(&PluginId::from(EdgeService::NAME))
        .await
        .unwrap();
    assert_eq!(
        send().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}
