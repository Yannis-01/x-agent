use std::sync::Arc;

use agent_plugin_http::{HostMethod, HostRoutes};
use axum::{
    Extension,
    extract::Request,
    http::{Method, StatusCode},
};
use tower::ServiceExt;

use crate::Transport;
use super::{RouteState, RouterBuilder, with_extensions};

#[derive(Clone)]
struct FakeState;

#[derive(Clone)]
struct Marker(u32);

async fn ok() -> &'static str {
    "ok"
}

async fn read_marker(Extension(marker): Extension<Marker>) -> StatusCode {
    if marker.0 == 7 {
        StatusCode::OK
    } else {
        StatusCode::IM_A_TEAPOT
    }
}

#[test]
fn route_registers_get_and_head() {
    let routes = RouterBuilder::new(FakeState, Transport::default())
        .route("/health", HostMethod::get(ok))
        .into_routes();

    let (_, inventory) = routes.into_parts();
    assert!(inventory.contains(&(Method::GET, "/health".to_string())));
    assert!(inventory.contains(&(Method::HEAD, "/health".to_string())));
}

#[test]
fn merge_preserves_both_inventories() {
    let other: HostRoutes<FakeState> = HostRoutes::new().route("/other", HostMethod::post(ok));
    let routes = RouterBuilder::new(FakeState, Transport::default())
        .route("/primary", HostMethod::get(ok))
        .merge(other)
        .into_routes();

    let (_, inventory) = routes.into_parts();
    assert!(inventory.contains(&(Method::GET, "/primary".to_string())));
    assert!(inventory.contains(&(Method::HEAD, "/primary".to_string())));
    assert!(inventory.contains(&(Method::POST, "/other".to_string())));
}

#[tokio::test]
async fn builder_with_extensions_injects_extensions() {
    let app = RouterBuilder::new(FakeState, Transport::default())
        .route("/marker", HostMethod::get(read_marker))
        .with_extensions(|extensions| {
            extensions.insert(Marker(7));
        })
        .into_router();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/marker")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn free_with_extensions_injects_extensions() {
    let app = with_extensions(
        axum::Router::new().route("/marker", axum::routing::get(read_marker)),
        |extensions| {
            extensions.insert(Marker(7));
        },
    );

    let response = app
        .oneshot(
            Request::builder()
                .uri("/marker")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn route_state_is_cloneable() {
    let state = RouteState(Arc::new(FakeState));
    let cloned = state.clone();
    assert!(Arc::ptr_eq(&state.0, &cloned.0));
}
