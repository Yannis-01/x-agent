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
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tower::ServiceExt;

async fn test_catalog(runtime: &mut BuiltinRuntime, state: &mut ServerState) {
    let providers = [("deepseek", 8081), ("zhipu", 8082)]
        .into_iter()
        .map(|(id, port)| ProviderRegistration {
            id: id.into(),
            name: id.into(),
            models: BTreeMap::from([(
                "model".into(),
                LoopbackModelProvider::new(
                    ([127, 0, 0, 1], port).into(),
                    "model",
                    Some("fixture-secret"),
                )
                .unwrap(),
            )]),
        })
        .collect();
    let catalog = runtime
        .mount_service::<_, ModelCatalogService>(
            CatalogPlugin::default(),
            CatalogConfig {
                default: ModelRef {
                    provider_id: "deepseek".into(),
                    model_id: "model".into(),
                },
                providers,
            },
        )
        .await
        .unwrap();
    let selector = runtime
        .mount_service::<_, ModelSelector>(
            ModelSelectionPlugin,
            SelectionConfig::new(Arc::new(state.storage.clone().unwrap()), catalog.clone()),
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
    test_catalog(&mut runtime, &mut state).await;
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
                {"id": "deepseek", "name": "deepseek", "env": [], "options": {}, "models": {"model": {}}},
                {"id": "zhipu", "name": "zhipu", "env": [], "options": {}, "models": {"model": {}}}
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
    test_catalog(&mut runtime, &mut state).await;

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
            assert_eq!(loaded_root, root_path);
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
async fn selection_validates_ownership_and_updates_snapshot() {
    let store = SqliteStore::open_in_memory().unwrap();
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
    let catalog_writer = devices
        .issue_token(
            "fixture",
            &[TokenScope::Write, TokenScope::ProvidersRead],
            Duration::from_secs(60),
        )
        .unwrap();
    let mut state = ServerState::with_storage(store.clone());
    state.devices = Some(devices);
    let mut runtime = BuiltinRuntime::new();
    test_catalog(&mut runtime, &mut state).await;
    let creator = runtime
        .mount_service::<_, crate::sessions::SessionCreateService>(
            crate::sessions::SessionCreatePlugin,
            Arc::new(store),
        )
        .await
        .unwrap();
    state.bind_session_creator(creator);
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

    let (status, json) = request(
        &app,
        Method::POST,
        "/api/v1/sessions",
        token,
        Some(json!({"session_id": "s"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{json}");
    assert!(json.get("model_selection").is_none());

    for (token, session, can_read) in [
        (write_only.expose_secret(), "write-only", false),
        (catalog_writer.expose_secret(), "catalog-writer", true),
    ] {
        let (status, receipt) = request(
            &app,
            Method::POST,
            "/api/v1/sessions",
            token,
            Some(json!({"session_id": session})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{receipt}");
        if can_read {
            assert_eq!(receipt["model_selection"]["provider_id"], "deepseek");
        } else {
            assert!(receipt.get("model_selection").is_none());
        }
    }
    let (status, saved) = request(
        &app,
        Method::GET,
        "/api/v1/sessions/write-only",
        token,
        None,
    )
    .await;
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

    let (status, json) = request(&app, Method::GET, "/api/v1/sessions/s", token, None).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(
        json["model_selection"],
        json!({"provider_id": "zhipu", "model_id": "model"})
    );

    let sequence = json["last_sequence"].clone();
    runtime
        .unmount(&<ModelSelector as cordis_rs::Service>::NAME.into())
        .await
        .unwrap();
    let (status, snapshot) = request(&app, Method::GET, "/api/v1/sessions/s", token, None).await;
    assert_eq!(status, StatusCode::OK, "{snapshot}");
    assert_eq!(snapshot["session_id"], "s");
    assert_eq!(snapshot["last_sequence"], sequence);
    assert!(snapshot.get("model_selection").is_none());
}
