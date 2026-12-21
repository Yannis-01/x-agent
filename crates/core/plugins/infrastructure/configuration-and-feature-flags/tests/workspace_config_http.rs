//! Exercise the real settings plugin, including workspace authorization and public projection.
use agent_plugin_http::RequestDirectory;
use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{StatusCode, header},
};
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin, WorkspaceConfigResolver, WorkspaceConfigScopeError, settings::SettingsPaths,
};
use configuration_and_feature_flags_contracts::{
    services::ConfigSchemaRegistry,
    settings::{FieldSpec, Registration},
};
use cordis_plugin_sdk::{Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_runtime_services::http_server::{
    HttpServerService, NativeResidentClient, RequestPrincipal,
};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc};
use tower::ServiceExt;

struct Fixture {
    router: Router,
    project: PathBuf,
    _runtime: Runtime,
    home: tempfile::TempDir,
}

impl Fixture {
    async fn start() -> Self {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project with spaces");
        let user_dir = home.path().join("config");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&user_dir).unwrap();
        fs::write(home.path().join(".cac.json"), r#"{"verbose":true}"#).unwrap();
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let ctx = runtime.context();
        let http = ctx
            .plugin(
                codeagent_plugin_http_server::HttpServerPlugin::bind(
                    "127.0.0.1:0".parse().unwrap(),
                )
                .unwrap(),
                (),
            )
            .await
            .unwrap();
        http.ready().await.unwrap();

        let root = project.clone();
        let resolver = WorkspaceConfigResolver(Arc::new(move |principal, workspace, directory| {
            if matches!(principal, RequestPrincipal::Device { owner_id } if owner_id != "owner")
                || workspace.is_some_and(|id| id != "w")
                || (workspace.is_none() && directory != root.to_str())
            {
                return Err(WorkspaceConfigScopeError::NotFound);
            }
            Ok(root.clone())
        }));
        let plugin = ctx
            .plugin(
                SettingsPlugin::default().with_workspace_resolver(resolver),
                Some(SettingsPaths {
                    home_dir: home.path().to_owned(),
                    user_dir,
                    additional_dir: None,
                }),
            )
            .await
            .unwrap();
        plugin.ready().await.unwrap();
        ctx.get::<ConfigSchemaRegistry>()
            .unwrap()
            .call(|registry, _| {
                registry.register_fields(Registration::new(
                    "test.settings",
                    [
                        FieldSpec::boolean("promptSuggestionEnabled"),
                        FieldSpec::string("privateSetting").private(),
                    ],
                ))
            })
            .unwrap()
            .unwrap();
        let router = ctx
            .reflect()
            .get::<HttpServerService>(ServiceVisibility::Published)
            .unwrap()
            .unwrap()
            .0
            .clone()
            .with_plugin_routes(Router::new());
        Self {
            router,
            project,
            _runtime: runtime,
            home,
        }
    }

    async fn patch(
        &self,
        uri: &str,
        body: Value,
        principal: Option<RequestPrincipal>,
        resident: bool,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method("PATCH")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        if let Some(principal) = principal {
            request.extensions_mut().insert(principal);
        }
        if resident {
            request.extensions_mut().insert(NativeResidentClient);
        }
        RequestDirectory::insert(request.extensions_mut(), Some(self.project.clone()), None);
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        if status.is_success() {
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
}

fn device(owner_id: &str) -> Option<RequestPrincipal> {
    Some(RequestPrincipal::Device {
        owner_id: owner_id.to_owned(),
    })
}

#[tokio::test]
async fn both_versions_edit_only_the_project_and_return_the_public_effective_view() {
    let fixture = Fixture::start().await;
    let cac = fixture.project.join(".cac");
    fs::create_dir(&cac).unwrap();
    let file = cac.join("settings.json");
    fs::write(&file, r#"{"privateSetting":"preserve","unknown":123}"#).unwrap();
    fs::write(
        cac.join("settings.local.json"),
        r#"{"promptSuggestionEnabled":true}"#,
    )
    .unwrap();
    let directory = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("directory", fixture.project.to_str().unwrap())
        .finish();
    let uri = format!("/api/v1/config?{directory}");
    let (status, view) = fixture
        .patch(
            &uri,
            json!({"promptSuggestionEnabled":false}),
            Some(RequestPrincipal::Launcher),
            false,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["promptSuggestionEnabled"], true, "local override wins");
    assert_eq!(view["verbose"], true, "the user layer is inherited");
    assert!(view.get("privateSetting").is_none());
    assert!(view.get("unknown").is_none());
    let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"promptSuggestionEnabled":false,"privateSetting":"preserve","unknown":123})
    );

    let (status, view) = fixture
        .patch(
            "/api/v2/config?workspace=w",
            json!({"promptSuggestionEnabled":true}),
            device("owner"),
            true,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(saved["promptSuggestionEnabled"], true);
    let (status, view) = fixture
        .patch(
            "/api/v2/config",
            json!({"obs":{"port":8080}}),
            Some(RequestPrincipal::Launcher),
            false,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let saved: Value =
        serde_json::from_slice(&fs::read(fixture.project.join(".cac.json")).unwrap()).unwrap();
    assert_eq!(saved["obs"]["port"], 8080);
    assert_eq!(
        fs::read_to_string(fixture.home.path().join(".cac.json")).unwrap(),
        r#"{"verbose":true}"#
    );
}

#[tokio::test]
async fn rejects_unauthorized_and_conflicting_workspace_selectors_before_writing() {
    let fixture = Fixture::start().await;
    let mismatch = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("workspace", "w")
        .append_pair("directory", fixture.home.path().to_str().unwrap())
        .finish();
    for (principal, resident, query, status) in [
        (None, false, "workspace=w", StatusCode::UNAUTHORIZED),
        (device("owner"), false, "workspace=w", StatusCode::FORBIDDEN),
        (device("other"), true, "workspace=w", StatusCode::NOT_FOUND),
        (
            device("owner"),
            true,
            "workspace=missing",
            StatusCode::NOT_FOUND,
        ),
        (device("owner"), true, &mismatch, StatusCode::NOT_FOUND),
        (device("owner"), true, "workspace=", StatusCode::BAD_REQUEST),
        (
            device("owner"),
            true,
            "workspace=w&workspace=w",
            StatusCode::BAD_REQUEST,
        ),
        (
            device("owner"),
            true,
            "directory=relative",
            StatusCode::BAD_REQUEST,
        ),
        (
            device("owner"),
            true,
            "directory=%2Fusr%2F..%2Fetc",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let uri = format!("/api/v2/config?{query}");
        let (actual, error) = fixture
            .patch(
                &uri,
                json!({"promptSuggestionEnabled":false}),
                principal,
                resident,
            )
            .await;
        assert_eq!(actual, status, "{query}: {error}");
        assert!(error["error"]["error_code"].is_string(), "{error}");
    }
    assert!(!fixture.project.join(".cac").exists());
}

#[tokio::test]
async fn rejects_protected_or_invalid_fields_without_committing_the_valid_half() {
    let fixture = Fixture::start().await;
    for body in [
        json!({"promptSuggestionEnabled":false,"verbose":false}),
        json!({"promptSuggestionEnabled":false,"privateSetting":"denied"}),
        json!({"promptSuggestionEnabled":false,"obs":{"port":0}}),
        json!({"promptSuggestionEnabled":false,"model":"provider/model"}),
        json!({"promptSuggestionEnabled":false,"provider":"provider"}),
        json!({"promptSuggestionEnabled":false,"sessionID":"s"}),
    ] {
        let (actual, error) = fixture
            .patch(
                "/api/v2/config",
                body.clone(),
                Some(RequestPrincipal::Launcher),
                false,
            )
            .await;
        assert_eq!(actual, StatusCode::BAD_REQUEST, "{body}: {error}");
        assert_eq!(error["error"]["error_code"], "config.invalid_request");
    }
    assert!(!fixture.project.join(".cac").exists());
    assert!(!fixture.project.join(".cac.json").exists());
}

#[tokio::test]
async fn invalid_temperature_reports_the_expected_type_without_persisting() {
    let fixture = Fixture::start().await;
    let (status, body) = fixture
        .patch(
            "/api/v1/config",
            json!({"temperature":"secret-value"}),
            Some(RequestPrincipal::Launcher),
            false,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["details"]["validation_errors"][0]["path"][0], "temperature",
        "{body}"
    );
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("expected number"),
        "{body}"
    );
    assert!(!body.to_string().contains("secret-value"));
    assert!(!fixture.project.join(".cac").exists());
}

#[tokio::test]
async fn malformed_companion_file_prevents_writing_the_other_family() {
    let fixture = Fixture::start().await;
    let malformed = fixture.project.join(".cac.json");
    fs::write(&malformed, "{").unwrap();
    let (status, error) = fixture
        .patch(
            "/api/v2/config",
            json!({"promptSuggestionEnabled":false}),
            Some(RequestPrincipal::Launcher),
            false,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["error_code"], "config.conflict");
    assert!(!error.to_string().contains("project with spaces"));
    assert_eq!(fs::read_to_string(malformed).unwrap(), "{");
    assert!(!fixture.project.join(".cac/settings.json").exists());
}
