//! 通过真实插件路由验证 `/api/v2/global/config` 的身份边界、配置投影和模型偏好。

use agent_runtime_contracts::TurnAdmissionScope;
use axum::{Router, body::Body, extract::Request, http::StatusCode, response::Response};
use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use configuration_and_feature_flags_contracts::{
    services::ConfigSchemaRegistry,
    settings::{FieldSpec, Registration, WritableSource},
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility,
};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use core_runtime_services::http_server::{
    HttpServerService, NativeResidentClient, RequestPrincipal,
};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use model_selection_contracts::services::ModelSelector;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const PATH: &str = "/api/v2/global/config";

#[derive(Clone, Default)]
struct PreferenceBackend {
    preference: Arc<Mutex<Option<ModelRef>>>,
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
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        Ok(self.preference.lock().unwrap().clone())
    }

    fn set_default(
        &self,
        _scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        if let Some(model) = model
            && (model.model_id.trim().is_empty() || model.model_id.ends_with('/'))
        {
            return Err(ModelSelectionError::ModelUnavailable);
        }
        *self.preference.lock().unwrap() = model.cloned();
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

/// 真实 `SettingsPlugin` 的委托夹具。
///
/// 生产装配由组合根决定依赖声明；这里补上模型选择依赖，使路由可以验证
/// 通过 `ModelSelector` 读写偏好的行为，其余生命周期与路由登记全部走真实实现。
struct SettingsFixture;

impl Plugin for SettingsFixture {
    type Config = <SettingsPlugin as Plugin>::Config;
    type Input = <SettingsPlugin as Plugin>::Input;
    type PrepareError = <SettingsPlugin as Plugin>::PrepareError;
    type ApplyError = <SettingsPlugin as Plugin>::ApplyError;

    fn name(&self) -> &str {
        SettingsPlugin.name()
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        SettingsPlugin.prepare(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<HttpServerService>()
            .optional::<ModelSelector>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        SettingsPlugin.apply(ctx, input).await
    }
}

async fn start_with_paths(
    home_dir: PathBuf,
    user_dir: PathBuf,
) -> (Runtime, Router, PreferenceBackend) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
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
    let selector = Arc::new(ModelSelector::new(preference.clone()));
    context
        .plugin(ModelSelectionFixture, selector)
        .await
        .expect("model selection fixture");
    let settings = context
        .plugin(
            SettingsFixture,
            Some(SettingsPaths {
                home_dir,
                user_dir,
                additional_dir: None,
            }),
        )
        .await
        .expect("settings plugin");
    settings.ready().await.expect("settings plugin ready");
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

async fn get(router: &Router, principal: Option<RequestPrincipal>, resident: bool) -> Response {
    let mut request = Request::builder()
        .method("GET")
        .uri(PATH)
        .body(Body::empty())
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

async fn patch(
    router: &Router,
    principal: Option<RequestPrincipal>,
    resident: bool,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("PATCH")
        .uri(PATH)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    if resident {
        request.extensions_mut().insert(NativeResidentClient);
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
    assert_eq!(
        body_json(anonymous).await["code"],
        serde_json::json!("permission_denied")
    );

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
        body_json(device).await["code"],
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
    *preference.preference.lock().unwrap() = Some(ModelRef {
        provider_id: Some("deepseek".into()),
        model_id: "model".into(),
    });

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
async fn global_config_rejects_non_resident_devices_for_writes() {
    let (_runtime, router, _directory, _preference) = start().await;

    let (status, body) = patch(
        &router,
        Some(RequestPrincipal::Device {
            owner_id: "local-user".to_owned(),
        }),
        false,
        json!({"model": ""}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "auth.scope_insufficient");
}

#[tokio::test]
async fn global_config_rejects_invalid_model_patches() {
    let (_runtime, router, _directory, _preference) = start().await;

    for body in [json!({"theme": "dark"}), json!({"model": "deepseek/"})] {
        let (status, error) = patch(
            &router,
            Some(RequestPrincipal::Launcher),
            false,
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {error}");
    }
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
        assert!(!config.to_string().contains("fixture-secret"));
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
