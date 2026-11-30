use super::{LocalService, TOKEN, get, loopback, request};
use core_bootstrap::WorkspaceSettingsInput;
use core_contracts::identity::TokenScope;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader},
    net::SocketAddr,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::sync::oneshot;

struct ServerProcess(Child);
impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(root: &Path, settings: &str, sources: &str) -> (ServerProcess, SocketAddr) {
    let state = root.join("state");
    let user = root.join("user");
    let mut child = ServerProcess(
        Command::new(env!("CARGO_BIN_EXE_codeagent-server"))
            .current_dir(root)
            .args(["serve", "--data-dir"])
            .arg(state)
            .args([
                "--bind",
                "127.0.0.1:0",
                "--settings",
                settings,
                "--setting-sources",
                sources,
            ])
            .env("CODEAGENT_BEARER_TOKEN", TOKEN)
            .env("CODEAGENT3_CONFIG_DIR", user)
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env_remove("CODEAGENT3_ADDITIONAL_ASSETS_DIR")
            .env_remove("CODEAGENT_CHECKPOINT_SEAL_KEY")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let (send, recv) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(addr) = line.strip_prefix("CodeAgent listening on http://") {
                let _ = send.send(addr.parse::<SocketAddr>());
                break;
            }
        }
    });
    let addr = recv
        .recv_timeout(Duration::from_secs(30))
        .expect("server must publish its listen address")
        .unwrap();
    (child, addr)
}

fn body(response: &str, code: u16) -> Value {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {code}")),
        "{response}"
    );
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test]
async fn serve_passes_flag_file_sources_and_sdk_patches_through_owners() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join(".cac")).unwrap();
    fs::create_dir(root.join("user")).unwrap();
    fs::write(
        root.join("user/settings.json"),
        r#"{"modelAccess":{"defaultModel":"shared"},"temperature":0.6}"#,
    )
    .unwrap();
    fs::write(
        root.join(".cac/settings.json"),
        r#"{"sandbox":{"enabled":false},"model":"project","temperature":0.4,"futureKey":"keep"}"#,
    )
    .unwrap();
    let disabled = r#"{"sandbox":{"enabled":false},"model":"disabled"}"#;
    fs::write(root.join(".cac/settings.local.json"), disabled).unwrap();
    let legacy_global = json!({"theme":"test-theme", "privateState":"server-only",
        "projects":{"a.b":{"hasTrustDialogAccepted":true,"privateToken":"secret-in-project",
            "activeWorktreeSession":{"worktreeName":"example","secret":"private-worktree"}}},
        "obs":{"port":1234,"credential":"private-obs"}});
    fs::write(
        root.join(".cac.json"),
        serde_json::to_vec(&legacy_global).unwrap(),
    )
    .unwrap();
    let raw = r#"{"modelAccess":{"defaultModel":"flag"}}"#;
    fs::write(root.join("ci.json"), raw).unwrap();
    let db = root.join("state/db/codeagent.sqlite");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    fs::create_dir(root.join("foreign")).unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(&db).unwrap();
    store
        .create_workspace(
            "foreign",
            "other",
            "foreign",
            "policy",
            "2026-11-01T00:00:00Z",
        )
        .unwrap();
    drop(store);
    let (_child, addr) = start(root, "ci.json", "project,user,project");
    let headers = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    assert!(
        request(
            addr,
            "PATCH",
            "/api/v1/config?directory=foreign",
            &headers,
            r#"{"model":"unauthorized"}"#
        )
        .await
        .starts_with("HTTP/1.1 404")
    );
    assert!(!root.join("foreign/.cac").exists());
    let merged = body(
        &request(
            addr,
            "PATCH",
            "/api/v1/config?workspace=workspace-local",
            &headers,
            r#"{"temperature":null}"#,
        )
        .await,
        200,
    );
    assert_eq!(merged["model"], "flag");
    assert_eq!(merged["temperature"], 0.6);
    assert_eq!(merged["sandbox"]["enabled"], false);
    let disk: Value =
        serde_json::from_slice(&fs::read(root.join(".cac/settings.json")).unwrap()).unwrap();
    assert_eq!(
        disk,
        json!({"sandboxEnabled":false,"model":"project","futureKey":"keep"})
    );
    assert_eq!(
        fs::read_to_string(root.join(".cac/settings.local.json")).unwrap(),
        disabled
    );
    assert_eq!(fs::read_to_string(root.join("ci.json")).unwrap(), raw);
    let client = core_sdk::Client::connect(addr, Some(TOKEN)).await.unwrap();
    let patch = |value: Value| value.as_object().unwrap().clone();
    assert_eq!(
        client
            .update_config(core_sdk::ConfigTarget::Directory("."), &patch(json!({})))
            .await
            .unwrap()["model"],
        "flag"
    );
    let public = client.global_config().await.unwrap();
    assert_eq!(public["theme"], "test-theme");
    assert_eq!(public["temperature"], 0.6);
    let serialized = serde_json::to_string(&public).unwrap();
    for private in [
        "server-only",
        "secret-in-project",
        "private-worktree",
        "private-obs",
    ] {
        assert!(!serialized.contains(private));
    }
    assert_eq!(
        public["projects"]["a.b"]["activeWorktreeSession"],
        json!({"worktreeName":"example"})
    );
    let updated = client
        .update_global_config(&patch(
            json!({"projects":{"a.b":{"allowedTools":["Read"]}}}),
        ))
        .await
        .unwrap();
    assert_eq!(updated["projects"]["a.b"]["allowedTools"], json!(["Read"]));
    let global_disk: Value =
        serde_json::from_slice(&fs::read(root.join(".cac.json")).unwrap()).unwrap();
    assert_eq!(
        global_disk["projects"]["a.b"]["privateToken"],
        "secret-in-project"
    );
    assert!(
        client
            .update_global_config(&patch(json!({"projects":{"a.b":null}})))
            .await
            .is_err()
    );
    let error = client
        .update_global_config(&patch(json!({"model":42})))
        .await
        .unwrap_err();
    let core_sdk::ClientError::Config { status, error } = error else {
        panic!("wrong protocol error: {error}")
    };
    assert_eq!(status, 400);
    assert_eq!(
        error.details["validation_errors"][0]["path"],
        json!(["model"])
    );
    assert_eq!(error.details["validation_errors"][0]["expected"], "string");
    let rejected = body(
        &request(
            addr,
            "PATCH",
            "/api/v2/config?directory=.",
            &headers,
            r#"{"temperature":3}"#,
        )
        .await,
        400,
    );
    assert_eq!(rejected["error"]["error_code"], "config.invalid_request");
    assert_eq!(
        body(&get(addr, "/api/v1/global/config", &headers).await, 200)["model"],
        "shared"
    );
    assert_eq!(
        body(
            &request(
                addr,
                "PATCH",
                "/api/v2/global/config",
                &headers,
                r#"{"model":"updated"}"#
            )
            .await,
            200
        )["model"],
        "updated"
    );
    assert_eq!(
        body(&get(addr, "/api/v2/config/validation", &headers).await, 200)["hasErrors"],
        false
    );
    assert!(
        get(addr, "/api/v1/config/validation", &headers)
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert_eq!(
        body(
            &request(addr, "PATCH", "/api/v2/config?directory=..", &headers, "{}").await,
            404
        )["error"]["code"],
        "not_found"
    );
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
        fs::create_dir(&path).unwrap();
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
    let mut service = LocalService::open(&temp.path().join("state"), loopback(), TOKEN)
        .await
        .unwrap();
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
    let b = service.bind_workspace_settings("B", input(None)).unwrap();
    let previous_b = b;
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
        .bind_workspace_settings("B", input(Some(json!({"topP":0.75}))))
        .unwrap();
    assert_ne!(b, previous_b);
    service.close_workspace_settings(&previous_b);
    assert!(closed.has_changed().is_err());
    assert!(service.watch_workspace_settings(&previous_b).is_err());
    let alias = service
        .bind_workspace_settings("B-alias", input(Some(json!({"model":"discarded"}))))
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
    assert!(child_b_file.path().unwrap().is_file());
    let addr = service.local_addr().unwrap();
    let (stop, end) = oneshot::channel::<()>();
    let serving = tokio::spawn(service.serve_until(async {
        let _ = end.await;
    }));
    let client = core_sdk::Client::connect(addr, Some(TOKEN)).await.unwrap();
    let alias_view = client
        .update_config(
            core_sdk::ConfigTarget::Workspace("B-alias"),
            &Default::default(),
        )
        .await
        .unwrap();
    assert_ne!(alias_view.get("model"), Some(&json!("discarded")));
    assert_ne!(alias_view.get("topP"), Some(&json!(0.75)));
    let r = client
        .update_config(
            core_sdk::ConfigTarget::Workspace("B"),
            json!({"model":"B-model"}).as_object().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r["model"], "B-model");
    assert_eq!(r["topP"], 0.75);
    tokio::time::timeout(Duration::from_secs(3), watch_b.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        watch_b.borrow().as_ref().unwrap().project_root.as_deref(),
        Some(temp.path().join("B").canonicalize().unwrap().as_path())
    );
    assert!(!watch_a.has_changed().unwrap());
    stop.send(()).unwrap();
    serving.await.unwrap().unwrap();
    assert!(watch_a.changed().await.is_err());
    let path = asset.path().unwrap().to_owned();
    drop(asset);
    assert!(!path.exists());
}

#[test]
fn cli_input_keeps_file_and_inline_independent_and_checks_inheritance() {
    let temp = tempfile::NamedTempFile::new().unwrap();
    fs::write(temp.path(), br#"{"model":"file"}"#).unwrap();
    let from_file =
        WorkspaceSettingsInput::parse(Some(temp.path().as_os_str()), Some("project,user,project"))
            .unwrap();
    assert_eq!(from_file.flag_document.unwrap()["model"], "file");
    assert_eq!(from_file.enabled_sources.unwrap().len(), 2);
    let inline =
        WorkspaceSettingsInput::parse(Some(OsStr::new(r#"  {"model":"inline"}"#)), Some(""))
            .unwrap();
    assert_eq!(inline.flag_document.as_ref().unwrap()["model"], "inline");
    assert_eq!(
        inline
            .clone()
            .inherit_child(Some(temp.path().as_os_str()))
            .unwrap()
            .inherited_document
            .unwrap()["model"],
        "file"
    );
    assert!(inline.clone().inherit_child(None).is_err());
    assert!(
        inline
            .inherit_child(Some(OsStr::new("")))
            .unwrap()
            .inherited_document
            .is_none()
    );
    assert!(WorkspaceSettingsInput::parse(None, Some("user,flagSettings")).is_err());
    assert!(WorkspaceSettingsInput::parse(Some(OsStr::new("{invalid")), None).is_err());
}

#[tokio::test]
async fn configuration_scope_is_distinct_and_validation_needs_launcher() {
    let dir = tempfile::tempdir().unwrap();
    let service = LocalService::open(dir.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("settings-test", "local-user", "keychain://settings-test")
        .unwrap();
    let read = devices
        .issue_token(
            "settings-test",
            &[TokenScope::ConfigRead],
            Duration::from_secs(60),
        )
        .unwrap();
    let write = devices
        .issue_token(
            "settings-test",
            &[TokenScope::Write],
            Duration::from_secs(60),
        )
        .unwrap();
    let addr = service.local_addr().unwrap();
    let (stop, end) = oneshot::channel::<()>();
    let serving = tokio::spawn(service.serve_until(async {
        let _ = end.await;
    }));
    let headers = |secret: &str| {
        format!("Authorization: Bearer {secret}\r\nContent-Type: application/json\r\n")
    };
    let config_reader = headers(read.expose_secret());
    let ordinary = headers(write.expose_secret());
    assert_eq!(
        body(
            &request(addr, "PATCH", "/api/v1/config", &config_reader, "{}").await,
            403
        )["error"]["details"]["scope"],
        "config:write"
    );
    assert_eq!(
        body(
            &get(addr, "/api/v2/config/validation", &config_reader).await,
            403
        )["error"]["details"]["scope"],
        "root"
    );
    assert_eq!(
        body(&get(addr, "/api/v1/global/config", &ordinary).await, 403)["error"]["details"]["scope"],
        "config:read"
    );
    assert!(
        get(addr, "/api/v1/capabilities", &config_reader)
            .await
            .starts_with("HTTP/1.1 200")
    );
    for path in ["/api/v1/global/config", "/api/v2/config/validation"] {
        assert_eq!(
            body(&get(addr, path, "").await, 401)["error"]["error_code"],
            "auth.invalid_request"
        );
    }
    stop.send(()).unwrap();
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn default_workspace_respects_existing_foreign_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join("state/db")).unwrap();
    let store = codeagent_plugin_session_management::storage::SqliteStore::open(
        &root.join("state/db/codeagent.sqlite"),
    )
    .unwrap();
    store
        .create_workspace("private", "other", ".", "policy", "2026-11-01T00:00:00Z")
        .unwrap();
    drop(store);
    let (_server, addr) = start(root, "{}", "project");
    let headers = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    for path in ["/api/v1/config", "/api/v2/config?directory=."] {
        assert_eq!(
            body(
                &request(addr, "PATCH", path, &headers, r#"{"model":"changed"}"#).await,
                404
            )["error"]["error_code"],
            "config.workspace_not_found"
        );
    }
    assert!(!root.join(".cac").exists());
}

#[tokio::test]
async fn diagnostics_identifies_each_file_with_the_same_field_error() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for dir in ["user", ".cac"] {
        fs::create_dir(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("settings.json"), r#"{"temperature":3}"#).unwrap();
    }
    let (_server, addr) = start(root, "{}", "user,project");
    let headers = format!("Authorization: Bearer {TOKEN}\r\n");
    let validation = body(&get(addr, "/api/v2/config/validation", &headers).await, 200);
    let files: std::collections::BTreeSet<_> = validation["errors"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|issue| issue["path"] == "temperature")
        .filter_map(|issue| issue["file"].as_str().map(std::path::PathBuf::from))
        .collect();
    for dir in ["user", ".cac"] {
        assert!(
            files.contains(&root.join(dir).join("settings.json").canonicalize().unwrap()),
            "{validation}"
        );
    }
}
