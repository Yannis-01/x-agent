//! Real plugin-route coverage for the model catalog, session selection and default model.

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode, header},
    response::Response,
};
use codeagent_plugin_http_server::HttpServerPlugin;
use codeagent_plugin_model_selection::{
    CatalogAuthorization, CatalogCaller, CatalogProviderRead, CatalogRead, CatalogReader,
    CatalogScopeResolver, DeclaredProviderRead, DeclaredUnavailable, DefaultModelUpdater,
    ModelSelectionPlugin, ProvidersReadCheck, RefreshPublisher, SelectionConfig,
    SessionScopeResolver,
};
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{ModelRef, ModelRouteScope};
use core_runtime_services::http_server::{HttpServerService, NativeResidentClient, RequestPrincipal};
use model_access_contracts::{
    ModelSelectionCatalog, ModelSelectionCommit, ModelSelectionError,
    services::{CatalogContribution, CatalogContributor, CatalogContributorService},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tower::ServiceExt;

const OWNER: &str = "local-user";

struct TestCatalog {
    default: ModelRef,
    alternatives: Vec<ModelRef>,
}

impl ModelSelectionCatalog for TestCatalog {
    fn deployment_default(&self) -> &ModelRef {
        &self.default
    }

    fn is_available(&self, model: &ModelRef) -> bool {
        *model == self.default || self.alternatives.contains(model)
    }

    fn commit_if_available(
        &self,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError> {
        if !self.is_available(model) {
            return Err(ModelSelectionError::ModelUnavailable);
        }
        commit()
    }
}

fn model_ref(provider_id: &str, model_id: &str) -> ModelRef {
    ModelRef {
        provider_id: Some(provider_id.into()),
        model_id: model_id.into(),
    }
}

fn catalog_read() -> CatalogRead {
    CatalogRead {
        providers: vec![
            CatalogProviderRead {
                id: "first".into(),
                name: "First".into(),
                custom: false,
                model_ids: vec!["model-a".into()],
                unavailable_reason: None,
            },
            CatalogProviderRead {
                id: "disabled".into(),
                name: "Disabled".into(),
                custom: true,
                model_ids: vec!["old".into()],
                unavailable_reason: Some("provider_disabled"),
            },
            CatalogProviderRead {
                id: "custom-ready".into(),
                name: "custom-ready".into(),
                custom: true,
                model_ids: vec!["custom-model".into()],
                unavailable_reason: None,
            },
        ],
        defaults: BTreeMap::from([("first".to_owned(), "model-a".to_owned())]),
        declared: BTreeMap::from([(
            "custom-ready".to_owned(),
            DeclaredProviderRead {
                name: "Custom Ready".into(),
                model_ids: vec!["custom-model".into()],
                model_names: BTreeMap::from([(
                    "custom-model".to_owned(),
                    "Friendly".to_owned(),
                )]),
                base_url: Some("https://provider.example/v1".into()),
                credential_configured: true,
                read_only: false,
                unavailable: DeclaredUnavailable::Other,
            },
        )]),
    }
}

struct FakeContributor(Arc<AtomicBool>);

impl CatalogContributor for FakeContributor {
    fn contribute(&self, _scope: Option<&ModelRouteScope>) -> CatalogContribution {
        CatalogContribution {
            provider_id: "first".into(),
            top_level: BTreeMap::from([("catalog_status".to_owned(), json!("ready"))]),
            models: BTreeMap::from([(
                "model-a".to_owned(),
                model_access_contracts::services::ContributionModel {
                    max_context_tokens: Some(4096.0),
                    max_input_tokens: Some(3072.0),
                    fields: BTreeMap::from([("load".to_owned(), json!(2))]),
                },
            )]),
        }
    }

    fn refresh_if_cold(&self, _scope: Option<&ModelRouteScope>, force: bool) {
        if force {
            self.0.store(true, Ordering::SeqCst);
        }
    }
}

struct ContributorPlugin;

impl Plugin for ContributorPlugin {
    type Config = Arc<AtomicBool>;
    type Input = Arc<AtomicBool>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.catalog-contributor"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, refreshed: &Self::Input) -> io::Result<()> {
        context
            .provide(Arc::new(CatalogContributorService(vec![Arc::new(
                FakeContributor(refreshed.clone()),
            )])))
            .map_err(io::Error::other)
            .map(|_| ())
    }
}

struct Fixture {
    _runtime: Runtime,
    router: Router,
    refreshed: Arc<AtomicBool>,
    contributed: Arc<AtomicBool>,
    store: SqliteStore,
}

async fn start(providers_read: bool) -> Fixture {
    start_with_updater(providers_read, None).await
}

async fn start_with_updater(providers_read: bool, updater: Option<DefaultModelUpdater>) -> Fixture {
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

    let refreshed = Arc::new(AtomicBool::new(false));
    let contributed = Arc::new(AtomicBool::new(false));
    let contributor = context.plugin(ContributorPlugin, contributed.clone()).await;
    contributor
        .expect("contributor plugin")
        .ready()
        .await
        .expect("contributor plugin ready");
    assert!(
        context.get::<CatalogContributorService>().is_ok(),
        "contributor service is visible"
    );

    let store = SqliteStore::open_in_memory().unwrap();
    let default = model_ref("first", "model-a");
    let alternative = model_ref("second", "model-b");
    let catalog = Arc::new(TestCatalog {
        default: default.clone(),
        alternatives: vec![alternative.clone()],
    });
    let reader: CatalogReader = Arc::new(|_scope| Box::pin(async move { Ok(catalog_read()) }));
    let scope: CatalogScopeResolver = Arc::new(|caller: CatalogCaller<'_>, _query, is_v2| {
        let owner = caller.owner.map(str::to_owned);
        Box::pin(async move {
            Ok(CatalogAuthorization {
                scope: owner.map(|owner| ModelRouteScope::new(owner, None)),
                desktop_default: is_v2,
                desktop_bin: false,
            })
        })
    });
    let refresh: RefreshPublisher = {
        let refreshed = refreshed.clone();
        Arc::new(move || {
            let refreshed = refreshed.clone();
            Box::pin(async move {
                refreshed.store(true, Ordering::SeqCst);
            })
        })
    };
    let providers: ProvidersReadCheck = Arc::new(move |_| providers_read);
    let session_scope: SessionScopeResolver = Arc::new(|_session, _scope| Ok(None));
    let mut config = SelectionConfig::new(Arc::new(store.clone()), catalog)
        .with_catalog_reader(reader)
        .with_catalog_scope_resolver(scope)
        .with_refresh_publisher(refresh)
        .with_providers_read_check(providers)
        .with_session_scope(session_scope);
    if let Some(updater) = updater {
        config = config.with_default_model_updater(updater);
    }
    let selection = context.plugin(ModelSelectionPlugin, config).await;
    selection
        .expect("model selection plugin")
        .ready()
        .await
        .expect("model selection plugin ready");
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
        refreshed,
        contributed,
        store,
    }
}

async fn request(
    router: &Router,
    method: Method,
    path: &str,
    principal: Option<RequestPrincipal>,
    native: bool,
    body: Option<Value>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut builder = Request::builder().method(method).uri(path);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let mut request = builder.body(body).expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    if native {
        request.extensions_mut().insert(NativeResidentClient);
    }
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    let headers = response.headers().clone();
    (status, body_json(response).await, headers)
}

async fn body_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

fn device(owner: &str) -> RequestPrincipal {
    RequestPrincipal::Device {
        owner_id: owner.into(),
    }
}

#[tokio::test]
async fn catalog_routes_require_an_authenticated_identity() {
    let fixture = start(true).await;
    for path in ["/api/v1/models", "/api/v2/config/providers"] {
        let (status, body, _) = request(
            &fixture.router,
            Method::GET,
            path,
            None,
            false,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert_eq!(body["code"], "permission_denied");
    }
}

#[tokio::test]
async fn v1_catalog_projects_the_public_provider_rows() {
    let fixture = start(true).await;
    let (status, body, headers) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/models",
        Some(RequestPrincipal::Launcher),
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(body["default"]["first"], "model-a");
    let first = body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["id"] == "first")
        .unwrap();
    assert_eq!(first["source"], "codeagent");
    assert_eq!(first["models"]["model-a"], json!({}));
    let disabled = body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["id"] == "disabled")
        .unwrap();
    assert_eq!(disabled["source"], "custom");
    assert_eq!(
        disabled["models"]["old"],
        json!({"disabled": true, "disabled_reason": "provider_disabled"})
    );
    assert!(body.get("catalog_status").is_none());
}

#[tokio::test]
async fn v2_catalog_projects_declarations_and_merges_contributions() {
    let fixture = start(true).await;
    let (status, body, _) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/config/providers?refresh=true",
        Some(RequestPrincipal::Launcher),
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(fixture.refreshed.load(Ordering::SeqCst));
    assert!(fixture.contributed.load(Ordering::SeqCst));
    assert_eq!(body["catalog_status"], "ready");
    assert_eq!(body["default"]["default"], "first");
    assert_eq!(body["default"]["first"], "model-a");
    let custom = body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["id"] == "custom-ready")
        .expect("declared provider is projected");
    assert_eq!(custom["source"], "custom");
    assert_eq!(custom["status"], "available");
    assert_eq!(custom["readOnly"], false);
    assert_eq!(custom["options"]["baseURL"], "https://provider.example/v1");
    assert_eq!(custom["models"]["custom-model"]["name"], "Friendly");
    let first = body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["id"] == "first")
        .unwrap();
    assert_eq!(first["models"]["model-a"]["load"], 2);
    assert_eq!(first["models"]["model-a"]["max_context_tokens"], 4096.0);
    assert_eq!(first["models"]["model-a"]["max_input_tokens"], 3072.0);
}

#[tokio::test]
async fn session_selection_round_trips_and_rejects_other_owners() {
    let fixture = start(true).await;
    let initial = model_ref("first", "model-a");
    fixture
        .store
        .create_local_session_with_model("session", Some(&initial))
        .unwrap();
    let (status, created, _) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/sessions/session/model",
        Some(device(OWNER)),
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(
        created["model_selection"],
        json!({"provider_id": "first", "model_id": "model-a"})
    );

    let (status, selected, _) = request(
        &fixture.router,
        Method::PUT,
        "/api/v1/sessions/session/model",
        Some(device(OWNER)),
        false,
        Some(json!({
            "selection": {
                "kind": "fixed",
                "model": {"provider_id": "second", "model_id": "model-b"}
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{selected}");
    assert_eq!(
        selected["model_selection"],
        json!({"provider_id": "second", "model_id": "model-b"})
    );

    let (status, denied, _) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/sessions/session/model",
        Some(device("other-owner")),
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
}

#[tokio::test]
async fn default_model_reports_the_deployment_default() {
    let fixture = start(true).await;
    let (status, body, _) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/preferences/default-model",
        Some(RequestPrincipal::Launcher),
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["model"], Value::Null);
    assert_eq!(
        body["deployment_default"],
        json!({"provider_id": "first", "model_id": "model-a"})
    );

    let (status, body, _) = request(
        &fixture.router,
        Method::PUT,
        "/api/v1/preferences/default-model",
        Some(RequestPrincipal::Launcher),
        false,
        Some(json!({"model": {"provider_id": "second", "model_id": "model-b"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["model"],
        json!({"provider_id": "second", "model_id": "model-b"})
    );
    assert_eq!(
        body["deployment_default"],
        json!({"provider_id": "first", "model_id": "model-a"})
    );
}

#[tokio::test]
async fn unavailable_default_model_updater_does_not_fall_back_to_a_direct_write() {
    let updater: DefaultModelUpdater = Arc::new(|_, _, _| Err(ModelSelectionError::Unavailable));
    let fixture = start_with_updater(true, Some(updater)).await;
    let path = "/api/v1/preferences/default-model";
    let (status, body, _) = request(
        &fixture.router,
        Method::PUT,
        path,
        Some(RequestPrincipal::Launcher),
        false,
        Some(json!({"model": {"provider_id": "second", "model_id": "model-b"}})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

    let (status, body, _) = request(
        &fixture.router,
        Method::GET,
        path,
        Some(RequestPrincipal::Launcher),
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["model"], Value::Null);
}

#[tokio::test]
async fn default_model_write_without_providers_read_omits_the_deployment_default() {
    let fixture = start(false).await;
    let (status, body, _) = request(
        &fixture.router,
        Method::PUT,
        "/api/v1/preferences/default-model",
        Some(RequestPrincipal::Launcher),
        false,
        Some(json!({"model": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["model"], Value::Null);
    assert_eq!(body["deployment_default"], Value::Null);
}
