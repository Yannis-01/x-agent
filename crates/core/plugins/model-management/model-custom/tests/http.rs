//! Real plugin-route coverage for provider management and connectivity probes.

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode, header},
    response::Response,
};
use codeagent_plugin_cac_llm::CacLlmPlugin;
use codeagent_plugin_http_server::HttpServerPlugin;
use codeagent_plugin_model_custom::{
    CustomModelPlugin, CustomModelPluginConfig, HttpConfig, LockSettings, ModelWorkspaceError,
    ModelWorkspaceHost, ProjectSettings, ProviderManagement, ProviderManagementPolicy,
    SettingsModelConnections, is_provider_read, is_provider_write,
};
use configuration_and_feature_flags_contracts::settings::{Document, SettingsError};
use cordis_plugin_sdk::{Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{ModelRef, ModelRouteScope};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use std::{io, sync::Arc};
use tower::ServiceExt;

const SECRET: &str = "provider-http-fixture-secret";

struct NoWorkspace;

impl ModelWorkspaceHost for NoWorkspace {
    fn authorize_catalog_scope(
        &self,
        _owner: Option<&str>,
        _workspace: Option<&str>,
        _directory: Option<&str>,
    ) -> Result<Option<ModelRouteScope>, ModelWorkspaceError> {
        Ok(None)
    }

    fn resolve_workspace(
        &self,
        _owner: Option<&str>,
        _workspace: Option<&str>,
        _directory: Option<&str>,
    ) -> Result<Option<(ModelRouteScope, String)>, ModelWorkspaceError> {
        Ok(None)
    }
}

struct Fixture {
    _runtime: Runtime,
    router: Router,
}

async fn start() -> Fixture {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address"))
                .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    let catalog = context
        .plugin(
            CacLlmPlugin,
            ModelRef {
                provider_id: None,
                model_id: String::new(),
            },
        )
        .await
        .expect("model catalog plugin");
    catalog.ready().await.expect("model catalog ready");

    let document: Document = serde_json::from_value(json!({
        "enterprise": {"providers": {"lab": {
            "apiBaseUrl": "https://provider.example/v1",
            "apiKey": SECRET,
            "mainModel": "org/model"
        }}}
    }))
    .unwrap();
    let management = ProviderManagement::new(
        document,
        ProviderManagementPolicy {
            valid_base_url: |_| true,
            has_environment_credential: |_| false,
            profile_available: |_| true,
            protect_credential: |key| Ok(key.to_owned()),
        },
    )
    .unwrap();
    let lock_settings: LockSettings =
        Arc::new(|| Box::pin(async { Err(SettingsError::Unavailable("unused lock".into())) }));
    let project_settings: ProjectSettings =
        Arc::new(|_| Err(SettingsError::Unavailable("unused project".into())));
    let connections = SettingsModelConnections {
        connect: |_, _, _, _| Err(io::Error::other("unused gateway")),
        decrypt: |_| Err(io::Error::other("unused credential")),
        profile_available: |_| true,
    };
    let config = CustomModelPluginConfig::from_registrations(Vec::new()).with_http(HttpConfig {
        management: Some(Arc::new(management)),
        connections,
        workspace: Arc::new(NoWorkspace),
        lock_settings,
        project_settings,
        probe_runtime: Arc::new(|| None),
    });
    let custom = context
        .plugin(CustomModelPlugin, config)
        .await
        .expect("custom model plugin");
    custom.ready().await.expect("custom model plugin ready");
    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    Fixture {
        _runtime: runtime,
        router,
    }
}

async fn request(
    router: &Router,
    method: Method,
    path: &str,
    principal: Option<RequestPrincipal>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let mut request = builder.body(body).expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    (status, body_json(response).await)
}

async fn body_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

fn device() -> RequestPrincipal {
    RequestPrincipal::Device {
        owner_id: "local-user".to_owned(),
    }
}

#[tokio::test]
async fn provider_routes_require_an_authenticated_identity() {
    let fixture = start().await;

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/model-providers",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "permission_denied");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/model-providers",
        None,
        Some(json!({"provider_id":"x","apiBaseUrl":"https://x.example/v1"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "permission_denied");
}

#[tokio::test]
async fn launcher_and_device_principals_can_read_without_exposing_credentials() {
    let fixture = start().await;

    for principal in [
        RequestPrincipal::Launcher,
        RequestPrincipal::Device {
            owner_id: "local-user".to_owned(),
        },
    ] {
        let (status, body) = request(
            &fixture.router,
            Method::GET,
            "/api/v1/model-providers",
            Some(principal),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let lab = body
            .as_array()
            .and_then(|providers| {
                providers
                    .iter()
                    .find(|provider| provider["provider_id"] == "lab")
            })
            .expect("configured provider");
        assert_eq!(lab["credential_configured"], true);
        assert!(!body.to_string().contains(SECRET), "{body}");
    }
}

#[tokio::test]
async fn probe_requires_identity_and_reports_a_missing_service() {
    let fixture = start().await;

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v1/model-providers/lab/test",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["code"], "permission_denied");

    for principal in [RequestPrincipal::Launcher, device()] {
        let (status, body) = request(
            &fixture.router,
            Method::POST,
            "/api/v1/model-providers/lab/test",
            Some(principal),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], false);
        assert_eq!(
            body["reason"],
            "Test failed: custom model service is unavailable"
        );
        assert!(!body.to_string().contains(SECRET), "{body}");
    }
}

#[test]
fn provider_route_classification_matches_the_host_scope_rules() {
    assert!(is_provider_read(&Method::GET, "/api/v1/model-providers"));
    assert!(!is_provider_read(&Method::POST, "/api/v1/model-providers"));
    assert!(is_provider_write(&Method::POST, "/api/v1/model-providers"));
    assert!(is_provider_write(
        &Method::POST,
        "/api/v1/model-providers/{provider_id}/test"
    ));
    assert!(is_provider_read(&Method::POST, "/api/v2/provider/auth/get"));
    assert!(is_provider_write(&Method::POST, "/api/v2/provider/test"));
    assert!(!is_provider_write(
        &Method::POST,
        "/api/v2/provider/auth/get"
    ));
}
