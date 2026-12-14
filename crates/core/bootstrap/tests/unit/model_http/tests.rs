use super::*;
use crate::{router, service::builtin_runtime::BuiltinRuntime};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request},
};
use codeagent_plugin_cac_llm::{CatalogConfig, CatalogPlugin, ProviderRegistration};
use codeagent_plugin_model_providers::LoopbackModelProvider;
use codeagent_plugin_model_selection::{ModelSelectionPlugin, SelectionConfig};
use codeagent_plugin_session_management::storage::SqliteStore;
use model_access_contracts::services::ModelCatalogService;
use model_selection_contracts::services::ModelSelector;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tower::ServiceExt;

struct FixedTranscriptSelect;

impl model_selection_contracts::TranscriptModelSelect for FixedTranscriptSelect {
    fn select<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _routes: Option<ModelRouteScope>,
        _request: SessionModelRequest,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<ModelRef, model_access_contracts::ModelSelectionError>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(async {
            Ok(ModelRef {
                provider_id: Some("fixture".into()),
                model_id: "model".into(),
            })
        })
    }
}

struct FixedTranscriptPlugin;

impl cordis_plugin_sdk::Plugin for FixedTranscriptPlugin {
    type Config = Arc<FixedTranscriptSelect>;
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.transcript-model-selector"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: cordis_plugin_sdk::PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(
            model_selection_contracts::TranscriptModelSelector(input.clone()),
        ))
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

async fn test_catalog(runtime: &mut BuiltinRuntime, state: &mut ServerState, alternate: bool) {
    let providers = [("deepseek", 8081), ("zhipu", 8082)]
        .into_iter()
        .map(|(id, port)| ProviderRegistration {
            id: id.into(),
            name: id.into(),
            models: ["model", "vendor/alternate"]
                .into_iter()
                .take(if alternate { 2 } else { 1 })
                .map(|id| {
                    (
                        id.into(),
                        LoopbackModelProvider::new(
                            ([127, 0, 0, 1], port).into(),
                            id,
                            Some("fixture-secret"),
                        )
                        .unwrap(),
                    )
                })
                .collect(),
        })
        .collect();
    let catalog = runtime
        .mount_service::<_, ModelCatalogService>(
            CatalogPlugin::default(),
            CatalogConfig {
                default: ModelRef {
                    provider_id: Some("deepseek".into()),
                    model_id: "model".into(),
                },
                providers,
            },
        )
        .await
        .unwrap();
    let resolver_catalog = catalog.clone();
    let selector = runtime
        .mount_service::<_, ModelSelector>(
            ModelSelectionPlugin,
            SelectionConfig::new(Arc::new(state.storage.clone().unwrap()), catalog.clone())
                .with_model_resolver(Arc::new(move |scope, model| {
                    codeagent_plugin_cac_llm::resolve_model_reference(
                        &resolver_catalog,
                        scope,
                        model,
                    )
                })),
        )
        .await
        .unwrap();
    state.bind_model_catalog(catalog);
    state.bind_model_selector(selector);
}

async fn request(
    app: &Router,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.map_or_else(Body::empty, |json| Body::from(json.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let json = serde_json::from_slice(&body).unwrap();
    (status, json)
}

#[tokio::test]
async fn desktop_catalog_projects_the_effective_default() {
    use codeagent_plugin_configuration_and_feature_flags::{
        SettingsPlugin, settings::SettingsPaths,
    };
    use configuration_and_feature_flags_contracts::services::SettingsProvider;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        root.join("settings.json"),
        r#"{"provider":"stale","model":"stale","apiKey":"fixture-secret"}"#,
    )
    .unwrap();
    let catalog_path = |path: &std::path::Path| {
        let encoded: String = path
            .to_str()
            .unwrap()
            .bytes()
            .map(|byte| format!("%{byte:02X}"))
            .collect();
        format!("{CATALOG_PATH}?directory={encoded}")
    };
    let path = catalog_path(&bin);
    let project_path = catalog_path(&project);
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace(
            "project",
            "local-user",
            project.to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    let devices =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    devices
        .register_device("fixture", "local-user", "keychain:fixture")
        .unwrap();
    let device_token = devices
        .issue_token(
            "fixture",
            &[
                TokenScope::ProvidersRead,
                TokenScope::Read,
                TokenScope::Write,
            ],
            Duration::from_secs(60),
        )
        .unwrap();
    let resident_id = "resident:fixture";
    devices
        .register_device(resident_id, "local-user", "resident://fixture")
        .unwrap();
    let resident_token = devices
        .issue_token(
            resident_id,
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let resident_read_only = devices
        .issue_token(resident_id, &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let resident_token = resident_token.expose_secret();
    let mut state = ServerState::with_storage(store.clone());
    state.auth_token = Some("launcher".into());
    state.devices = Some(devices);
    state.resident_device_id = Some(Arc::from(resident_id));
    state.desktop_install_bin = Some(bin.clone());
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, SettingsProvider>(
            SettingsPlugin,
            Some(SettingsPaths {
                user_dir: root.clone(),
                home_dir: root.clone(),
                additional_dir: None,
            }),
        )
        .await
        .unwrap();
    test_catalog(&mut runtime, &mut state, true).await;
    let install_scope_loaded = Arc::new(std::sync::atomic::AtomicBool::new(false));
    state.model_settings_loader = Some(Arc::new({
        let install_scope_loaded = install_scope_loaded.clone();
        let bin = bin.clone();
        move |scope, workspace_root| {
            if std::path::Path::new(workspace_root) == bin.as_path() {
                assert_eq!(
                    scope,
                    &ModelRouteScope::new("local-user", Some("install".into()))
                );
                install_scope_loaded.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(())
        }
    }));
    let app = router(state);

    assert_eq!(
        request(&app, Method::GET, &path, "wrong", None).await.0,
        StatusCode::UNAUTHORIZED,
    );
    for (endpoint, status) in [(path.as_str(), StatusCode::NOT_FOUND)] {
        assert_eq!(
            request(
                &app,
                Method::GET,
                endpoint,
                device_token.expose_secret(),
                None
            )
            .await
            .0,
            status
        );
    }
    for (endpoint, scoped_status) in [
        (CATALOG_PATH.to_owned(), StatusCode::OK),
        (project_path, StatusCode::OK),
        (catalog_path(&root), StatusCode::NOT_FOUND),
        (format!("{path}&workspace=missing"), StatusCode::NOT_FOUND),
        (format!("{CATALOG_PATH}?unknown=1"), StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(
            request(
                &app,
                Method::GET,
                &endpoint,
                resident_read_only.expose_secret(),
                None
            )
            .await
            .0,
            StatusCode::FORBIDDEN,
            "{endpoint}"
        );
        assert_eq!(
            request(
                &app,
                Method::GET,
                &endpoint,
                device_token.expose_secret(),
                None
            )
            .await
            .0,
            scoped_status,
            "{endpoint}"
        );
    }
    assert_eq!(
        request(
            &app,
            Method::GET,
            crate::model_http::MODELS_PATH,
            resident_token,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
    );
    for (method, endpoint, body) in [(Method::GET, path.as_str(), Body::empty())] {
        let browser = Request::builder()
            .method(method)
            .uri(endpoint)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, "http://127.0.0.1")
            .header(header::AUTHORIZATION, format!("Bearer {resident_token}"))
            .body(body)
            .unwrap();
        assert_eq!(
            app.clone().oneshot(browser).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }

    for (preference, expected) in [
        (Some(("deepseek", "vendor/alternate")), "vendor/alternate"),
        (None, "model"),
    ] {
        let body = match preference {
            Some((provider_id, model_id)) => {
                json!({"model": {"provider_id": provider_id, "model_id": model_id}})
            }
            None => json!({"model": null}),
        };
        let (status, response) = request(
            &app,
            Method::PUT,
            DEFAULT_MODEL_PATH,
            resident_token,
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        match preference {
            Some((provider_id, model_id)) => {
                assert_eq!(response["model"]["provider_id"], provider_id);
                assert_eq!(response["model"]["model_id"], model_id);
            }
            None => assert!(response["model"].is_null()),
        }
        for token in ["launcher", resident_read_only.expose_secret()] {
            let (status, catalog) = request(&app, Method::GET, &path, token, None).await;
            assert_eq!(status, StatusCode::OK, "{catalog}");
            assert_eq!(catalog["default"]["default"], "deepseek");
            assert_eq!(catalog["default"]["deepseek"], expected);
        }
        let (_, ordinary) = request(&app, Method::GET, CATALOG_PATH, "launcher", None).await;
        assert!(ordinary["default"].get("default").is_none());
        assert_eq!(ordinary["default"]["deepseek"], "model");
    }
    let install_root = bin.to_str().unwrap();
    store
        .create_workspace(
            "foreign-install",
            "other-owner",
            install_root,
            "policy",
            "now",
        )
        .unwrap();
    assert_eq!(
        request(
            &app,
            Method::GET,
            &path,
            resident_read_only.expose_secret(),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    store
        .create_workspace("install", "local-user", install_root, "policy", "now")
        .unwrap();
    assert_eq!(
        request(
            &app,
            Method::GET,
            &path,
            resident_read_only.expose_secret(),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(install_scope_loaded.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(
        request(&app, Method::GET, &path, "launcher", None).await.0,
        StatusCode::NOT_FOUND
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn catalog_applies_scope_and_workspace_boundary_and_omits_secrets() {
    let store = SqliteStore::open_in_memory().unwrap();
    store.create_legacy_local_session("s").unwrap();
    store
        .create_workspace("foreign", "another-user", "/outside", "policy", "now")
        .unwrap();
    let devices =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    devices
        .register_device("fixture", "local-user", "keychain:fixture")
        .unwrap();
    let ttl = Duration::from_secs(60);
    let scoped = devices
        .issue_token("fixture", &[TokenScope::ProvidersRead], ttl)
        .unwrap();
    let read = devices
        .issue_token("fixture", &[TokenScope::Read], ttl)
        .unwrap();
    let write = devices
        .issue_token("fixture", &[TokenScope::Write], ttl)
        .unwrap();
    let combined = devices
        .issue_token(
            "fixture",
            &[TokenScope::Write, TokenScope::ProvidersRead],
            ttl,
        )
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.devices = Some(devices);
    let mut runtime = BuiltinRuntime::new();
    test_catalog(&mut runtime, &mut state, false).await;
    let query = |value: &'static str| {
        Query::<ModelCatalogQuery>::try_from_uri(&value.parse::<axum::http::Uri>().unwrap())
    };
    let headers = |token: &str| {
        let mut result = HeaderMap::new();
        result.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        result
    };
    let authorized = state
        .authorize_model_catalog_query(
            headers(scoped.expose_secret()),
            query("/?workspace=workspace-local&directory=.&refresh=true"),
        )
        .await
        .unwrap();
    let scope = authorized.scope().unwrap();
    assert_eq!(scope.owner_id, "local-user");
    assert_eq!(scope.workspace_id.as_deref(), Some("workspace-local"));
    assert!(authorized.refresh());
    for (token, uri, expected) in [
        (
            read.expose_secret(),
            "/?unexpected=1",
            StatusCode::FORBIDDEN,
        ),
        (
            scoped.expose_secret(),
            "/?unexpected=1",
            StatusCode::BAD_REQUEST,
        ),
        (
            scoped.expose_secret(),
            "/?workspace=foreign",
            StatusCode::NOT_FOUND,
        ),
    ] {
        let error = state
            .authorize_model_catalog_query(headers(token), query(uri))
            .await
            .unwrap_err();
        assert_eq!(error.status(), expected);
    }
    let app = router(state);

    let (status, json) = request(&app, Method::GET, CATALOG_PATH, "wrong", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{json}");
    let (status, json) = request(&app, Method::GET, CATALOG_PATH, read.expose_secret(), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(json["code"], "auth.scope_insufficient");
    let (status, json) = request(
        &app,
        Method::GET,
        &format!("{CATALOG_PATH}?workspace=workspace-local&directory=.&refresh=true"),
        scoped.expose_secret(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(
        json,
        json!({
            "providers": [
                {"id": "deepseek", "name": "deepseek", "source": "codeagent", "env": [], "options": {}, "models": {"model": {}}},
                {"id": "zhipu", "name": "zhipu", "source": "codeagent", "env": [], "options": {}, "models": {"model": {}}}
            ],
            "default": {"deepseek": "model", "zhipu": "model"}
        }),
    );

    let (status, json) = request(
        &app,
        Method::GET,
        DEFAULT_MODEL_PATH,
        read.expose_secret(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{json}");
    assert_eq!(json["code"], "auth.scope_insufficient");
    let (status, json) = request(
        &app,
        Method::GET,
        DEFAULT_MODEL_PATH,
        scoped.expose_secret(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(
        json,
        json!({"model": null, "deployment_default": {"provider_id": "deepseek", "model_id": "model"}}),
    );
    let (status, json) = request(
        &app,
        Method::PUT,
        DEFAULT_MODEL_PATH,
        scoped.expose_secret(),
        Some(json!({"model": null})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{json}");

    let (status, resolved) = request(
        &app,
        Method::PUT,
        DEFAULT_MODEL_PATH,
        write.expose_secret(),
        Some(json!({"model": {"provider_id": "", "model_id": "model"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(
        resolved["model"],
        json!({"provider_id":"deepseek", "model_id":"model"})
    );

    let personal = json!({"provider_id": "zhipu", "model_id": "model"});
    let deployment = json!({"provider_id": "deepseek", "model_id": "model"});
    for (token, expected) in [
        (write.expose_secret(), Value::Null),
        (combined.expose_secret(), deployment.clone()),
    ] {
        let (status, response) = request(
            &app,
            Method::PUT,
            DEFAULT_MODEL_PATH,
            token,
            Some(json!({"model": personal})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(
            response,
            json!({"model": personal, "deployment_default": expected})
        );
    }
    let (status, response) = request(
        &app,
        Method::GET,
        DEFAULT_MODEL_PATH,
        scoped.expose_secret(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        response,
        json!({"model": personal, "deployment_default": deployment})
    );

    for (selector, expected) in [
        ("workspace=foreign", StatusCode::NOT_FOUND),
        ("directory=%2e%2e%5coutside", StatusCode::BAD_REQUEST),
    ] {
        let (status, json) = request(
            &app,
            Method::GET,
            &format!("{CATALOG_PATH}?{selector}"),
            scoped.expose_secret(),
            None,
        )
        .await;
        assert_eq!(status, expected, "{json}");
    }
}

#[tokio::test]
async fn authorized_catalog_uses_the_persisted_workspace_and_masks_inherited_routes() {
    let store = SqliteStore::open_in_memory().unwrap();
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    for (workspace, owner) in [("project", "local-user"), ("foreign", "foreign-owner")] {
        store
            .create_workspace(
                workspace,
                owner,
                root_path.to_str().unwrap(),
                "policy",
                "now",
            )
            .unwrap();
    }
    let devices =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    devices
        .register_device("fixture", "local-user", "keychain:fixture")
        .unwrap();
    let token = devices
        .issue_token(
            "fixture",
            &[TokenScope::ProvidersRead],
            Duration::from_secs(60),
        )
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.devices = Some(devices);
    let mut runtime = BuiltinRuntime::new();
    test_catalog(&mut runtime, &mut state, false).await;

    let scope = ModelRouteScope::new("local-user", Some("project".into()));
    let _publication = state
        .model_catalog()
        .unwrap()
        .register_scoped_adapters(&scope, vec![], vec!["zhipu".into()])
        .unwrap();
    let loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    state.model_settings_loader = Some(Arc::new({
        let loads = loads.clone();
        move |loaded_scope, loaded_root| {
            assert_eq!(loaded_scope, &scope);
            assert_eq!(std::path::Path::new(loaded_root), root_path);
            loads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }
    }));
    let app = router(state);
    let token = token.expose_secret();
    let (status, project) = request(
        &app,
        Method::GET,
        &format!("{CATALOG_PATH}?workspace=project"),
        token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(project["default"], json!({"deepseek": "model"}));
    let (status, deployment) = request(&app, Method::GET, CATALOG_PATH, token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        deployment["default"],
        json!({"deepseek": "model", "zhipu": "model"})
    );
    let (status, _) = request(
        &app,
        Method::GET,
        &format!("{CATALOG_PATH}?workspace=foreign"),
        token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(loads.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[tokio::test]
async fn selection_validates_ownership_and_round_trips_through_the_model_endpoint() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("owned", "local-user", "/owned", "policy", "now")
        .unwrap();
    store
        .create_session("s", "owned", "config", "9999-01-01", "now")
        .unwrap();
    store
        .create_workspace("foreign", "another-user", "/outside", "policy", "now")
        .unwrap();
    store
        .create_session("foreign", "foreign", "config", "9999-01-01", "now")
        .unwrap();
    let devices =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    devices
        .register_device("fixture", "local-user", "keychain:fixture")
        .unwrap();
    let token = devices
        .issue_token(
            "fixture",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let write_only = devices
        .issue_token("fixture", &[TokenScope::Write], Duration::from_secs(60))
        .unwrap();
    let mut state = ServerState::with_storage(store.clone());
    state.devices = Some(devices);
    let mut runtime = BuiltinRuntime::new();
    test_catalog(&mut runtime, &mut state, false).await;
    let app = router(state);
    let token = token.expose_secret();

    for body in [
        json!({}),
        json!({"model": {"provider_id": "missing", "model_id": "model"}}),
    ] {
        let (status, json) =
            request(&app, Method::PUT, DEFAULT_MODEL_PATH, token, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    }

    let model_path = "/api/v1/sessions/s/model";
    let (status, _) = request(
        &app,
        Method::GET,
        model_path,
        write_only.expose_secret(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, saved) = request(&app, Method::GET, model_path, token, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        saved["model_selection"],
        json!({"provider_id": "deepseek", "model_id": "model"})
    );

    for (session, provider_id, expected) in [
        ("foreign", "missing", StatusCode::NOT_FOUND),
        ("s", "missing", StatusCode::BAD_REQUEST),
        ("s", "zhipu", StatusCode::OK),
        ("s", "missing", StatusCode::BAD_REQUEST),
    ] {
        let (status, json) = request(
            &app,
            Method::PUT,
            &format!("/api/v1/sessions/{session}/model"),
            token,
            Some(json!({
                "selection": {"kind": "fixed", "model": {"provider_id": provider_id, "model_id": "model"}}
            })),
        )
        .await;
        assert_eq!(status, expected, "{json}");
        if status == StatusCode::OK {
            assert_eq!(json["model_selection"]["provider_id"], provider_id);
        }
    }

    let (status, json) = request(&app, Method::GET, model_path, token, None).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(
        json["model_selection"],
        json!({"provider_id": "zhipu", "model_id": "model"})
    );

    runtime
        .unmount(&<ModelSelector as cordis_rs::Service>::NAME.into())
        .await
        .unwrap();
    let (status, json) = request(&app, Method::GET, model_path, token, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{json}");
}

#[tokio::test]
async fn transcript_model_is_absent_without_the_selector_service() {
    let state = ServerState::default();
    let result = transcript_session_model(
        &state,
        "missing",
        RequestIdentity::Launcher,
        SessionModelRequest::Read,
    )
    .await;
    assert!(matches!(result, Err(ModelHttpError::SessionNotFound)));
}

#[tokio::test]
async fn transcript_model_is_resolved_through_the_lifecycle_context() {
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, model_selection_contracts::TranscriptModelSelector>(
            FixedTranscriptPlugin,
            Arc::new(FixedTranscriptSelect),
        )
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    let result = transcript_session_model(
        &state,
        "session",
        RequestIdentity::Launcher,
        SessionModelRequest::Read,
    )
    .await;
    assert!(result.is_ok());
}
