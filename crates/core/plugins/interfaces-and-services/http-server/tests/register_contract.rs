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
    Auth, Capability, Contract, HttpRegistrar, HttpServerPlugin, HttpServerService, Json,
    RequestType, Response, StatusCode, sdk_route,
};
use cordis_plugin_sdk::{Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io, sync::Arc};
use tower::ServiceExt;

const PROBE: Contract = Contract {
    id: "probe.contract",
    visibility: "public",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "ProbeContractResponse",
    method: "GET",
    path: "/probe/contract",
    tags: &["probe"],
    summary: "契约注册探针",
    description: None,
    auth: Auth {
        kind: "root",
        scope: None,
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "探针响应",
        schema: None,
    },
    capability: Capability {
        resource: "probe",
        action: "contract",
    },
};

const HEALTH_ALIAS: Contract = Contract {
    id: "probe.health",
    path: "/global/health",
    ..PROBE
};

const SESSION_ALIAS: Contract = Contract {
    id: "probe.session",
    path: "/session/{other_id}",
    ..PROBE
};

const DIAGNOSTICS_ALIAS: Contract = Contract {
    id: "probe.export",
    path: "/diagnostics/export",
    method: "POST",
    ..PROBE
};

const REPLACEMENT: Contract = Contract {
    id: "replacement.get",
    ..PROBE
};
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
            return registrar.register_contract(&ctx, sdk_route!(V2, REPLACEMENT), || async {
                Json("replacement")
            });
        }
        let declaration = sdk_route!(V2, PROBE);
        registrar.register_contract(&ctx, declaration, || async move { Json("mounted") })?;
        let duplicate = registrar.register_contract(&ctx, declaration, || async { Json("other") });
        assert_eq!(duplicate.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let collision = registrar.register_contract(&ctx, sdk_route!(V2, HEALTH_ALIAS), || async {
            Json("wrong")
        });
        assert_eq!(collision.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let collision =
            registrar.register_contract(&ctx, sdk_route!(V2, SESSION_ALIAS), || async {
                Json("wrong")
            });
        assert_eq!(collision.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let collision =
            registrar.register_contract(&ctx, sdk_route!(V1, DIAGNOSTICS_ALIAS), || async {
                Json("wrong")
            });
        assert_eq!(collision.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        registrar.register(
            &ctx,
            codeagent_plugin_http_server::Method::GET,
            "/api/v2/probe/plain",
            || async { Json("plain") },
        )
    }
}

#[tokio::test]
async fn contract_handler_serves_under_version_prefix_only() {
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
    let get = |path: &'static str| {
        app.clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
    };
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
}
