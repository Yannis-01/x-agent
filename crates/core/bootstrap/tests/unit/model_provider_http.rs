use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use codeagent_plugin_cac_llm::CacLlmPlugin;
use codeagent_plugin_model_custom::{CustomModelPlugin, CustomModelPluginConfig, CustomModels};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::ModelRef;
use model_access_contracts::services::LlmRuntime;
use serde_json::Value;
use std::sync::Arc;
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

#[tokio::test]
async fn provider_files_publish_edits_and_project_override_leaves_user_file_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let user = directory.path().join("user");
    let settings_file = user.join("settings.json");
    let workspace = directory.path().join("workspace");
    std::fs::create_dir_all(workspace.join(".cac")).unwrap();
    std::fs::write(
        workspace.join(".cac/settings.local.json"),
        br#"{"enterprise":{"providers":{"lab":{"protocol":"openai-responses"}}}}"#,
    )
    .unwrap();

    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace(
            "workspace",
            "local-user",
            workspace.to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    store
        .create_workspace(
            "foreign",
            "outside-owner",
            workspace.to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    let devices =
        codeagent_plugin_identity_and_credentials::create_credentials(store.clone()).unwrap();
    devices
        .register_device("test-device", "local-user", "keychain:fixture")
        .unwrap();
    let read_only = devices
        .issue_token(
            "test-device",
            &[TokenScope::ProvidersRead],
            Duration::from_secs(60),
        )
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.auth_token = Some(TOKEN.into());
    state.devices = Some(devices);
    let mut runtime = BuiltinRuntime::new();
    let catalog = runtime
        .mount_service::<_, LlmRuntime>(
            CacLlmPlugin,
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
    state.bind_model_catalog(catalog.clone());
    state.active_custom_models = Some(custom);
    state.model_provider_management = Some(Arc::new(ProviderManagement::new(&user, None).unwrap()));
    let app = routes()
        .route(
            crate::model_http::CATALOG_PATH,
            get(crate::model_http::get_v2_catalog),
        )
        .with_state(state);

    let (status, denied) = request(&app, Method::GET, PROVIDERS, "unknown", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(denied["ok"], false);
    let (status, providers) = request(&app, Method::GET, PROVIDERS, TOKEN, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(providers, json!([]));
    assert!(!settings_file.exists());

    let candidate =
        json!({"provider_id":"lab","apiBaseUrl":"https://provider.example/v1","protocol":"openai"});
    let (status, denied) = request(
        &app,
        Method::POST,
        PROVIDERS,
        read_only.expose_secret(),
        Some(candidate.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(denied["code"], "provider_scope_required");
    let (status, _) = request(
        &app,
        Method::GET,
        "/api/v1/model-providers?workspace=foreign",
        read_only.expose_secret(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!settings_file.exists());

    let (status, added) = request(&app, Method::POST, PROVIDERS, TOKEN, Some(candidate)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(added["ok"], true);
    let (status, saved) = request(
        &app,
        Method::PUT,
        "/api/v1/model-providers/lab/model",
        TOKEN,
        Some(json!({"model":"org/model"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["ok"], true);
    let before = std::fs::read(&settings_file).unwrap();
    let (status, refused) = request(
        &app,
        Method::DELETE,
        "/api/v1/model-providers/lab?workspace=workspace",
        TOKEN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(refused["code"], "provider_project_override");
    assert_eq!(std::fs::read(&settings_file).unwrap(), before);
    let (_, providers) = request(
        &app,
        Method::GET,
        "/api/v1/model-providers?workspace=workspace",
        TOKEN,
        None,
    )
    .await;
    assert_eq!(providers[0]["source"], "project");
    assert_eq!(providers[0]["main_model"], Value::Null);

    let model_row = "/api/v1/model-providers/lab/models/org%2Fmodel";
    let (status, row) = request(
        &app,
        Method::PATCH,
        model_row,
        TOKEN,
        Some(json!({"contextWindow":4096,"maxOutputTokens":128})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(row["ok"], true);
    let settings: Value = serde_json::from_slice(&std::fs::read(&settings_file).unwrap()).unwrap();
    assert_eq!(
        settings["enterprise"]["providers"]["lab"]["modelCapabilities"]["org/model"],
        json!({"contextWindow":4096,"maxOutputTokens":128})
    );
    let (_, row) = request(&app, Method::DELETE, model_row, TOKEN, None).await;
    assert_eq!(row["ok"], true);

    #[cfg(windows)]
    {
        let key = "provider-test-fixture-key";
        let (status, protected) = request(
            &app,
            Method::PUT,
            "/api/v1/model-providers/lab/credential",
            TOKEN,
            Some(json!({"credential_ref":key})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(protected["ok"], true);
        let persisted = std::fs::read_to_string(&settings_file).unwrap();
        assert!(persisted.contains("encryptedApiKey") && !persisted.contains(key));
        assert_eq!(catalog.effective_default().unwrap().model_id, "org/model");
        let (_, providers) = request(&app, Method::GET, PROVIDERS, TOKEN, None).await;
        assert_eq!(providers[0]["credential_configured"], true);
        assert!(!providers.to_string().contains("dpapi:"));

        let (status, masked) = request(
            &app,
            Method::PUT,
            "/api/v1/model-providers/lab/credential",
            TOKEN,
            Some(json!({"credential_ref":"******"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(masked["ok"], true);
        assert_eq!(std::fs::read_to_string(&settings_file).unwrap(), persisted);
        let rotation = "provider-test-rotated-fixture-key";
        let (status, rotated) = request(
            &app,
            Method::PUT,
            "/api/v1/model-providers/lab/credential",
            TOKEN,
            Some(json!({"credential_ref":rotation})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rotated["ok"], true);
        let rotated = std::fs::read_to_string(&settings_file).unwrap();
        assert_ne!(rotated, persisted);
        assert!(!rotated.contains(rotation));
        let written: Value = serde_json::from_str(&rotated).unwrap();
        let ciphertext = written["enterprise"]["providers"]["lab"]["encryptedApiKey"]
            .as_str()
            .unwrap();
        assert_eq!(
            settings_model_credentials::decrypt(ciphertext)
                .unwrap()
                .as_str(),
            rotation
        );
    }

    let (_, disabled) = request(
        &app,
        Method::PATCH,
        "/api/v1/model-providers/lab",
        TOKEN,
        Some(json!({"disabled":true})),
    )
    .await;
    assert_eq!(disabled["ok"], true);
    assert!(catalog.effective_default().is_none());
    let (_, cleared) = request(
        &app,
        Method::DELETE,
        "/api/v1/model-providers/lab/credential",
        TOKEN,
        None,
    )
    .await;
    assert_eq!(cleared["ok"], true);
    let (_, cleared) = request(
        &app,
        Method::DELETE,
        "/api/v1/model-providers/lab/model",
        TOKEN,
        None,
    )
    .await;
    assert_eq!(cleared["ok"], true);
    let (_, providers) = request(&app, Method::GET, PROVIDERS, TOKEN, None).await;
    assert_eq!(providers[0]["credential_configured"], false);
    assert_eq!(providers[0]["main_model"], Value::Null);
    let (_, removed) = request(
        &app,
        Method::DELETE,
        "/api/v1/model-providers/lab",
        TOKEN,
        None,
    )
    .await;
    assert_eq!(removed["ok"], true);
    let (_, providers) = request(&app, Method::GET, PROVIDERS, TOKEN, None).await;
    assert_eq!(providers, json!([]));
    verify_v2_configuration(&app, read_only.expose_secret()).await;
}

async fn verify_v2_configuration(app: &Router, read_only: &str) {
    let id = "v2-fixture";
    let add = json!({"providerID":id,"options":{"baseURL":"https://provider.example/v1"}});
    let operate = |method, path, body| request(app, method, path, TOKEN, Some(body));
    let list = || {
        request(
            app,
            Method::GET,
            crate::model_http::CATALOG_PATH,
            TOKEN,
            None,
        )
    };
    let (status, _) = request(
        app,
        Method::POST,
        "/api/v2/provider/add",
        read_only,
        Some(add.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = operate(
        Method::POST,
        "/api/v2/provider/add",
        json!({"providerID":id,"env":["FIXTURE_KEY"],"api":"https://provider.example/v1"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, added) = operate(Method::POST, "/api/v2/provider/add", add.clone()).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["success"], true);
    assert_eq!(
        operate(Method::POST, "/api/v2/provider/add", add).await.0,
        StatusCode::CONFLICT
    );
    let (status, initial) = list().await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    let row = &initial["providers"][0];
    assert_eq!(row["id"], id);
    assert_eq!(row["source"], "custom");
    assert_eq!(row["options"]["baseURL"], "https://provider.example/v1");
    assert_eq!(row["models"], json!({}));
    assert!(row.get("key").is_none());

    let (status, result) = request(
        app,
        Method::POST,
        "/api/v2/provider/auth/get",
        read_only,
        Some(json!({"providerID":id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result, json!({"providerID":id,"authenticated":false}));
    let (status, result) = operate(
        Method::PATCH,
        "/api/v2/provider/edit",
        json!({"providerID":id,"name":"Lab","options":{"baseURL":"https://edited.example/v1"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, catalog) = list().await;
    assert_eq!(catalog["providers"][0]["name"], "Lab");
    assert_eq!(
        catalog["providers"][0]["options"]["baseURL"],
        "https://edited.example/v1"
    );

    let (status, model) = operate(
        Method::POST,
        "/api/v2/provider/model/add",
        json!({"providerID":id,"modelID":"org/first","name":"First","context":4096}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{model}");
    let (_, updated) = list().await;
    assert_eq!(
        updated["providers"][0]["models"]["org/first"]["name"],
        "First"
    );
    assert_eq!(updated["providers"][0]["status"], "missing_auth");

    let (status, _) = operate(
        Method::PATCH,
        "/api/v2/provider/model/edit",
        json!({"providerID":id,"modelID":"org/unknown","name":"Missing"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = operate(
        Method::PATCH,
        "/api/v2/provider/model/edit",
        json!({"providerID":id,"modelID":"org/first","output":8192}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, edited) = operate(
        Method::PATCH,
        "/api/v2/provider/model/edit",
        json!({"providerID":id,"modelID":"org/first","name":"Renamed"}),
    )
    .await;
    assert_eq!(edited["success"], true);
    let (_, disabled) = operate(
        Method::POST,
        "/api/v2/provider/disable",
        json!({"providerID":id}),
    )
    .await;
    assert_eq!(disabled["success"], true);
    let (_, stopped) = list().await;
    assert_eq!(stopped["providers"][0]["status"], "disabled");
    assert_eq!(
        stopped["providers"][0]["models"]["org/first"]["name"],
        "Renamed"
    );
    #[cfg(windows)]
    {
        let key = "v2-fixture-not-for-output";
        let (status, stored) = operate(
            Method::POST,
            "/api/v2/provider/auth/set",
            json!({"providerID":id,"auth":{"type":"api","key":key}}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{stored}");
        assert!(!list().await.1.to_string().contains(key));
        let (_, auth) = operate(
            Method::POST,
            "/api/v2/provider/auth/get",
            json!({"providerID":id}),
        )
        .await;
        assert_eq!(auth, json!({"providerID":id,"authenticated":true}));
        let (status, removed) = operate(
            Method::POST,
            "/api/v2/provider/auth/remove",
            json!({"providerID":id}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{removed}");
        let (_, auth) = operate(
            Method::POST,
            "/api/v2/provider/auth/get",
            json!({"providerID":id}),
        )
        .await;
        assert_eq!(auth, json!({"providerID":id,"authenticated":false}));
    }

    let (_, enabled) = operate(
        Method::POST,
        "/api/v2/provider/enable",
        json!({"providerID":id}),
    )
    .await;
    assert_eq!(enabled["success"], true);
    let (_, removed) = operate(
        Method::DELETE,
        "/api/v2/provider/model/delete",
        json!({"providerID":id,"modelID":"org/first"}),
    )
    .await;
    assert_eq!(removed["success"], true);
    assert_eq!(list().await.1["providers"][0]["models"], json!({}));
    let (_, removed) = operate(
        Method::DELETE,
        "/api/v2/provider/delete",
        json!({"providerID":id}),
    )
    .await;
    assert_eq!(removed["success"], true);
    assert_eq!(list().await.1["providers"], json!([]));
}

#[tokio::test]
async fn catalog_includes_unavailable_settings_rows_without_defaults_or_legacy_entries() {
    use codeagent_plugin_cac_llm::{
        CatalogConfig, CatalogPlugin, LlmRuntimePlugin, ProviderRegistration,
    };
    use codeagent_plugin_model_custom::CustomSettings;
    use codeagent_plugin_model_providers::LoopbackModelProvider;
    use core_runtime_services::llm::LlmRuntimeService;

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
    let management = Arc::new(ProviderManagement::new(directory.path(), Some(startup)).unwrap());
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
    let mut runtime = BuiltinRuntime::new();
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
    state.active_custom_models = Some(
        runtime
            .mount_service::<_, CustomModels>(
                CustomModelPlugin,
                CustomModelPluginConfig::from_registrations(registrations),
            )
            .await
            .unwrap(),
    );
    let inference = runtime
        .mount_service::<_, LlmRuntimeService>(LlmRuntimePlugin, ())
        .await
        .unwrap();
    state.bind_llm_runtime_service(inference);
    let app = Router::new()
        .route(
            crate::model_probe::MODELS_PATH,
            get(crate::model_http::get_catalog),
        )
        .route(
            crate::model_http::CATALOG_PATH,
            get(crate::model_http::get_catalog),
        )
        .route(
            crate::model_probe::PROBE_PATH,
            axum::routing::post(crate::model_probe::test_provider),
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

    for (id, reason) in [
        ("no-codec", "PROTOCOL_PROFILE_UNREGISTERED"),
        ("disabled", "provider_disabled"),
        ("no-model", "provider_missing_model"),
    ] {
        let (status, reply) = request(
            &app,
            Method::POST,
            &format!("/api/v1/model-providers/{id}/test"),
            TOKEN,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["reason"], format!("Test failed: {reason}"));
    }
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
