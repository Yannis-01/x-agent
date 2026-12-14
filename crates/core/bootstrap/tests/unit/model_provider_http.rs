use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    routing::get,
};
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths},
};
use codeagent_plugin_model_custom::{CustomModelPlugin, CustomModelPluginConfig, CustomModels};
use codeagent_plugin_session_management::storage::SqliteStore;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use cordis_rs::Service;
use core_contracts::{ModelRef, PluginId};
use model_access_contracts::services::LlmRuntime;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io, path::Path as FsPath, sync::Arc};
use tower::ServiceExt;

const TOKEN: &str = "provider-test-launcher";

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
                .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

async fn mount_settings(
    runtime: &mut BuiltinRuntime,
    home: &FsPath,
    startup: Option<&[u8]>,
) -> (Arc<ProviderManagement>, Arc<SettingsEngine>) {
    let user_dir = home.join("user");
    if let Some(bytes) = startup {
        fs::create_dir_all(&user_dir).unwrap();
        fs::write(user_dir.join("settings.json"), bytes).unwrap();
    }
    let fiber = runtime
        .mount_handle(
            PluginId::from(SettingsProvider::NAME),
            SettingsPlugin,
            Some(SettingsPaths {
                user_dir,
                home_dir: home.to_owned(),
                additional_dir: None,
            }),
        )
        .await
        .unwrap();
    let engine = fiber
        .effective_config()
        .unwrap()
        .get::<Arc<SettingsEngine>>()
        .unwrap();
    let settings = runtime.context().get::<ModelProviderSettings>().unwrap();
    let document = settings
        .call(|service, _| service.user_snapshot())
        .unwrap()
        .unwrap()
        .unwrap_or_default();
    let management = ProviderManagement::new(settings, document).unwrap();
    (Arc::new(management), Arc::clone(engine.as_ref()))
}

#[tokio::test]
async fn project_defaults_follow_only_published_local_settings() {
    use codeagent_plugin_model_custom::ProjectModelSnapshots;
    use core_contracts::ModelAdapter;

    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("repo");
    fs::create_dir_all(root.join(".cac")).unwrap();
    fs::write(
        root.join(".cac/settings.json"),
        r#"{"provider":"ignored","model":"shared"}"#,
    )
    .unwrap();
    let local = root.join(".cac/settings.local.json");
    let mut runtime = BuiltinRuntime::new();
    let (management, _engine) = mount_settings(&mut runtime, home.path(), None).await;
    let catalog = runtime
        .mount_service::<_, LlmRuntime>(
            codeagent_plugin_cac_llm::CacLlmPlugin,
            ModelRef {
                provider_id: None,
                model_id: String::new(),
            },
        )
        .await
        .unwrap();
    let custom = runtime
        .mount_service::<_, CustomModels>(
            CustomModelPlugin,
            CustomModelPluginConfig::from_registrations(Vec::new()),
        )
        .await
        .unwrap();
    let connections = crate::service::SETTINGS_MODEL_CONNECTIONS;
    custom.bind_project_snapshots(Arc::new(ProjectModelSnapshots::new(
        None,
        connections.connect,
        connections.decrypt,
        connections.profile_available,
    )));
    let scope = ModelRouteScope::new("local-user", Some("project".into()));
    let load = || {
        custom.load_project_settings(
            &catalog,
            &management.published_settings(),
            &scope,
            root.to_str().unwrap(),
            |path| {
                ProjectModelSettings::resolve(path)
                    .and_then(|file| management.project_document(Some(&file)))
                    .map_err(io::Error::other)
            },
        )
    };
    load().unwrap();
    assert_eq!(custom.project_default(&scope).unwrap(), None);
    fs::write(
        &local,
        "\u{feff}// project\n{\"provider\":\"existing\",\"model\":\"chosen\",\"other\":true}",
    )
    .unwrap();
    load().unwrap();
    let selected = ModelRef {
        provider_id: Some("existing".into()),
        model_id: "chosen".into(),
    };
    assert_eq!(
        custom.project_default(&scope).unwrap(),
        Some(selected.clone())
    );
    for sibling in [
        ModelRouteScope::new("local-user", Some("sibling".into())),
        ModelRouteScope::new("another-user", Some("project".into())),
    ] {
        assert_eq!(custom.project_default(&sibling).unwrap(), None);
    }
    // The route carries a scope digest. A matching project adapter must still
    // accept call defaults, while a superseded route must be rejected.
    use model_providers_contracts::model_defaults::ModelCallDefaultsReader;
    let publish = |url: &str| {
        fs::write(
            &local,
            json!({
                "provider":"existing","model":"chosen",
                "enterprise":{"providers":{"existing":{
                    "protocol":"openai","apiKey":"fixture","apiBaseUrl":url,"mainModel":"chosen"
                }}}
            })
            .to_string(),
        )
        .unwrap();
        load().unwrap();
        catalog.resolve_for(&scope, &selected).unwrap().identity()
    };
    let old = publish("https://first.test/v1");
    custom.get(&selected, Some(&scope), &old).await.unwrap();
    let new = publish("https://second.test/v1");
    assert!(custom.get(&selected, Some(&scope), &old).await.is_err());
    custom.get(&selected, Some(&scope), &new).await.unwrap();
    fs::write(&local, r#"{"model":false}"#).unwrap();
    assert!(load().is_err());
    assert_eq!(custom.project_default(&scope).unwrap(), Some(selected));
    fs::remove_file(local).unwrap();
    load().unwrap();
    assert_eq!(custom.project_default(&scope).unwrap(), None);
}

#[tokio::test]
async fn catalog_includes_unavailable_settings_rows_without_defaults_or_legacy_entries() {
    use codeagent_plugin_cac_llm::{CatalogConfig, CatalogPlugin, ProviderRegistration};
    use codeagent_plugin_model_custom::CustomSettings;
    use codeagent_plugin_model_providers::LoopbackModelProvider;

    let directory = tempfile::tempdir().unwrap();
    let startup = br#"{
        "providers":{"legacy":{"models":{"legacy-model":{}}}},
        "enterprise":{"providers":{
            "ready":{"mainModel":"stale"},
            "disabled":{"mainModel":"user-disabled","disabled":true},
            "no-codec":{"mainModel":"unknown-model","protocol":"unregistered-fixture"},
            "no-endpoint":{"mainModel":"test"},
            "no-key":{"mainModel":"test","apiBaseUrl":"https://provider.example/v1"},
            "no-model":{"smallModel":"unused","apiBaseUrl":"https://provider.example/v1"}
        }}
    }"#;
    let project = br#"{
        "providers":{"no-endpoint":{"models":{"hidden-project-model":{}}}},
        "enterprise":{"providers":{
            "disabled":{"mainModel":"project-disabled","disabled":true}
        }}
    }"#;
    let mut runtime = BuiltinRuntime::new();
    let (management, _) = mount_settings(&mut runtime, directory.path(), Some(startup)).await;
    let scope = ModelRouteScope::new("local-user", Some("project".into()));
    management
        .publish_project(&scope, Some(project), || Ok(()))
        .unwrap();
    assert!(
        management
            .publish_project(&scope, None, || Err(io::Error::other("fixture rollback")))
            .is_err()
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(None, "no-codec"),
        "PROTOCOL_PROFILE_UNREGISTERED"
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(None, "no-model"),
        "provider_missing_model"
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(None, "no-key"),
        "provider_missing_credential"
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(Some(&scope), "disabled"),
        "provider_disabled"
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(Some(&scope), "no-endpoint"),
        "provider_not_found"
    );

    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace(
            "project",
            "local-user",
            directory.path().to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.auth_token = Some(TOKEN.into());
    let provider = LoopbackModelProvider::new(
        ([127, 0, 0, 1], 8081).into(),
        "ready-model",
        Some("fixture-secret"),
    )
    .unwrap();
    let catalog = runtime
        .mount_service::<_, LlmRuntime>(
            CatalogPlugin::default(),
            CatalogConfig {
                default: ModelRef {
                    provider_id: Some("ready".into()),
                    model_id: "ready-model".into(),
                },
                providers: vec![ProviderRegistration {
                    id: "ready".into(),
                    name: "Ready".into(),
                    models: [("ready-model".into(), provider)].into(),
                }],
            },
        )
        .await
        .unwrap();
    state.bind_model_catalog(catalog);
    state.model_provider_management = Some(management);
    let (_, registrations) = CustomSettings::parse(
        Some(
            br#"{"enterprise":{"providers":{"custom-ready":{
            "apiBaseUrl":"https://provider.example/v1","apiKey":"fixture-secret",
            "mainModel":"custom-model"
        }}}}"#,
        ),
        None,
    )
    .unwrap()
    .prepare_models_with_request_options(
        |_, url, key, _| Ok(Arc::new(HttpsModelGateway::new(url, key)?)),
        |_| unreachable!("this fixture uses a plain credential"),
        false,
        false,
        |_| true,
    )
    .unwrap()
    .unwrap();
    runtime
        .mount_service::<_, CustomModels>(
            CustomModelPlugin,
            CustomModelPluginConfig::from_registrations(registrations),
        )
        .await
        .unwrap();
    state.bind_lifecycle_context(runtime.context());
    let app = Router::new()
        .route(
            crate::model_http::MODELS_PATH,
            get(crate::model_http::get_catalog),
        )
        .route(
            crate::model_http::CATALOG_PATH,
            get(crate::model_http::get_catalog),
        )
        .with_state(state);

    let (status, user) = request(
        &app,
        Method::GET,
        crate::model_http::CATALOG_PATH,
        TOKEN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        user["default"],
        json!({"ready":"ready-model", "custom-ready":"custom-model"})
    );
    for provider in user["providers"].as_array().unwrap() {
        let source = if provider["id"] == "ready" {
            "codeagent"
        } else {
            "custom"
        };
        assert_eq!(provider["source"], source, "{}", provider["id"]);
    }
    let rows = |catalog: &Value| -> BTreeMap<String, Value> {
        catalog["providers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|provider| {
                (
                    provider["id"].as_str().unwrap().to_owned(),
                    provider["models"].clone(),
                )
            })
            .collect()
    };
    let providers = rows(&user);
    assert_eq!(providers["ready"], json!({"ready-model":{}}));
    assert_eq!(
        providers["disabled"],
        json!({"user-disabled":{"disabled":true,"disabled_reason":"provider_disabled"}})
    );
    assert_eq!(
        providers["no-codec"]["unknown-model"]["disabled_reason"],
        "PROTOCOL_PROFILE_UNREGISTERED"
    );
    assert_eq!(
        providers["no-endpoint"]["test"]["disabled_reason"],
        "provider_missing_address"
    );
    assert_eq!(
        providers["no-key"]["test"]["disabled_reason"],
        "provider_missing_credential"
    );
    assert!(!providers.contains_key("legacy") && !providers.contains_key("no-model"));
    assert!(
        !user.to_string().contains("fixture-secret")
            && !user.to_string().contains("provider.example")
    );

    let (status, project) = request(
        &app,
        Method::GET,
        "/api/v1/models?workspace=project",
        TOKEN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(project["default"], user["default"]);
    let providers = rows(&project);
    assert_eq!(
        providers["disabled"],
        json!({"project-disabled":{"disabled":true,"disabled_reason":"provider_disabled"}})
    );
    assert!(!providers.contains_key("no-endpoint"));

    drop(app);
    runtime.shutdown().await.unwrap();
}

#[test]
fn standalone_catalog_falls_back_for_an_unregistered_directory() {
    let store = SqliteStore::open_in_memory().unwrap();
    let state = ServerState::with_storage(store.clone());
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path().to_str().unwrap();
    let resolve = |workspace| {
        crate::model_scope::authorize_model_catalog_scope(&state, None, workspace, Some(directory))
    };
    assert!(resolve(None).unwrap().is_none());
    assert!(matches!(
        crate::model_scope::launcher_catalog_scope(&state, directory),
        Ok(crate::model_scope::CatalogScopeResolution::Resolved(None))
    ));
    assert!(matches!(
        resolve(Some("missing")),
        Err(crate::model_scope::ModelScopeError::WorkspaceNotFound)
    ));

    for (id, owner) in [("one", "owner-one"), ("two", "owner-two")] {
        store
            .create_workspace(id, owner, directory, "policy", "now")
            .unwrap();
    }
    assert!(matches!(
        resolve(None),
        Err(crate::model_scope::ModelScopeError::WorkspaceNotFound)
    ));
}
