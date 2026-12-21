//! Declared plugin routes answer 503 until the plugin registers a real handler.

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    response::Response,
};
use codeagent_plugin_http_server::{
    DeclaredRoute, HttpRegistrar, HttpServerPlugin, HttpServerService, Json, Method, Path,
    StatusCode,
};
use cordis_plugin_sdk::{Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io, sync::Arc};
use tower::ServiceExt;

const DECLARED: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: "/api/v2/declared/plain",
        plugin_id: "test.declared_routes",
        unavailable_message: "declared plain route is not mounted",
    },
    DeclaredRoute {
        method: Method::POST,
        path: "/api/v2/declared/{id}/action",
        plugin_id: "test.declared_routes",
        unavailable_message: "declared parameterized route is not mounted",
    },
];

struct Probe;

impl Plugin for Probe {
    type Config = HttpRegistrar;
    type Input = HttpRegistrar;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.declared-routes"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    async fn apply(&self, ctx: PluginRunContext, registrar: &Self::Input) -> io::Result<()> {
        registrar.register(
            &ctx,
            Method::POST,
            "/api/v2/declared/{id}/action",
            |Path(id): Path<String>| async move { Json(format!("mounted:{id}")) },
        )?;
        let duplicate = registrar.register(
            &ctx,
            Method::POST,
            "/api/v2/declared/{id}/action",
            || async { StatusCode::IM_A_TEAPOT },
        );
        assert!(duplicate.is_err());
        Ok(())
    }
}

async fn body_json(response: Response) -> serde_json::Value {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the response body");
    serde_json::from_slice(&bytes).expect("response body is JSON")
}

fn post(path: &'static str) -> Request<Body> {
    Request::post(path)
        .body(Body::empty())
        .expect("valid request")
}

#[tokio::test]
async fn declared_routes_answer_503_until_the_plugin_registers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let http = ctx
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap()).unwrap(),
            (),
        )
        .await
        .unwrap();
    http.ready().await.unwrap();
    let service = ctx
        .get::<HttpServerService>()
        .unwrap()
        .trace(ctx.clone())
        .original()
        .clone();
    service.declare_routes(DECLARED).unwrap();
    let app = service.0.clone().with_host_routes(Router::new()).unwrap();

    let response = app
        .clone()
        .oneshot(
            Request::get("/api/v2/declared/plain")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = body_json(response).await;
    assert_eq!(body["error"]["error_code"], "unavailable");
    assert_eq!(
        body["error"]["message"],
        "declared plain route is not mounted"
    );
    assert_eq!(body["error"]["details"]["retryable"], true);
    assert_eq!(body["error"]["code"], "service_unavailable");

    let response = app
        .clone()
        .oneshot(post("/api/v2/declared/42/action"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["message"],
        "declared parameterized route is not mounted"
    );
    assert_eq!(body["error"]["details"]["retryable"], true);

    // Undeclared paths keep the host's ordinary 404.
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/v2/declared/other")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    assert!(service.route_inventory().unwrap().is_empty());
    let (registrar, mount) = service.0.registrar().unwrap();
    let plugin = Arc::new(ctx.plugin(Probe, registrar).await.unwrap());
    mount.bind(&plugin);
    plugin.ready().await.unwrap();
    let routes = service.route_inventory().unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].method, Method::POST);
    assert_eq!(&*routes[0].path, "/api/v2/declared/{id}/action");
    assert_eq!(&*routes[0].plugin_name, "test.declared-routes");
    assert!(routes[0].auth.is_none());

    let response = app
        .clone()
        .oneshot(post("/api/v2/declared/42/action"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 64).await.unwrap();
    assert_eq!(&bytes[..], b"\"mounted:42\"");

    // The declaration without an active registration keeps its fallback.
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/v2/declared/plain")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    plugin.dispose().await.unwrap();
    let response = app
        .clone()
        .oneshot(post("/api/v2/declared/42/action"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(service.route_inventory().unwrap().is_empty());
    let (registrar, mount) = service.0.registrar().unwrap();
    let replacement = Arc::new(ctx.plugin(Probe, registrar).await.unwrap());
    mount.bind(&replacement);
    replacement.ready().await.unwrap();
    assert_eq!(service.route_inventory().unwrap().len(), 1);
    replacement.dispose().await.unwrap();
    http.dispose().await.unwrap();
    assert!(service.route_inventory().is_err());
}
