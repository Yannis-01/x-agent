use agent_plugin_http::{HostMethod, HostRoutes};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use tower::Service;

#[tokio::test]
async fn inventory_describes_merged_router_dispatch() {
    let routes: HostRoutes = HostRoutes::new()
        .route("/items/{id}", HostMethod::get(|| async { "item" }))
        .merge(HostRoutes::new().route("/items/{id}", HostMethod::post(|| async { "updated" })));
    let (mut router, mut inventory) = routes.into_parts();
    inventory.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    assert_eq!(
        inventory,
        [Method::GET, Method::HEAD, Method::POST].map(|method| (method, "/items/{id}".into()))
    );
    for (method, status) in [
        (Method::GET, StatusCode::OK),
        (Method::HEAD, StatusCode::OK),
        (Method::POST, StatusCode::OK),
        (Method::DELETE, StatusCode::METHOD_NOT_ALLOWED),
    ] {
        let request = Request::builder()
            .method(method)
            .uri("/items/42")
            .body(Body::empty())
            .unwrap();
        assert_eq!(router.call(request).await.unwrap().status(), status);
    }
}
