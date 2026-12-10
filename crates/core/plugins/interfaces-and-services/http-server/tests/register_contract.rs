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

struct Probe;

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
        registrar.register_contract(
            &ctx,
            sdk_route!(V2, PROBE),
            || async move { Json("mounted") },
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
    let (registrar, mount) = service.0.registrar().unwrap();
    let plugin = Arc::new(ctx.plugin(Probe, registrar).await.unwrap());
    mount.bind(&plugin);
    plugin.ready().await.unwrap();
    let app = service.0.clone().with_plugin_routes(Router::new());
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
    plugin.dispose().await.unwrap();
    http.dispose().await.unwrap();
}
