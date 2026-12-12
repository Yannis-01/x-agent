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
async fn global_config_preserves_mcp_transport_when_reading_and_switching_models() {
    use crate::global_config_http::PATH;
    use codeagent_plugin_configuration_and_feature_flags::{
        SettingsPlugin, settings::SettingsPaths,
    };
    use configuration_and_feature_flags_contracts::{
        services::{ConfigSchemaRegistry, SettingsProvider},
        settings::{FieldSpec, Registration, WritableSource},
    };

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let user_dir = home.join("custom-config");
    std::fs::create_dir(&user_dir).unwrap();
    let settings_path = user_dir.join("settings.json");
    let settings = json!({
        "permissions": {"defaultMode": "bypass"},
        "allowedMcpServers": [{"serverName": "local"}, "example"],
        "deniedMcpServers": [{"serverUrl": "https://example.test/*"}, {"serverName": "test"}],
        "strictKnownMarketplaces": [
            {"source": "directory", "path": "/opt/approved"},
            {"source": "pathPattern", "pathPattern": "^/team/"}
        ],
        "blockedMarketplaces": [{"source": "directory", "path": "/opt/blocked"}, "*/legacy"]
    });
    std::fs::write(&settings_path, settings.to_string()).unwrap();
    let global_path = home.join(".cac.json");
    let stored = json!({
        "mcpServers": {
            "local": {
                "type": "stdio", "command": "example", "args": ["-I", "a", "-I", "b"],
                "env": {"PORT": 8080, "DEBUG": true, "MODE": "01", "OLD": null},
                "enabled": false, "timeout": 5000, "tools": [{"name":"custom","enabled":false}]
            },
            "remote": {
                "type": "http", "url": "https://example.test/mcp", "oauth": {},
                "headers": {"X-Trace": false, "X-Version": 2}
            }
        },
        "theme": null,
        "projects": {"workspace": {"enabled": true, "items": [null, 1, 1]}}
    });
    std::fs::write(&global_path, stored.to_string()).unwrap();
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, SettingsProvider>(
            SettingsPlugin,
            Some(SettingsPaths {
                user_dir,
                home_dir: home,
                additional_dir: None,
            }),
        )
        .await
        .unwrap();
    runtime
        .context()
        .get::<ConfigSchemaRegistry>()
        .unwrap()
        .call(|registry, _| {
            registry.register_fields(Registration::new(
                "mcp",
                [
                    FieldSpec::object("mcpServers")
                        .open()
                        .in_cac_json()
                        .only_in([WritableSource::User]),
                    FieldSpec::array("allowedMcpServers"),
                    FieldSpec::array("deniedMcpServers"),
                ],
            ))?;
            registry.register_fields(Registration::new(
                "plugin_management",
                [
                    FieldSpec::array("strictKnownMarketplaces").only_in([WritableSource::User]),
                    FieldSpec::array("blockedMarketplaces").only_in([WritableSource::User]),
                ],
            ))?;
            registry.register_fields(Registration::new(
                "permission",
                [FieldSpec::object("permissions").open()],
            ))
        })
        .unwrap()
        .unwrap();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.auth_token = Some("launcher".into());
    state.global_settings = Some(runtime.context().get().unwrap());
    test_catalog(&mut runtime, &mut state, true).await;
    let app = router(state);

    let preference = "deepseek/vendor/alternate";
    for (method, body) in [
        (Method::GET, None),
        (Method::PATCH, Some(json!({"model": preference}))),
    ] {
        let writing = body.is_some();
        let (status, config) = request(&app, method, PATH, "launcher", body).await;
        assert_eq!(status, StatusCode::OK, "{config}");
        assert_eq!(
            config["mcpServers"],
            json!({
                "local": {
                    "type": "stdio", "command": "example", "args": ["-I", "a", "-I", "b"],
                    "env": {"PORT": "8080", "DEBUG": "true", "MODE": "01"}
                },
                "remote": {
                    "type": "http", "url": "https://example.test/mcp",
                    "headers": {"X-Trace": "false", "X-Version": "2"}
                }
            })
        );
        assert_eq!(config["permissions"]["defaultMode"], "bypassPermissions");
        for key in ["allowedMcpServers", "blockedMarketplaces"] {
            assert!(config.get(key).is_none(), "{key} must not be truncated");
        }
        for key in ["deniedMcpServers", "strictKnownMarketplaces"] {
            assert_eq!(config[key], settings[key], "{key}");
        }
        assert!(config.get("theme").is_none());
        assert_eq!(config["projects"], stored["projects"]);
        if writing {
            assert_eq!(config["model"], preference);
        }
    }
    assert_eq!(
        std::fs::read_to_string(global_path).unwrap(),
        stored.to_string()
    );
    assert_eq!(
        std::fs::read_to_string(settings_path).unwrap(),
        settings.to_string()
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn desktop_catalog_and_global_config_project_the_effective_default() {
    use crate::global_config_http::PATH as GLOBAL_CONFIG;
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
    state.global_settings = Some(runtime.context().get().unwrap());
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

    for endpoint in [path.as_str(), GLOBAL_CONFIG] {
        assert_eq!(
            request(&app, Method::GET, endpoint, "wrong", None).await.0,
            StatusCode::UNAUTHORIZED,
        );
    }
    for (endpoint, status) in [
        (path.as_str(), StatusCode::NOT_FOUND),
        (GLOBAL_CONFIG, StatusCode::FORBIDDEN),
    ] {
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
    let (status, config) = request(&app, Method::GET, GLOBAL_CONFIG, "launcher", None).await;
    assert_eq!(status, StatusCode::OK, "{config}");
    assert!(config.get("model").is_none());
    assert!(!config.to_string().contains("fixture-secret"));
    for token in [
        device_token.expose_secret(),
        resident_read_only.expose_secret(),
    ] {
        let (status, _) = request(
            &app,
            Method::PATCH,
            GLOBAL_CONFIG,
            token,
            Some(json!({"model": ""})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    assert_eq!(
        request(
            &app,
            Method::GET,
            crate::model_probe::MODELS_PATH,
            resident_token,
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN,
    );
    for (method, endpoint, body) in [
        (Method::GET, path.as_str(), Body::empty()),
        (Method::GET, GLOBAL_CONFIG, Body::empty()),
        (Method::PATCH, GLOBAL_CONFIG, Body::from(r#"{"model":""}"#)),
    ] {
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
        ("deepseek/vendor/alternate", "vendor/alternate"),
        ("", "model"),
    ] {
        let (status, config) = request(
            &app,
            Method::PATCH,
            GLOBAL_CONFIG,
            resident_token,
            Some(json!({"model": preference})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{config}");
        let (status, current) =
            request(&app, Method::GET, GLOBAL_CONFIG, resident_token, None).await;
        assert_eq!(status, StatusCode::OK, "{current}");
        assert!(config.get("provider").is_none());
        if preference.is_empty() {
            assert!(config.get("model").is_none());
            assert!(current.get("provider").is_none());
            assert!(current.get("model").is_none());
        } else {
            assert_eq!(config["model"], preference);
            assert_eq!(current["provider"], "deepseek");
            assert_eq!(current["model"], expected);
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
    for invalid in [json!({"theme": "dark"}), json!({"model": "deepseek/"})] {
        assert_eq!(
            request(
                &app,
                Method::PATCH,
                GLOBAL_CONFIG,
                resident_token,
                Some(invalid)
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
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
