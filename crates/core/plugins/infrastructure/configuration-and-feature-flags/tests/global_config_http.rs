//! 通过真实插件路由验证 v1 和 v2 全局配置的身份边界、配置投影和模型偏好。

#[path = "support/global_config_events.rs"]
mod global_config_events;

use agent_runtime_contracts::TurnAdmissionScope;
use axum::{Router, body::Body, extract::Request, http::StatusCode, response::Response};
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin, WorkspaceConfigResolver, WorkspaceConfigScopeError, settings::SettingsPaths,
};
use configuration_and_feature_flags_contracts::{
    services::ConfigSchemaRegistry,
    settings::{FieldSpec, Registration, WritableSource},
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{FiberState, Plugin, PluginRunContext, Runtime, ServiceVisibility};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use core_runtime_services::http_server::{
    HttpServerService, NativeResidentClient, RequestPrincipal,
};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use model_selection_contracts::services::ModelSelector;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const V1_PATH: &str = "/api/v1/global/config";
const PATH: &str = "/api/v2/global/config";

#[derive(Clone, Default)]
struct PreferenceBackend {
    preferences: Arc<Mutex<HashMap<Option<String>, ModelRef>>>,
    writers: Arc<Mutex<Vec<Option<String>>>>,
}

fn preference_owner(scope: TurnAdmissionScope<'_>) -> Option<String> {
    match scope {
        // Like the SQLite store, launcher and the local device share the same row.
        TurnAdmissionScope::Launcher | TurnAdmissionScope::Owner("local-user") => None,
        TurnAdmissionScope::Owner(owner) => Some(owner.to_string()),
    }
}

impl ModelSelectionBackend for PreferenceBackend {
    fn current(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn select_for_session(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
        _model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn restore_default(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn resolve_role(
        &self,
        _role: ModelRole,
        _session_id: Option<&str>,
        _scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn default_preference(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        Ok(self
            .preferences
            .lock()
            .unwrap()
            .get(&preference_owner(scope))
            .cloned())
    }

    fn set_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        if let Some(model) = model
            && (model.model_id.trim().is_empty() || model.model_id.ends_with('/'))
        {
            return Err(ModelSelectionError::ModelUnavailable);
        }
        let owner = preference_owner(scope);
        self.writers.lock().unwrap().push(owner.clone());
        let mut preferences = self.preferences.lock().unwrap();
        if let Some(model) = model {
            preferences.insert(owner, model.clone());
        } else {
            preferences.remove(&owner);
        }
        Ok(())
    }

    fn initial_model(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }

    fn initial_model_for(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        Err(ModelSelectionError::Unavailable)
    }
}

/// 提供一个记录默认偏好的模型选择服务。
struct ModelSelectionFixture;

impl Plugin for ModelSelectionFixture {
    type Config = Arc<ModelSelector>;
    type Input = Arc<ModelSelector>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.model-selection"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(input.clone()).map_err(std::io::Error::other)?;
        Ok(())
    }
}

async fn start_with_paths(
    home_dir: PathBuf,
    user_dir: PathBuf,
) -> (Runtime, Router, PreferenceBackend) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    start_plugins(runtime, SettingsPlugin, home_dir, user_dir).await
}

async fn start_plugins(
    runtime: Runtime,
    settings_plugin: SettingsPlugin,
    home_dir: PathBuf,
    user_dir: PathBuf,
) -> (Runtime, Router, PreferenceBackend) {
    let context = runtime.context();
    let http = context
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind(
                "127.0.0.1:0".parse().expect("loopback address"),
            )
            .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    let preference = PreferenceBackend::default();
    let writer = preference.clone();
    let selector = Arc::new(
        ModelSelector::new(preference.clone()).with_default_update(Box::new(
            move |scope, model| {
                let mut resolved = model.cloned();
                if let Some(model) = &mut resolved
                    && model.provider_id.is_none()
                {
                    model.provider_id = Some("resolved-provider".into());
                }
                writer.set_default(scope, resolved.as_ref())?;
                Ok(resolved)
            },
        )),
    );
    let model_services = context.clone();
    let settings = context
        .plugin(
            settings_plugin.with_model_lookup(move || model_services.get().ok()),
            Some(SettingsPaths {
                home_dir,
                user_dir,
                additional_dir: None,
            }),
        )
        .await
        .expect("settings plugin");
    settings.ready().await.expect("settings plugin ready");
    let registry = context.get::<ConfigSchemaRegistry>().unwrap();
    context
        .plugin(ModelSelectionFixture, selector)
        .await
        .expect("model selection fixture")
        .ready()
        .await
        .expect("model selector ready");
    // Publishing a late model selector must not retire the settings generation.
    registry
        .call(|_, _| ())
        .expect("settings registry remains active");
    assert_eq!(settings.state().state, FiberState::Active);
    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    (runtime, router, preference)
}

async fn start() -> (Runtime, Router, tempfile::TempDir, PreferenceBackend) {
    let directory = tempfile::tempdir().expect("temporary directory");
    let config_home = directory.path().join("config");
    std::fs::create_dir(&config_home).expect("create the config home");
    let (runtime, router, preference) =
        start_with_paths(directory.path().to_owned(), config_home).await;
    (runtime, router, directory, preference)
}

async fn request(
    router: &Router,
    path: &str,
    principal: Option<RequestPrincipal>,
    resident: bool,
    patch: Option<Value>,
) -> Response {
    let mut request = Request::builder()
        .method(if patch.is_some() { "PATCH" } else { "GET" })
        .uri(path)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(patch.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    if resident {
        request.extensions_mut().insert(NativeResidentClient);
    }
    router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers")
}

async fn get(router: &Router, principal: Option<RequestPrincipal>, resident: bool) -> Response {
    request(router, PATH, principal, resident, None).await
}

async fn patch(
    router: &Router,
    principal: Option<RequestPrincipal>,
    resident: bool,
    body: Value,
) -> (StatusCode, Value) {
    let response = request(router, PATH, principal, resident, Some(body)).await;
    (response.status(), body_json(response).await)
}

async fn body_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

#[tokio::test]
async fn disabled_user_source_rejects_global_settings_before_writing() {
    use codeagent_plugin_configuration_and_feature_flags::StartupSettings;
    use configuration_and_feature_flags_contracts::settings::ConfigSource;

    let directory = tempfile::tempdir().unwrap();
    let home = directory.path();
    let preferences = home.join(".cac.json");
    let original = r#"{"verbose":false}"#;
    std::fs::write(&preferences, original).unwrap();
    let settings = SettingsPlugin.with_startup_settings(StartupSettings {
        enabled_sources: Some(vec![ConfigSource::Project]),
        ..Default::default()
    });
    let (_runtime, router, _) = start_plugins(
        Runtime::new(tokio::runtime::Handle::current()),
        settings,
        home.to_owned(),
        home.join("config"),
    )
    .await;
    for path in [V1_PATH, PATH] {
        let response = request(
            &router,
            path,
            Some(RequestPrincipal::Launcher),
            false,
            Some(json!({"verbose":true})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            body_json(response).await["error"]["error_code"],
            "config.source_disabled"
        );
        assert_eq!(std::fs::read_to_string(&preferences).unwrap(), original);
    }
}

#[tokio::test]
async fn global_config_requires_a_launcher_or_resident_client() {
    let (_runtime, router, _directory, _preference) = start().await;

    let anonymous = get(&router, None, false).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        anonymous
            .headers()
            .get(axum::http::header::WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer")
    );
    assert_eq!(body_json(anonymous).await["error"]["code"], "unauthorized");

    let device = get(
        &router,
        Some(RequestPrincipal::Device {
            owner_id: "local-user".to_owned(),
        }),
        false,
    )
    .await;
    assert_eq!(device.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        body_json(device).await["error"]["error_code"],
        serde_json::json!("auth.scope_insufficient")
    );

    let resident = get(
        &router,
        Some(RequestPrincipal::Device {
            owner_id: "local-user".to_owned(),
        }),
        true,
    )
    .await;
    assert_eq!(resident.status(), StatusCode::OK);
    assert_eq!(
        resident
            .headers()
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );

    let launcher = get(&router, Some(RequestPrincipal::Launcher), false).await;
    assert_eq!(launcher.status(), StatusCode::OK);
    assert_eq!(
        launcher
            .headers()
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
}

#[tokio::test]
async fn resident_device_reads_the_effective_model_preference() {
    let (_runtime, router, _directory, preference) = start().await;
    preference.preferences.lock().unwrap().insert(
        None,
        ModelRef {
            provider_id: Some("deepseek".into()),
            model_id: "model".into(),
        },
    );

    let response = get(
        &router,
        Some(RequestPrincipal::Device {
            owner_id: "local-user".to_owned(),
        }),
        true,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let config = body_json(response).await;
    assert_eq!(config["provider"], "deepseek");
    assert_eq!(config["model"], "model");
}

#[tokio::test]
async fn global_config_round_trips_the_model_preference_through_the_route() {
    let (_runtime, router, _directory, _preference) = start().await;

    let (status, config) = patch(
        &router,
        Some(RequestPrincipal::Launcher),
        false,
        json!({"model": "deepseek/vendor/alternate"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{config}");
    assert_eq!(config["model"], "deepseek/vendor/alternate");
    assert!(config.get("provider").is_none());

    let response = get(&router, Some(RequestPrincipal::Launcher), false).await;
    assert_eq!(response.status(), StatusCode::OK);
    let current = body_json(response).await;
    assert_eq!(current["provider"], "deepseek");
    assert_eq!(current["model"], "vendor/alternate");

    let (status, config) = patch(
        &router,
        Some(RequestPrincipal::Launcher),
        false,
        json!({"model": ""}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{config}");
    assert!(config.get("model").is_none());
    let response = get(&router, Some(RequestPrincipal::Launcher), false).await;
    assert_eq!(response.status(), StatusCode::OK);
    let current = body_json(response).await;
    assert!(current.get("provider").is_none());
    assert!(current.get("model").is_none());
}

#[tokio::test]
async fn global_config_writes_require_a_launcher_or_native_resident() {
    let (_runtime, router, _directory, _preference) = start().await;

    for path in [V1_PATH, PATH] {
        for body in [json!({"model": ""}), json!({"verbose": true})] {
            let anonymous = request(&router, path, None, false, Some(body.clone())).await;
            assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
            let device = RequestPrincipal::Device {
                owner_id: "local-user".into(),
            };
            let denied = request(&router, path, Some(device), false, Some(body)).await;
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            assert_eq!(
                body_json(denied).await["error"]["error_code"],
                "auth.scope_insufficient"
            );
        }
    }
}

#[tokio::test]
async fn both_versions_write_registered_settings_and_preserve_model_preference() {
    let (runtime, router, directory, preference) = start().await;
    runtime
        .context()
        .get::<ConfigSchemaRegistry>()
        .unwrap()
        .call(|registry, _| {
            registry.register_fields(Registration::new(
                "test.language",
                [FieldSpec::string("language")],
            ))
        })
        .unwrap()
        .unwrap();
    preference.preferences.lock().unwrap().insert(
        None,
        ModelRef {
            provider_id: Some("provider".into()),
            model_id: "vendor/model".into(),
        },
    );

    for (path, other, language, theme) in [
        (V1_PATH, PATH, "zh-CN", "dark"),
        (PATH, V1_PATH, "en-US", "light"),
    ] {
        let response = request(
            &router,
            path,
            Some(RequestPrincipal::Launcher),
            false,
            Some(json!({ "language": language, "theme": theme })),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let written = body_json(response).await;
        assert_eq!(written["language"], language);
        assert_eq!(written["theme"], theme);
        assert_eq!(written["provider"], "provider");
        assert_eq!(written["model"], "vendor/model");
        let read = request(
            &router,
            other,
            Some(RequestPrincipal::Launcher),
            false,
            None,
        )
        .await;
        assert_eq!(read.status(), StatusCode::OK);
        assert_eq!(body_json(read).await, written);

        let stored = |file: &str| {
            let bytes = std::fs::read(directory.path().join(file)).expect("stored configuration");
            serde_json::from_slice::<Value>(&bytes).expect("valid JSON")
        };
        let global = stored(".cac.json");
        let user = stored("config/settings.json");
        assert_eq!(global["theme"], theme);
        assert!(global.get("language").is_none());
        assert_eq!(user["language"], language);
        assert!(user.get("theme").is_none());
    }
}

#[tokio::test]
async fn resident_settings_writes_preserve_owner_scoped_model_preferences() {
    let (_runtime, router, _directory, preference) = start().await;
    let device = || {
        Some(RequestPrincipal::Device {
            owner_id: "alice".into(),
        })
    };
    for (path, theme) in [(V1_PATH, "dark"), (PATH, "light")] {
        let model = request(
            &router,
            path,
            device(),
            true,
            Some(json!({"model":"bare-id"})),
        )
        .await;
        assert_eq!(model.status(), StatusCode::OK);
        assert_eq!(body_json(model).await["model"], "bare-id");
        let saved = request(&router, path, device(), true, Some(json!({"theme": theme}))).await;
        assert_eq!(saved.status(), StatusCode::OK);
        let read = request(&router, path, device(), true, None).await;
        let current = body_json(read).await;
        assert_eq!(body_json(saved).await, current);
        assert_eq!(current["provider"], "resolved-provider");
        assert_eq!(current["model"], "bare-id");
        assert_eq!(current["theme"], theme);
    }
    assert_eq!(
        *preference.writers.lock().unwrap(),
        [Some("alice".to_owned()), Some("alice".to_owned())]
    );
}

#[tokio::test]
async fn invalid_global_patches_are_rejected_without_partial_changes() {
    let (_runtime, router, _directory, preference) = start().await;
    let launcher = || Some(RequestPrincipal::Launcher);
    let baseline = body_json(get(&router, launcher(), false).await).await;
    for body in [
        json!(null),
        json!([]),
        json!({}),
        json!({"theme": false}),
        json!({"theme": "dark", "unknownSetting": true, "obs":{"port":0}}),
        json!({"theme": "dark", "unknown.invalid": true}),
        json!({"theme": "dark", "bad\u{0001}key": true}),
        json!({"model": "deepseek/"}),
        json!({"model": "   "}),
        json!({"model": null}),
        json!({"model": 4}),
        json!({"model": "provider/model", "theme":"dark"}),
        json!({"model": "", "provider": "provider"}),
        json!({"theme": "dark", "provider": "provider"}),
        json!({"theme": "dark", "sessionID": "session"}),
        json!({"theme": "dark", "scope": "user"}),
        json!({"patch":{"theme":"dark"}}),
    ] {
        let (status, error) = patch(&router, launcher(), false, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {error}");
        assert_eq!(error["error"]["code"], "invalid_request");
        assert_eq!(error["error"]["error_code"], "config.invalid_request");
        assert!(error["error"]["message"].is_string());
    }
    assert_eq!(
        body_json(get(&router, launcher(), false).await).await,
        baseline
    );
    assert!(preference.preferences.lock().unwrap().is_empty());
    assert!(preference.writers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn global_config_projects_settings_without_rewriting_them() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let home = temp.path().canonicalize().expect("canonical home");
    let user_dir = home.join("custom-config");
    std::fs::create_dir(&user_dir).expect("create the user settings directory");
    let settings_path = user_dir.join("settings.json");
    let settings = json!({
        "apiKey": "fixture-secret",
        "permissions": {"defaultMode": "bypass"},
        "allowedMcpServers": [{"serverName": "local"}, "example"],
        "deniedMcpServers": [{"serverUrl": "https://example.test/*"}, {"serverName": "test"}],
        "strictKnownMarketplaces": [
            {"source": "directory", "path": "/opt/approved"},
            {"source": "pathPattern", "pathPattern": "^/team/"}
        ],
        "blockedMarketplaces": [{"source": "directory", "path": "/opt/blocked"}, "*/legacy"]
    });
    std::fs::write(&settings_path, settings.to_string()).expect("write user settings");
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
    std::fs::write(&global_path, stored.to_string()).expect("write global settings");

    let (runtime, router, _preference) = start_with_paths(home.clone(), user_dir.clone()).await;
    runtime
        .context()
        .get::<ConfigSchemaRegistry>()
        .expect("schema registry")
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
        .expect("register the settings schema")
        .expect("register fields");

    let preference = "deepseek/vendor/alternate";
    for body in [None, Some(json!({"model": preference}))] {
        let writing = body.is_some();
        let (status, config) = if let Some(body) = body {
            patch(&router, Some(RequestPrincipal::Launcher), false, body).await
        } else {
            let response = get(&router, Some(RequestPrincipal::Launcher), false).await;
            (response.status(), body_json(response).await)
        };
        assert_eq!(status, StatusCode::OK, "{config}");
        let mut expected = stored["mcpServers"].clone();
        expected["local"]["env"]
            .as_object_mut()
            .unwrap()
            .remove("OLD");
        assert_eq!(config["mcpServers"], expected);
        assert_eq!(config["permissions"]["defaultMode"], "bypassPermissions");
        assert!(config.get("blockedMarketplaces").is_none());
        for key in [
            "allowedMcpServers",
            "deniedMcpServers",
            "strictKnownMarketplaces",
        ] {
            assert_eq!(config[key], settings[key], "{key}");
        }
        assert!(config.get("theme").is_none());
        assert_eq!(config["projects"], stored["projects"]);
        // This key has no declaration. The desktop view also reads values from older clients.
        assert_eq!(config["apiKey"], settings["apiKey"]);
        if writing {
            assert_eq!(config["model"], preference);
        } else {
            assert!(config.get("model").is_none());
        }
    }
    assert_eq!(
        std::fs::read_to_string(&global_path).unwrap(),
        stored.to_string()
    );
    assert_eq!(
        std::fs::read_to_string(&settings_path).unwrap(),
        settings.to_string()
    );
}

struct EventFixture {
    router: Router,
    notifications: global_config_events::Notifications,
    runtime: Runtime,
    home: tempfile::TempDir,
}

impl EventFixture {
    async fn start() -> Self {
        Self::with_settings(None).await
    }

    async fn with_settings(settings: Option<Value>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        let project = home.path().join("project");
        std::fs::create_dir(&config).unwrap();
        if let Some(settings) = settings {
            std::fs::write(config.join("settings.json"), settings.to_string()).unwrap();
        }
        std::fs::create_dir(&project).unwrap();
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let notifications = global_config_events::Notifications::mount(&runtime).await;
        let resolver = WorkspaceConfigResolver(Arc::new(move |principal, workspace, _| {
            if matches!(principal, RequestPrincipal::Launcher) && workspace == Some("test") {
                Ok(project.clone())
            } else {
                Err(WorkspaceConfigScopeError::NotFound)
            }
        }));
        let (runtime, router, _) = start_plugins(
            runtime,
            SettingsPlugin.with_workspace_resolver(resolver),
            home.path().to_owned(),
            config,
        )
        .await;
        runtime
            .context()
            .get::<ConfigSchemaRegistry>()
            .unwrap()
            .call(|registry, _| {
                registry.register_fields(Registration::new(
                    "test.prompt",
                    [
                        FieldSpec::boolean("promptSuggestionEnabled"),
                        FieldSpec::string("privateSetting").private(),
                        FieldSpec::string("privateAlias")
                            .stored_at("storage.hidden")
                            .private(),
                        FieldSpec::object("closed").properties([FieldSpec::boolean("enabled")]),
                    ],
                ))
            })
            .unwrap()
            .unwrap();
        Self {
            router,
            notifications,
            runtime,
            home,
        }
    }

    async fn write(&self, path: &str, body: Value) -> Value {
        let response = request(
            &self.router,
            path,
            Some(RequestPrincipal::Launcher),
            false,
            Some(body),
        )
        .await;
        let status = response.status();
        let receipt = body_json(response).await;
        assert_eq!(status, StatusCode::OK, "{path}: {receipt}");
        receipt
    }
}

#[tokio::test]
async fn mcp_extension_edits_round_trip_across_versions_storage_and_events() {
    let mut fixture = EventFixture::start().await;
    fixture
        .runtime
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
            ))
        })
        .unwrap()
        .unwrap();
    let mut servers = json!({
        "BaizeMemory": {
            "type": "streamableHttp", "url": "https://example.test/memory",
            "createBy": "fixture", "marketName": "memory", "marketMcpId": "memory-11",
            "source": "market", "custom": {"keep": [true, 42, "x"]}
        },
        "Codehub-Mcp-Server": {
            "type": "http", "url": "https://example.test/code",
            "disabled": false, "headers": {"X-Count": 2}, "timeout": 15000, "oauth": {}
        }
    });
    let first = fixture
        .write(
            V1_PATH,
            json!({
                "mcpServers": servers, "allowedMcpServers": ["local", {"serverName": "other"}],
                "deniedMcpServers": ["test.*"]
            }),
        )
        .await;
    assert_eq!(first["mcpServers"], servers);
    assert_eq!(
        first["allowedMcpServers"],
        json!(["local", {"serverName": "other"}])
    );
    assert_eq!(first["deniedMcpServers"], json!(["test.*"]));
    assert_eq!(fixture.notifications.next().await["info"], first);
    let read = get(&fixture.router, Some(RequestPrincipal::Launcher), false).await;
    assert_eq!(body_json(read).await, first);

    let receipt = fixture
        .write(
            PATH,
            json!({"mcpServers": {
                "BaizeMemory": {"custom": {"extra": "new"}, "source": null},
                "Codehub-Mcp-Server": {"timeout": 30000}
            }}),
        )
        .await;
    servers["BaizeMemory"]["custom"]["extra"] = json!("new");
    servers["BaizeMemory"]
        .as_object_mut()
        .unwrap()
        .remove("source");
    servers["Codehub-Mcp-Server"]["timeout"] = json!(30000);
    assert_eq!(receipt["mcpServers"], servers);
    let event = fixture.notifications.next().await;
    assert_eq!(event["info"], receipt);
    assert_eq!(event["patch"], json!({"mcpServers": servers}));
    let read = request(
        &fixture.router,
        V1_PATH,
        Some(RequestPrincipal::Launcher),
        false,
        None,
    )
    .await;
    assert_eq!(body_json(read).await, receipt);
    let bytes = std::fs::read(fixture.home.path().join(".cac.json")).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved["mcpServers"], servers);
}

#[tokio::test]
async fn remote_settings_do_not_override_or_broadcast_global_config() {
    use configuration_and_feature_flags_contracts::services::{
        RemoteSettingsProvider, RemoteSettingsWriter,
    };

    let mut fixture = EventFixture::start().await;
    let ctx = fixture.runtime.context();
    let key = "promptSuggestionEnabled";
    let remote = [(key.to_owned(), json!(false))].into_iter().collect();
    ctx.get::<RemoteSettingsWriter>()
        .unwrap()
        .call(|writer, _| writer.replace(remote))
        .unwrap()
        .unwrap();

    // 同名全局设置的写入应产生首条通知，且不改变远程快照。
    let change = json!({(key): true});
    let receipt = fixture.write(PATH, change.clone()).await;
    let event = fixture.notifications.next().await;
    assert_eq!(receipt[key], true);
    assert_eq!(event["info"], receipt);
    assert_eq!(event["patch"], change);
    let value = ctx
        .get::<RemoteSettingsProvider>()
        .unwrap()
        .call(|reader, _| reader.get_as::<bool>(key))
        .unwrap()
        .unwrap();
    assert_eq!(value, Some(false));
}

#[tokio::test]
async fn resident_writes_validate_the_whole_patch_before_saving_or_publishing() {
    let mut fixture = EventFixture::start().await;
    let device = || {
        Some(RequestPrincipal::Device {
            owner_id: "local-user".into(),
        })
    };
    let stored = || {
        [".cac.json", "config/settings.json"]
            .map(|file| std::fs::read(fixture.home.path().join(file)).unwrap())
    };
    for (path, enabled) in [(V1_PATH, true), (PATH, false)] {
        let patch = json!({"verbose": enabled, "promptSuggestionEnabled": enabled});
        let response = request(&fixture.router, path, device(), true, Some(patch.clone())).await;
        assert_eq!(response.status(), StatusCode::OK);
        let receipt = body_json(response).await;
        let event = fixture.notifications.next().await;
        assert_eq!(event["patch"], patch);
        assert_eq!(event["info"], receipt);
        assert_eq!(receipt["promptSuggestionEnabled"], enabled);
        assert_eq!(receipt["verbose"], enabled);
        assert!(receipt.get("privateSetting").is_none());

        let before = stored();
        for invalid in [
            json!({"verbose": !enabled, "newSetting": true, "privateSetting": "denied"}),
            json!({"verbose": !enabled, "newSetting": true, "privateAlias": "denied"}),
            json!({"verbose": !enabled, "newSetting": true, "storage": {"hidden":"denied"}}),
            json!({"newSetting": true, "$schema":"other.json"}),
            json!({"verbose": !enabled, "newSetting": true, "closed": {"extra":1}}),
            json!({"verbose": !enabled, "newSetting": true, "obs": {"port": 0}}),
            json!({"verbose": !enabled, "newSetting": true, "promptSuggestionEnabled": "bad"}),
            json!({"verbose": !enabled, "model": "provider/model"}),
            json!({"verbose": !enabled, "sessionID": "session"}),
            json!({"showThinkingSummaries": true, "sessionID":"session", "newSetting":true}),
            json!({"showThinkingSummaries": true, "sessionID":""}),
        ] {
            let response = request(&fixture.router, path, device(), true, Some(invalid)).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                body_json(response).await["error"]["error_code"],
                "config.invalid_request"
            );
            assert_eq!(stored(), before);
        }
    }
}

#[tokio::test]
async fn existing_user_fields_are_public_until_claimed_by_a_private_registration() {
    let original = json!({
        "apiKey":"fixture-value", "olderOption":{"x":null},
        "privateSetting":"hidden", "storage":{"hidden":"hidden alias"}
    });
    let mut fixture = EventFixture::with_settings(Some(original.clone())).await;
    let first = fixture.write(PATH, json!({"verbose":true})).await;
    assert_eq!(
        first,
        json!({"apiKey":"fixture-value","olderOption":{"x":null},"verbose":true})
    );
    assert_eq!(fixture.notifications.next().await["info"], first);

    fixture
        .runtime
        .context()
        .get::<ConfigSchemaRegistry>()
        .unwrap()
        .call(|registry, _| {
            registry.register_fields(Registration::new(
                "test.credentials",
                [FieldSpec::string("apiKey").private()],
            ))
        })
        .unwrap()
        .unwrap();
    let next = fixture.write(PATH, json!({"verbose":false})).await;
    assert_eq!(next, json!({"olderOption":{"x":null},"verbose":false}));
    let event = fixture.notifications.next().await;
    assert_eq!(event["info"], next);
    assert_eq!(event["patch"], json!({"verbose":false}));
    let read = get(&fixture.router, Some(RequestPrincipal::Launcher), false).await;
    assert_eq!(body_json(read).await, next);
    let bytes = std::fs::read(fixture.home.path().join("config/settings.json")).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), original);
}

#[tokio::test]
async fn unregistered_user_values_round_trip_in_receipts_files_reads_and_events() {
    let mut fixture = EventFixture::start().await;
    let user = fixture.home.path().join("config/settings.json");
    let device = || {
        Some(RequestPrincipal::Device {
            owner_id: "local-user".into(),
        })
    };
    let extension = json!({"list":[1,1,null,{"nested":null}], "empty":{}, "a.b":"text"});
    let first = json!({
        "unknownSetting":extension, "fastMode":true, "disableSubagentThinking":true,
        "allowManagedHooksOnly":false, "spinnerTipsEnabled":false, "compaction":{"auto":false}
    });
    let saved = request(
        &fixture.router,
        V1_PATH,
        device(),
        true,
        Some(first.clone()),
    )
    .await;
    assert_eq!(saved.status(), StatusCode::OK);
    let receipt = body_json(saved).await;
    assert_eq!(receipt, first);
    let change = fixture.notifications.next().await;
    assert_eq!(change["patch"], first);
    assert_eq!(change["info"], receipt);
    let mut disk = first.clone();
    disk["$schema"] = json!("./settings.schema.json");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&user).unwrap()).unwrap(),
        disk
    );
    assert!(!fixture.home.path().join(".cac.json").exists());
    let read = request(
        &fixture.router,
        PATH,
        Some(RequestPrincipal::Launcher),
        false,
        None,
    )
    .await;
    assert_eq!(body_json(read).await, receipt);

    let patch = json!({"unknownSetting":[2,2,3],"verbose":true,"promptSuggestionEnabled":false});
    let current = fixture.write(PATH, patch.clone()).await;
    let change = fixture.notifications.next().await;
    assert_eq!(change["patch"], patch);
    assert_eq!(change["info"], current);
    assert_eq!(current["unknownSetting"], json!([2, 2, 3]));
    let stored: Value = serde_json::from_slice(&std::fs::read(&user).unwrap()).unwrap();
    assert_eq!(stored["unknownSetting"], json!([2, 2, 3]));
    assert_eq!(stored["promptSuggestionEnabled"], false);
    assert!(stored.get("verbose").is_none());
    let read = request(&fixture.router, V1_PATH, device(), true, None).await;
    assert_eq!(body_json(read).await, current);

    let cleared = fixture.write(PATH, json!({"unknownSetting":null})).await;
    assert!(cleared.get("unknownSetting").is_none());
    assert_eq!(
        fixture.notifications.next().await["patch"],
        json!({"unknownSetting":null})
    );
    assert!(
        serde_json::from_slice::<Value>(&std::fs::read(&user).unwrap())
            .unwrap()
            .get("unknownSetting")
            .is_none()
    );
}

#[tokio::test]
async fn thinking_summary_toggle_does_not_persist_or_publish_session_context() {
    let mut fixture = EventFixture::start().await;
    for (path, value) in [(V1_PATH, true), (PATH, false)] {
        let saved = fixture
            .write(
                path,
                json!({"showThinkingSummaries":value,"sessionID":"example"}),
            )
            .await;
        let expected = json!({"showThinkingSummaries":value});
        assert_eq!(saved, expected);
        let change = fixture.notifications.next().await;
        assert_eq!(change["patch"], expected);
        assert_eq!(change["info"], saved);
        let stored: Value = serde_json::from_slice(
            &std::fs::read(fixture.home.path().join("config/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            stored,
            json!({"$schema":"./settings.schema.json","showThinkingSummaries":value})
        );
    }
}

#[tokio::test]
async fn resident_model_change_reaches_the_launcher_when_the_preference_is_shared() {
    let mut fixture = EventFixture::start().await;
    let (status, _) = patch(
        &fixture.router,
        Some(RequestPrincipal::Device {
            owner_id: "local-user".into(),
        }),
        true,
        json!({"model":"small"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let event = fixture.notifications.next().await;
    let read = get(&fixture.router, Some(RequestPrincipal::Launcher), false).await;
    assert_eq!(event["info"], body_json(read).await);
    assert_eq!(event["patch"], json!({"model":"resolved-provider/small"}));
}

#[tokio::test]
async fn model_notifications_use_committed_values_and_exclude_owner_preferences() {
    let mut fixture = EventFixture::start().await;
    let receipt = fixture.write(V1_PATH, json!({"model":"small"})).await;
    assert_eq!(receipt["model"], "small");
    let first = fixture.notifications.next().await;
    assert_eq!(first["info"]["provider"], "resolved-provider");
    assert_eq!(first["info"]["model"], "small");
    assert_eq!(first["patch"], json!({"model":"resolved-provider/small"}));

    // 相同的裸 ID、等价的完整引用和另一位用户的偏好都不能进入进程通知。
    // 下一个已知变化是清除，按顺序读取可避免依靠睡眠来断言没有多余事件。
    fixture.write(PATH, json!({"model":"small"})).await;
    fixture
        .write(PATH, json!({"model":"resolved-provider/small"}))
        .await;
    let (status, _) = patch(
        &fixture.router,
        Some(RequestPrincipal::Device {
            owner_id: "alice".into(),
        }),
        true,
        json!({"model":"private/other"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    fixture.write(PATH, json!({"model":""})).await;
    let cleared = fixture.notifications.next().await;
    assert_eq!(cleared["patch"], json!({"model":""}));
    assert!(cleared["info"].get("provider").is_none());
    assert!(cleared["info"].get("model").is_none());

    fixture.write(V1_PATH, json!({"model":""})).await;
    let updated = fixture.write(PATH, json!({"verbose":true})).await;
    let next = fixture.notifications.next().await;
    assert_eq!(next["info"], updated);
    assert_eq!(next["patch"], json!({"verbose":true}));
}

#[tokio::test]
async fn two_file_commits_emit_one_complete_notification_and_project_edits_emit_none() {
    let mut fixture = EventFixture::start().await;
    let changes = json!({"promptSuggestionEnabled":true,"verbose":true});
    let receipt = fixture.write(PATH, changes.clone()).await;
    let event = fixture.notifications.next().await;
    assert_eq!(event["info"], receipt);
    assert_eq!(event["patch"], changes);

    fixture.write(V1_PATH, changes).await;
    let (status, _) = patch(
        &fixture.router,
        Some(RequestPrincipal::Launcher),
        false,
        json!({"model":"small","verbose":false}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let local = fixture
        .write(
            "/api/v2/config?workspace=test",
            json!({"promptSuggestionEnabled":false}),
        )
        .await;
    assert_eq!(local["promptSuggestionEnabled"], false);

    let updated = fixture.write(V1_PATH, json!({"verbose":false})).await;
    let next = fixture.notifications.next().await;
    assert_eq!(next["patch"], json!({"verbose":false}));
    assert_eq!(next["info"], updated);
    assert_eq!(next["info"]["promptSuggestionEnabled"], true);
}
