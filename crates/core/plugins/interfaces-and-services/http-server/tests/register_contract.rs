//! `register_contract` 把 `sdk_route!` 声明的契约挂载到带版本前缀的路由上。
//!
//! 契约路径不带 `/api/v2` 前缀，声明中的版本决定挂载前缀；未在前缀下的路径不应命中，
//! 也验证了导出侧声明与运行期挂载使用同一组方法与路径。
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
};
use codeagent_plugin_http_server::{
    Auth, HttpRegistrar, HttpServerPlugin, HttpServerService, Json, Response, SdkContract,
    StatusCode, sdk_route,
};
use cordis_plugin_sdk::{Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io, sync::Arc};
use tower::ServiceExt;

const fn probe(builder: codeagent_plugin_http_server::OperationBuilder) -> SdkContract {
    builder
        .public()
        .auth(Auth::root())
        .tags(&["probe"])
        .capability("diagnostics", "inspect")
        .summary("契约注册探针")
        .returns(Response::without_schema(
            "json",
            200,
            "ProbeContractResponse",
            "探针响应",
        ))
}

const PROBE: SdkContract = probe(SdkContract::v2("probe.contract").get("/probe/contract"));
const FAILURE: SdkContract = probe(SdkContract::v2("probe.failure").get("/probe/failure"));
const PRIVATE_ID: SdkContract =
    probe(SdkContract::v2("https://private.invalid/?token=private-operation").get("/probe/opaque"));
const HEALTH_ALIAS: SdkContract = probe(SdkContract::v2("probe.health").get("/global/health"));
const SESSION_ALIAS: SdkContract =
    probe(SdkContract::v2("probe.session").get("/session/{other_id}"));
const DIAGNOSTICS_ALIAS: SdkContract =
    probe(SdkContract::v1("probe.export").post("/diagnostics/export"));
const REPLACEMENT: SdkContract = probe(SdkContract::v2("replacement.get").get("/probe/contract"));

struct Probe {
    replacement: bool,
}

impl Plugin for Probe {
    type Config = HttpRegistrar;
    type Input = HttpRegistrar;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.register-contract"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }
    async fn apply(&self, ctx: PluginRunContext, registrar: &Self::Input) -> io::Result<()> {
        if self.replacement {
            return registrar.register_contract(&ctx, sdk_route!(REPLACEMENT), || async {
                Json("replacement")
            });
        }
        let opaque = sdk_route!(PRIVATE_ID);
        registrar.register_contract(&ctx, opaque, || async { StatusCode::BAD_GATEWAY })?;
        let duplicate = registrar.register_contract(&ctx, opaque, || async { StatusCode::OK });
        assert_eq!(duplicate.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let declaration = sdk_route!(PROBE);
        assert_eq!(declaration.1.capability.resource, "diagnostics");
        assert_eq!(declaration.1.capability.action, "inspect");
        registrar.register_contract(&ctx, declaration, || async move { Json("mounted") })?;
        let duplicate = registrar.register_contract(&ctx, declaration, || async { Json("other") });
        assert_eq!(duplicate.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let collision =
            registrar.register_contract(&ctx, sdk_route!(HEALTH_ALIAS), || async { Json("wrong") });
        assert_eq!(collision.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let collision = registrar
            .register_contract(&ctx, sdk_route!(SESSION_ALIAS), || async { Json("wrong") });
        assert_eq!(collision.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let collision =
            registrar.register_contract(&ctx, sdk_route!(DIAGNOSTICS_ALIAS), || async {
                Json("wrong")
            });
        assert_eq!(collision.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        registrar.register_contract(&ctx, sdk_route!(FAILURE), || async {
            StatusCode::BAD_GATEWAY
        })?;
        assert!(
            registrar
                .register(
                    &ctx,
                    codeagent_plugin_http_server::Method::GET,
                    "/api/v2/probe/failure",
                    || async { StatusCode::OK },
                )
                .is_err()
        );
        registrar.register(
            &ctx,
            codeagent_plugin_http_server::Method::GET,
            "/api/v2/probe/plain",
            || async { Json("plain") },
        )
    }
}

#[path = "support/logs.rs"]
mod logs;

#[tokio::test]
async fn contract_handler_serves_under_version_prefix_only() {
    let (_guard, logs) = logs::capture();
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
    let host = Router::new().route(
        "/api/v1/diagnostics/export",
        axum::routing::post(|| async { StatusCode::NO_CONTENT }),
    );
    let app = service.0.clone().with_host_routes(host).unwrap();
    let port = service.0.local_addr().unwrap().port();
    service
        .0
        .serve(app.clone(), Box::pin(async {}))
        .await
        .unwrap();
    let app = codeagent_plugin_http_server::middleware::apply(
        app,
        None,
        |request, next| next.run(request),
        |_, _| {},
    );
    let (registrar, mount) = service.0.registrar().unwrap();
    let plugin = Arc::new(
        ctx.plugin(Probe { replacement: false }, registrar)
            .await
            .unwrap(),
    );
    mount.bind(&plugin);
    plugin.ready().await.unwrap();
    // A host router assembled after registration must reject an already staged collision too.
    assert!(
        service
            .0
            .clone()
            .with_host_routes(
                Router::new().route("/api/v2/probe/contract", axum::routing::get(|| async {}))
            )
            .is_err()
    );
    for (method, path) in [
        ("GET", "/api/v2/probe/contract"),
        ("GET", "/api/v2/probe/plain"),
        ("POST", "/api/v1/diagnostics/export"),
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("x-codeagent-operation-id", "previous.owner")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CONFLICT);
    }
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/v2/probe/opaque?token=private-query")
                .header("authorization", "Bearer private-auth")
                .header("x-codeagent-operation-id", PRIVATE_ID.operation.id)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let get = |path: &'static str| {
        app.clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
    };
    assert_eq!(
        get("/api/v2/probe/failure").await.unwrap().status(),
        StatusCode::BAD_GATEWAY
    );
    let res = get("/api/v2/probe/contract").await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(res.into_body(), 64).await.unwrap()[..],
        b"\"mounted\""
    );
    for path in ["/probe/contract", "/api/v1/probe/contract"] {
        assert_eq!(get(path).await.unwrap().status(), StatusCode::NOT_FOUND);
    }
    for (id, template) in [
        ("probe.contract", "/probe/contract"),
        ("session.list", "/session"),
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::get(format!("/api/v2/sdk/operations/{id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let descriptor: (String, String) =
            serde_json::from_slice(&to_bytes(res.into_body(), 256).await.unwrap()).unwrap();
        assert_eq!(descriptor, ("GET".into(), template.into()));
    }
    assert_eq!(
        get("/api/v2/probe/plain").await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        get("/api/v2/sdk/operations/probe.plain")
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get("/api/v1/sdk/operations/probe.contract")
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    for id in ["global.event", "event.subscribe"] {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/api/v2/sdk/operations/{id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let envelope: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert!(
            envelope
                .to_string()
                .contains("sdk.stream_requires_subscription")
        );
    }
    plugin.dispose().await.unwrap();
    assert_eq!(
        get("/api/v2/sdk/operations/probe.contract")
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let (registrar, mount) = service.0.registrar().unwrap();
    let replacement = Arc::new(
        ctx.plugin(Probe { replacement: true }, registrar)
            .await
            .unwrap(),
    );
    mount.bind(&replacement);
    replacement.ready().await.unwrap();
    for (id, expected) in [
        ("probe.contract", StatusCode::CONFLICT),
        ("replacement.get", StatusCode::OK),
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::get("/api/v2/probe/contract")
                    .header("x-codeagent-operation-id", id)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), expected);
    }
    replacement.dispose().await.unwrap();
    http.dispose().await.unwrap();
    let output = logs();
    assert!(!output.contains("private-"));
    assert!(!output.contains("private.invalid"));
    for message in [
        "HTTP route registered",
        "HTTP route registration conflict",
        "http_request_failed",
        "HTTP route unregistered",
    ] {
        assert!(
            output.lines().any(|line| line.contains(message)
                && line.contains("_OTHER")
                && line.contains("register-contract")),
            "{message}"
        );
    }
    assert_eq!(output.matches("HTTP listener started").count(), 1);
    assert_eq!(output.matches("HTTP listener stopped").count(), 1);
    assert!(output.contains(&format!("port={port}")));
    assert!(
        output
            .lines()
            .any(|line| line.contains("http_request_failed")
                && line.contains("register-contract")
                && line.contains("probe.failure")
                && line.contains("502")),
        "{output}"
    );
    for message in [
        "HTTP route registered",
        "HTTP route unregistered",
        "duplicate_operation",
        "duplicate_route",
        "builtin_conflict",
        "host_route",
        "operation_not_found",
    ] {
        assert!(output.contains(message), "{message} missing from {output}");
    }
    assert!(
        output
            .lines()
            .any(|line| line.contains("duplicate_operation")
                && line.contains("existing_plugin")
                && line.contains("probe.contract"))
    );
    assert!(output.contains("GET /api/v2/probe/failure"));
    assert!(!output.contains("/sdk/operations/probe.contract"));
    assert!(!output.contains("previous.owner"));
}
