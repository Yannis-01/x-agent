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
            .env_remove("CODEAGENT3_FLAG_SETTINGS_PATH")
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
async fn serve_preserves_unregistered_fields_and_rejects_edits_to_them() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join(".cac")).unwrap();
    fs::create_dir(root.join("user")).unwrap();
    let files = [
        ("user/settings.json", r#"{"unowned":"user"}"#),
        (".cac/settings.json", r#"{"unowned":{"nested":1}}"#),
        (".cac/settings.local.json", "invalid disabled file"),
        (".cac.json", r#"{"unowned":"global"}"#),
        ("ci.json", r#"{"unowned":"flag"}"#),
    ];
    for (file, contents) in files {
        fs::write(root.join(file), contents).unwrap();
    }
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
    let client = core_sdk::Client::connect(addr, Some(TOKEN)).await.unwrap();
    let patch = json!({"unowned":"changed"}).as_object().unwrap().clone();

    for target in [
        core_sdk::ConfigTarget::Workspace("workspace-local"),
        core_sdk::ConfigTarget::Directory("."),
    ] {
        let view = client
            .update_config(target, &Default::default())
            .await
            .unwrap();
        assert!(!view.contains_key("unowned"));
    }
    let public = client.global_config().await.unwrap();
    assert!(!public.contains_key("unowned"));
    let error = client.update_global_config(&patch).await.unwrap_err();
    let core_sdk::ClientError::Config { status, error } = error else {
        panic!("wrong protocol error: {error}");
    };
    assert_eq!(status, 400);
    assert_eq!(error.error_code, "config.invalid_request");
    for path in ["/api/v1/config", "/api/v2/config", "/api/v2/global/config"] {
        let error = body(
            &request(addr, "PATCH", path, &headers, r#"{"unowned":null}"#).await,
            400,
        );
        assert_eq!(error["error"]["error_code"], "config.invalid_request");
    }
    assert_eq!(
        body(&get(addr, "/api/v2/config/validation", &headers).await, 200)["hasErrors"],
        false
    );
    assert!(
        get(addr, "/api/v1/config/validation", &headers)
            .await
            .starts_with("HTTP/1.1 404")
    );
    for directory in ["foreign", ".."] {
        let path = format!("/api/v2/config?directory={directory}");
        assert_eq!(
            body(&request(addr, "PATCH", &path, &headers, "{}").await, 404)["error"]["error_code"],
            "config.workspace_not_found"
        );
    }
    assert!(!root.join("foreign/.cac").exists());
    for (file, contents) in files {
        assert_eq!(fs::read_to_string(root.join(file)).unwrap(), contents);
    }
}

#[test]
fn invalid_workspace_settings_publish_a_failed_launch() {
    for flags in [
        vec!["--settings", "{invalid"],
        vec!["--settings", "missing-settings.json"],
        vec!["--setting-sources", "unknown"],
        vec!["--inherit-settings"],
        vec!["--settings"],
        vec!["--setting-sources"],
        vec!["--settings", "--bind", "127.0.0.1:0"],
        vec!["--setting-sources", "--profile", "unused.yaml"],
        vec!["--settings", "{}", "--settings", "{}"],
        vec!["--setting-sources", "user", "--setting-sources", "project"],
        vec!["--inherit-settings", "--inherit-settings"],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_codeagent-server"))
            .current_dir(dir.path())
            .arg("serve")
            .args(&flags)
            .arg("--data-dir")
            .arg(dir.path())
            .env_remove("CODEAGENT3_FLAG_SETTINGS_PATH")
            .output()
            .unwrap();
        assert!(!result.status.success(), "{flags:?}");
        let status: Value =
            serde_json::from_slice(&fs::read(dir.path().join("service-status.json")).unwrap())
                .unwrap();
        assert_eq!(status["state"], "StartupFailed", "{flags:?}");
        assert_eq!(status["reason_code"], "invalid_configuration", "{flags:?}");
    }
}

#[test]
fn cli_input_keeps_file_and_inline_independent_and_checks_inheritance() {
    let temp = tempfile::NamedTempFile::new().unwrap();
    fs::write(temp.path(), br#"{"label":"file"}"#).unwrap();
    let from_file =
        WorkspaceSettingsInput::parse(Some(temp.path().as_os_str()), Some("project,user,project"))
            .unwrap();
    assert_eq!(from_file.flag_document.unwrap()["label"], "file");
    assert_eq!(from_file.enabled_sources.unwrap().len(), 2);
    let inline =
        WorkspaceSettingsInput::parse(Some(OsStr::new(r#"  {"label":"inline"}"#)), Some(""))
            .unwrap();
    assert_eq!(inline.flag_document.as_ref().unwrap()["label"], "inline");
    assert_eq!(
        inline
            .clone()
            .inherit_child(Some(temp.path().as_os_str()))
            .unwrap()
            .inherited_document
            .unwrap()["label"],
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
    // Token issuance and requests must share one service epoch. Isolate its real HOME and cwd.
    if std::env::var_os("CODEAGENT_TEST_SETTINGS_SCOPES").is_none() {
        let name = format!(
            "{}::configuration_scope_is_distinct_and_validation_needs_launcher",
            module_path!().split_once("::").unwrap().1
        );
        let root = dir.path();
        fs::create_dir(root.join(".cac")).unwrap();
        fs::create_dir(root.join("user")).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .current_dir(root)
            .env("CODEAGENT_TEST_SETTINGS_SCOPES", "1")
            .env("CODEAGENT3_CONFIG_DIR", root.join("user"))
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env_remove("CODEAGENT3_ADDITIONAL_ASSETS_DIR")
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && output.contains("1 passed"),
            "{output}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    let mut service = LocalService::open(dir.path(), loopback(), TOKEN)
        .await
        .unwrap();
    service
        .configure_workspace_settings(WorkspaceSettingsInput::parse(None, Some("project")).unwrap())
        .unwrap();
    let devices = service.device_credentials().unwrap();
    devices
        .register_device("settings-test", "local-user", "keychain://settings-test")
        .unwrap();
    let token = |scopes: &[TokenScope]| {
        devices
            .issue_token("settings-test", scopes, Duration::from_secs(60))
            .unwrap()
    };
    let read = token(&[TokenScope::ConfigRead]);
    let write = token(&[TokenScope::Write]);
    let config_write = token(&[TokenScope::ConfigWrite]);
    let config_both = token(&[TokenScope::ConfigWrite, TokenScope::ConfigRead]);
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
    let config_writer = headers(config_write.expose_secret());
    let config_editor = headers(config_both.expose_secret());
    for path in [
        "/api/v1/config",
        "/api/v2/config",
        "/api/v1/global/config",
        "/api/v2/global/config",
    ] {
        let denied = body(
            &request(addr, "PATCH", path, &config_writer, "{}").await,
            403,
        );
        assert_eq!(denied["error"]["details"]["scope"], "config:read");
        assert_eq!(
            body(
                &request(addr, "PATCH", path, &config_editor, "{}").await,
                200
            ),
            json!({})
        );
    }
    for (path, credentials, status) in [
        ("/api/v1/global/config", &config_reader, 200),
        ("/api/v2/global/config", &config_reader, 200),
        ("/api/v2/global/config", &config_writer, 403),
        ("/api/v2/config/validation", &config_reader, 403),
        ("/api/v2/config/validation", &headers(TOKEN), 200),
    ] {
        let response = request(addr, "HEAD", path, credentials, "").await;
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
        assert_eq!(response.split_once("\r\n\r\n").unwrap().1, "");
    }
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
        root.join("state/db/codeagent.sqlite"),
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
                &request(addr, "PATCH", path, &headers, r#"{"label":"changed"}"#).await,
                404
            )["error"]["error_code"],
            "config.workspace_not_found"
        );
    }
    assert!(!root.join(".cac").exists());
}

#[tokio::test]
async fn cli_diagnostics_identifies_each_enabled_file_with_the_same_parse_error() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for dir in ["user", ".cac"] {
        fs::create_dir(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("settings.json"), "{invalid").unwrap();
    }
    fs::write(root.join(".cac/settings.local.json"), "{invalid").unwrap();
    let (_server, addr) = start(root, "{}", "user,project");
    let headers = format!("Authorization: Bearer {TOKEN}\r\n");
    let validation = body(&get(addr, "/api/v2/config/validation", &headers).await, 200);
    let files: std::collections::BTreeSet<_> = validation["errors"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|issue| issue["file"].as_str().map(std::path::PathBuf::from))
        .collect();
    assert_eq!(files.len(), 2, "{validation}");
    for dir in ["user", ".cac"] {
        assert!(
            files.contains(&root.join(dir).join("settings.json").canonicalize().unwrap()),
            "{validation}"
        );
    }
}
