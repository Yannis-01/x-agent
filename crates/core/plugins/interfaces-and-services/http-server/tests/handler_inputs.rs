use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{
        DefaultBodyLimit, Request,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    handler::Handler,
};
use codeagent_plugin_http_server::{
    ApiError, HttpRegistrar, HttpServerPlugin, HttpServerService, Json, Method, Path, Query,
    StatusCode,
};
use cordis_plugin_sdk::{Plugin, PluginRunContext, Runtime};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tower::ServiceExt;

#[derive(Deserialize)]
struct Options {
    verbose: Option<bool>,
}

#[derive(Deserialize)]
struct Input {
    count: u32,
}

type ProbeInputs = (Path<u32>, Query<Options>, Json<Input>);

struct Probe(Arc<AtomicUsize>);

impl Plugin for Probe {
    type Config = HttpRegistrar;
    type Input = HttpRegistrar;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.handler-inputs"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    async fn apply(&self, ctx: PluginRunContext, registrar: &Self::Input) -> io::Result<()> {
        registrar.register(
            &ctx,
            Method::POST,
            "/api/v2/legacy/{id}",
            |path: Result<axum::extract::Path<u32>, PathRejection>,
             query: Result<axum::extract::Query<Options>, QueryRejection>,
             body: Result<axum::Json<Input>, JsonRejection>| async move {
                Json([path.is_err(), query.is_err(), body.is_err()])
            },
        )?;
        let calls = self.0.clone();
        let handle = move |(Path(id), Query(options), Json(input)): ProbeInputs| async move {
            calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(id, 7);
            if input.count == 0 {
                return Err(ApiError::invalid_request(
                    "probe.zero",
                    "Count must be positive",
                ));
            }
            Ok(Json((input.count, options.verbose)))
        };
        registrar.register(
            &ctx,
            Method::POST,
            "/api/v2/probe/{id}",
            handle.layer(tower::layer::util::Identity::new()),
        )
    }
}

#[tokio::test]
async fn registered_handler_validates_arguments_before_business_code() {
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
    let (registrar, mount) = service.0.registrar().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let plugin = Arc::new(ctx.plugin(Probe(calls.clone()), registrar).await.unwrap());
    mount.bind(&plugin);
    plugin.ready().await.unwrap();
    let app = service
        .0
        .clone()
        .with_plugin_routes(Router::new())
        .layer(DefaultBodyLimit::max(32));
    let post = |path, media, body: &'static str| {
        app.clone().oneshot(
            Request::post(path)
                .header("content-type", media)
                .body(Body::from(body))
                .unwrap(),
        )
    };
    let valid = "/api/v2/probe/7";
    let json = "application/json";
    let legacy = post("/api/v2/legacy/bad?verbose=bad", json, "{}")
        .await
        .unwrap();
    assert_eq!(legacy.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(legacy.into_body(), 64).await.unwrap()[..],
        b"[true,true,true]"
    );
    for (path, body, expected_path) in [
        ("/api/v2/probe/bad", r#"{"count":1}"#, json!(["id"])),
        (
            "/api/v2/probe/7?verbose=bad",
            r#"{"count":1}"#,
            json!(["verbose"]),
        ),
        (valid, "{", json!([])),
        (valid, "{}", json!(["count"])),
        (valid, r#"{"count":"wrong"}"#, json!(["count"])),
    ] {
        let res = post(path, json, body).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let data: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(data["error"]["code"], "invalid_request");
        assert_eq!(data["error"]["error_code"], "probe.invalid_request");
        let issue = &data["error"]["details"]["validation_errors"][0];
        assert_eq!(issue["path"], expected_path);
        assert!(issue["message"].is_string());
    }
    assert_eq!(
        post(valid, "text/plain", "{}").await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        post(
            valid,
            json,
            r#"{"count":1,"extra":"abcdefghijklmnopqrstuvwxyz"}"#
        )
        .await
        .unwrap()
        .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let res = post(valid, json, r#"{"count":2}"#).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(res.into_body(), 4096).await.unwrap()[..],
        b"[2,null]"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let res = post(valid, json, r#"{"count":0}"#).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let data: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(data["error"]["error_code"], "probe.zero");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    plugin.dispose().await.unwrap();
    http.dispose().await.unwrap();
}

#[tokio::test]
async fn optional_json_allows_absence_and_still_validates_supplied_input() {
    let app = Router::new().route(
        "/api/v2/probe",
        axum::routing::post(|input: Option<Json<Input>>| async move {
            Json(input.map(|Json(value)| value.count))
        }),
    );
    let request = |content_type, body: &'static str| {
        let mut builder = Request::post("/api/v2/probe");
        if let Some(media) = content_type {
            builder = builder.header("content-type", media);
        }
        app.clone().oneshot(builder.body(Body::from(body)).unwrap())
    };
    let absent = request(None, "").await.unwrap();
    assert_eq!(absent.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(absent.into_body(), 64).await.unwrap()[..],
        b"null"
    );
    let invalid = request(Some("application/json"), "{}").await.unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let error: Value =
        serde_json::from_slice(&to_bytes(invalid.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(error["error"]["error_code"], "probe.invalid_request");
}

#[tokio::test]
async fn reload_reports_invalid_types_before_dispatch() {
    let router = codeagent_plugin_http_server::server_lifecycle::routes::<()>(
        None,
        |_| true,
        |_| panic!("invalid reload published an event"),
    )
    .into_router();
    for version in ["v1", "v2"] {
        for (types, expected) in [(json!([]), ">=1"), (json!(["unknown"]), "Invalid option")] {
            let request = Request::post(format!("/api/{version}/server/reload"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"types": types}).to_string()))
                .unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                body["error"]["details"]["validation_errors"][0]["path"][0], "types",
                "{body}"
            );
            assert!(
                body["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(expected),
                "{body}"
            );
        }
    }
}
