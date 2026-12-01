use crate::{LocalService, WorkspaceSettingsInput};
use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use codeagent_plugin_configuration_and_feature_flags::settings::catalog::SchemaKind;
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_contracts::{
    PluginId,
    settings::{FieldSpec, Registration},
};
use core_services::base::ConfigSchemaRegistry;
use serde_json::{Value, json};
use std::{convert::Infallible, ffi::OsStr, fs, io, process::Command, time::Duration};
use tower::ServiceExt;

struct TestOwner;

impl Plugin for TestOwner {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.workspace"
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<ConfigSchemaRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        ctx.service_snapshot::<ConfigSchemaRegistry>()
            .map_err(io::Error::other)?
            .register_fields(Registration::new(
                self.name(),
                [
                    FieldSpec::string("label"),
                    FieldSpec::number("weight").range(0., 1.),
                    FieldSpec::object("env").open(),
                ],
            ))
            .map_err(io::Error::other)
    }
}

#[tokio::test]
async fn one_service_scopes_workspace_notifications_and_managed_children() {
    use codeagent_plugin_session_management::storage::SqliteStore;
    use core_contracts::settings::ConfigSource;
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state/db/codeagent.sqlite");
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let store = SqliteStore::open(&database).unwrap();
    for id in ["A", "B"] {
        let path = temp.path().join(id);
        fs::create_dir_all(path.join(".cac")).unwrap();
        fs::write(
            path.join(".cac/settings.json"),
            r#"{"weight":2,"unknown":"preserved"}"#,
        )
        .unwrap();
        store
            .create_workspace(
                id,
                "local-user",
                path.to_str().unwrap(),
                "policy",
                "2026-11-01T00:00:00Z",
            )
            .unwrap();
    }
    store
        .create_workspace(
            "B-alias",
            "local-user",
            temp.path().join("B").join(".").to_str().unwrap(),
            "policy",
            "2026-11-01T00:00:00Z",
        )
        .unwrap();
    drop(store);
    let mut service = LocalService::open(
        &temp.path().join("state"),
        "127.0.0.1:0".parse().unwrap(),
        "launcher",
    )
    .await
    .unwrap();
    let before = service
        .workspace_settings_schema(SchemaKind::Effective)
        .unwrap();
    assert!(before["properties"].get("label").is_none());
    let state = service
        .runtime
        .mount(PluginId::from(TestOwner.name()), TestOwner, ())
        .await
        .unwrap();
    assert_eq!(state, FiberState::Active);
    let registered = service
        .workspace_settings_schema(SchemaKind::Effective)
        .unwrap();
    assert_eq!(registered["properties"]["label"]["type"], "string");
    let input = |doc: Option<Value>| WorkspaceSettingsInput {
        enabled_sources: Some(vec![ConfigSource::Project]),
        flag_document: doc.map(|v| v.as_object().unwrap().clone()),
        ..Default::default()
    };
    service.configure_workspace_settings(input(None)).unwrap();
    let a = service
        .bind_workspace_settings(
            "A",
            input(Some(
                json!({"env":{"LANG":"fr_FR","TEAM_NAME":"red","PATH":"blocked"}}),
            )),
        )
        .unwrap();
    let previous_b = service.bind_workspace_settings("B", input(None)).unwrap();
    let mut without_flags = Command::new("codeagent-server");
    assert!(
        service
            .prepare_settings_child(&previous_b, &mut without_flags)
            .await
            .unwrap()
            .path()
            .is_none()
    );
    assert!(
        without_flags
            .get_envs()
            .any(|(k, v)| k == "CODEAGENT3_FLAG_SETTINGS_PATH" && v == Some(OsStr::new("")))
    );
    let closed = service.watch_workspace_settings(&previous_b).unwrap();
    let b = service
        .bind_workspace_settings("B", input(Some(json!({"weight":0.75}))))
        .unwrap();
    assert_ne!(b, previous_b);
    service.close_workspace_settings(&previous_b);
    assert!(closed.has_changed().is_err());
    assert!(service.watch_workspace_settings(&previous_b).is_err());
    let alias = service
        .bind_workspace_settings("B-alias", input(Some(json!({"label":"discarded"}))))
        .unwrap();
    service.close_workspace_settings(&alias);
    let mut watch_a = service.watch_workspace_settings(&a).unwrap();
    let mut watch_b = service.watch_workspace_settings(&b).unwrap();
    let mut child_a = Command::new("codeagent-server");
    let asset = service
        .prepare_settings_child(&a, &mut child_a)
        .await
        .unwrap();
    assert!(asset.path().unwrap().is_file());
    let env = |cmd: &Command, name: &str| {
        cmd.get_envs()
            .find(|(k, _)| *k == name)
            .and_then(|(_, v)| v)
            .map(|s| s.to_owned())
    };
    assert_eq!(env(&child_a, "TEAM_NAME").unwrap(), "red");
    assert!(env(&child_a, "PATH").is_none());
    assert_eq!(
        env(&child_a, "CODEAGENT3_FLAG_SETTINGS_PATH").unwrap(),
        asset.path().unwrap().as_os_str()
    );
    let mut child_b = Command::new("codeagent-server");
    let child_b_file = service
        .prepare_settings_child(&b, &mut child_b)
        .await
        .unwrap();
    let child_input: Value =
        serde_json::from_slice(&fs::read(child_b_file.path().unwrap()).unwrap()).unwrap();
    assert_eq!(child_input, json!({"weight":0.75}));
    let routes = crate::settings_http::routes()
        .layer(Extension(crate::settings_http::ConfigPrincipal {
            owner: "local-user".into(),
            root: true,
        }))
        .with_state(service.state.clone());
    let diagnostics = json_response(
        routes.clone(),
        Request::get("/api/v2/config/validation")
            .body(Body::empty())
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let issue_files: std::collections::BTreeSet<_> = diagnostics["errors"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|issue| issue["path"] == "weight")
        .map(|issue| std::path::PathBuf::from(issue["file"].as_str().unwrap()))
        .collect();
    let expected = ["A", "B"].map(|id| {
        temp.path()
            .join(id)
            .join(".cac/settings.json")
            .canonicalize()
            .unwrap()
    });
    assert_eq!(issue_files, expected.into_iter().collect());

    let patch = |workspace: &str, status, value: Value| {
        let request = Request::patch(format!("/api/v1/config?workspace={workspace}"))
            .header("Content-Type", "application/json")
            .body(Body::from(value.to_string()))
            .unwrap();
        json_response(routes.clone(), request, status)
    };
    let alias_view = patch("B-alias", StatusCode::OK, json!({})).await;
    assert!(alias_view.get("label").is_none());
    assert!(alias_view.get("weight").is_none());

    let invalid = patch("B", StatusCode::BAD_REQUEST, json!({"label":42})).await;
    let detail = &invalid["error"]["details"]["validation_errors"][0];
    assert_eq!(detail["path"], json!(["label"]));
    assert_eq!(detail["expected"], "string");
    let response = patch(
        "B",
        StatusCode::OK,
        json!({"label":"B-label","weight":0.25}),
    )
    .await;
    assert_eq!(response["label"], "B-label");
    assert_eq!(response["weight"], 0.75);
    let saved: Value =
        serde_json::from_slice(&fs::read(temp.path().join("B/.cac/settings.json")).unwrap())
            .unwrap();
    assert_eq!(
        saved,
        json!({"label":"B-label","weight":0.25,"unknown":"preserved"})
    );
    tokio::time::timeout(Duration::from_secs(3), watch_b.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        watch_b.borrow().as_ref().unwrap().project_root.as_deref(),
        Some(temp.path().join("B").canonicalize().unwrap().as_path())
    );
    assert!(!watch_a.has_changed().unwrap());
    drop(routes);
    use crate::device_credentials::TokenScope::{ConfigRead, ConfigWrite};
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("settings-editor", "local-user", "keychain:settings-editor")
        .unwrap();
    let issue = |scopes: &[crate::device_credentials::TokenScope]| {
        devices
            .issue_token("settings-editor", scopes, Duration::from_secs(60))
            .unwrap()
    };
    let writer = issue(&[ConfigWrite]);
    let editor = issue(&[ConfigRead, ConfigWrite]);
    let addr = service.local_addr().unwrap();
    let (stop, until) = tokio::sync::oneshot::channel();
    let served = tokio::spawn(service.serve_until(async {
        let _ = until.await;
    }));
    let file = temp.path().join("B/.cac/settings.json");
    let before = fs::read(&file).unwrap();
    let (status, denied) = device_patch(addr, writer.expose_secret()).await;
    assert_eq!(status, 403);
    assert_eq!(denied["error"]["details"]["scope"], "config:read");
    assert_eq!(fs::read(&file).unwrap(), before);
    let (status, accepted) = device_patch(addr, editor.expose_secret()).await;
    assert_eq!(status, 200);
    assert_eq!(accepted["weight"], 0.75);
    assert_eq!(accepted["label"], "device-edit");
    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"label":"device-edit","weight":0.25,"unknown":"preserved"})
    );
    stop.send(()).unwrap();
    served.await.unwrap().unwrap();
    assert!(watch_a.changed().await.is_err());
    let path = asset.path().unwrap().to_owned();
    drop(asset);
    assert!(!path.exists());
}

async fn device_patch(addr: std::net::SocketAddr, token: &str) -> (u16, Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut connection = tokio::net::TcpStream::connect(addr).await.unwrap();
    let body = r#"{"label":"device-edit"}"#;
    let request = format!(
        "PATCH /api/v1/config?workspace=B HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    connection.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        connection.read_to_string(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    (
        headers.split_whitespace().nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap(),
    )
}

async fn json_response(routes: Router, request: Request<Body>, status: StatusCode) -> Value {
    let response = routes.oneshot(request).await.unwrap();
    let actual = response.status();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(actual, status, "{value}");
    value
}
