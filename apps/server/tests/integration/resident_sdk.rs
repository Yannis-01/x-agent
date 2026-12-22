//! Independent applications use the public SDK and the shipped host, with no service installation.
use codeagent_sdk::{
    ConnectionMode, ResidentOptions, connect_or_start_resident_with_options, connect_with,
};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
const HOST: &str = env!("CARGO_BIN_EXE_codeagent");
fn options(dir: &Path) -> ResidentOptions {
    ResidentOptions::new(HOST.into(), dir.into())
}
fn stop(dir: &Path) -> bool {
    Command::new(HOST)
        .arg("resident-stop")
        .arg("--data-dir")
        .arg(dir)
        .status()
        .is_ok_and(|s| s.success())
}
struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = stop(&self.0);
        }
    }
}

/// `--exact` name of a test in this file, whether it builds alone or as a module of `integration`.
fn exact_test_name(name: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_owned(),
    }
}

#[tokio::test]
async fn client_process() {
    if std::env::var_os("CODEAGENT_TEST_RESIDENT_RESULT").is_none() {
        return;
    }
    if std::env::var_os("CODEAGENT_TEST_RESIDENT_EXPORT").is_some() {
        let c = codeagent_sdk::ensure_resident_connection().await.unwrap();
        assert!(!format!("{c:?}").contains(c.expose_token()));
        println!(
            "{}",
            serde_json::json!({"url":c.url(),"token":c.expose_token(),"expires_at":c.expires_at()})
        );
        return;
    }
    let shared = codeagent_sdk::connect().await.unwrap();
    let health = shared.client.global_health().await.unwrap();
    shared.close().await.unwrap();
    assert!(health.data.unwrap().healthy);
    let url = health.request.uri().authority().unwrap().to_string();
    std::fs::write(
        std::env::var_os("CODEAGENT_TEST_RESIDENT_RESULT").unwrap(),
        url,
    )
    .unwrap();
}

#[tokio::test]
async fn concurrent_apps_start_share_detach_and_restart() {
    let tmp = tempfile::tempdir().unwrap();
    // Place the app and the native host together as a deployment would.
    let app_binary = tmp
        .path()
        .join(format!("client{}", std::env::consts::EXE_SUFFIX));
    let host_binary = tmp
        .path()
        .join(format!("codeagent{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(std::env::current_exe().unwrap(), &app_binary).unwrap();
    std::fs::copy(HOST, host_binary).unwrap();
    let user_dirs = [
        ("HOME", tmp.path().join("home")),
        ("USERPROFILE", tmp.path().join("home")),
    ];
    let dir = tmp.path().join("home/.cac");
    let _cleanup = Cleanup(dir.clone());
    let app = |name: &str| {
        let workspace = tmp.path().join(format!("project-{name}"));
        std::fs::create_dir(&workspace).unwrap();
        let mut cmd = Command::new(&app_binary);
        cmd.args(["--exact", exact_test_name("client_process").as_str()])
            .current_dir(workspace)
            .envs(user_dirs.iter().cloned())
            .env_remove("CODEAGENT_BINARY_PATH")
            .env_remove("CODEAGENT3_CONFIG_DIR")
            .env_remove("CODEAGENT3_SETTINGS_DIR")
            .env_remove("CODEAGENT3_FLAG_SETTINGS_PATH")
            .env_remove("CODEAGENT_RUNTIME_DIR")
            .env_remove("CODEAGENT_RUNTIME_ALL_DIR")
            .env("CODEAGENT_TEST_RESIDENT_RESULT", tmp.path().join(name));
        if name == "b" {
            cmd.arg("--nocapture")
                .env("CODEAGENT_TEST_RESIDENT_EXPORT", "1")
                .stdout(Stdio::piped());
        }
        cmd.spawn().unwrap()
    };
    let mut first = app("a");
    let second = app("b");
    let a = first.wait().unwrap();
    let b = second.wait_with_output().unwrap();
    assert!(a.success() && b.status.success());
    let addr = std::fs::read_to_string(tmp.path().join("a")).unwrap();
    let exported: serde_json::Value = std::str::from_utf8(&b.stdout)
        .unwrap()
        .lines()
        .find_map(|line| serde_json::from_str(line).ok())
        .unwrap();
    assert_eq!(exported["url"].as_str().unwrap(), format!("http://{addr}"));
    assert!(
        exported["expires_at"].as_u64().unwrap()
            > std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
    );
    let mut options_from_cli = codeagent_sdk::ClientOptions::new(
        exported["url"].as_str().unwrap(),
        codeagent_sdk::sdk_app_id(),
        codeagent_sdk::sdk_api_key(),
    );
    options_from_cli.auth_token = Some(exported["token"].as_str().unwrap().into());
    let external = connect_with(ConnectionMode::Attach(options_from_cli))
        .await
        .unwrap();
    assert!(
        external
            .client
            .global_health()
            .await
            .unwrap()
            .data
            .unwrap()
            .healthy
    );
    external.close().await.unwrap();
    assert!(!dir.join("service-registration-v1.sha256").exists());
    // Both original client processes are gone; an independent application can still attach.
    let shared = connect_with(ConnectionMode::Shared(options(&dir)))
        .await
        .unwrap();
    assert!(
        shared
            .client
            .global_health()
            .await
            .unwrap()
            .data
            .unwrap()
            .healthy
    );
    shared.close().await.unwrap();
    let client = connect_or_start_resident_with_options(options(&dir))
        .await
        .unwrap();
    let health = client.global_health().await.unwrap();
    assert!(health.data.unwrap().healthy);
    assert_eq!(health.request.uri().authority().unwrap().as_str(), addr);
    // A business grant cannot stop the host, including through the existing v1 control route.
    let rewrite = client
        .interceptors()
        .request
        .r#use(std::sync::Arc::new(move |mut request| {
            *request.uri_mut() = format!("http://{addr}/api/v1/status/stop").parse().unwrap();
            *request.method_mut() = "POST".parse().unwrap();
            request
                .headers_mut()
                .insert("content-type", "application/json".parse().unwrap());
            *request.body_mut() = br#"{"confirm":true}"#.as_slice().into();
            Ok(request)
        }));
    let rejected = client.global_health().await.unwrap();
    assert_eq!(rejected.response.status().as_u16(), 403);
    client.interceptors().request.eject(rewrite);
    assert!(client.global_health().await.unwrap().data.unwrap().healthy);
    let mut default_stop = Command::new(HOST);
    default_stop
        .arg("resident-stop")
        .current_dir(tmp.path())
        .envs(user_dirs.iter().cloned());
    assert!(default_stop.status().unwrap().success());
    assert!(!read_grant(&dir).status.success());
    assert!(
        connect_or_start_resident_with_options(options(&dir))
            .await
            .is_err()
    );
    let started = Command::new(HOST)
        .args(["host", "start", "--data-dir"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let new = connect_or_start_resident_with_options(options(&dir))
        .await
        .unwrap();
    assert!(new.global_health().await.unwrap().data.unwrap().healthy);
    // The old device token is scoped to its original service run.
    assert!(
        client
            .global_health()
            .await
            .map_or(true, |r| r.error.is_some())
    );
}

#[tokio::test]
async fn resident_picker_can_read_default_model_only_as_native_client() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let _cleanup = Cleanup(data.clone());
    let opts = codeagent_sdk::resident_client_options(options(&data))
        .await
        .unwrap();
    let client = codeagent_sdk::v1::create_code_agent_client_fetch(opts)
        .await
        .unwrap();
    let preference = || client.get("/preferences/default-model", None, None);
    assert_eq!(preference().await.unwrap().status().as_u16(), 200);

    // Browser requests cannot borrow the native exception with the same grant.
    client
        .interceptors()
        .request
        .r#use(std::sync::Arc::new(|mut req| {
            req.headers_mut()
                .insert("sec-fetch-mode", "cors".parse().unwrap());
            Ok(req)
        }));
    assert_eq!(preference().await.unwrap().status().as_u16(), 403);
}

#[tokio::test]
async fn resident_catalog_and_session_selection_share_only_the_trusted_project() {
    use codeagent_sdk::types::responses::config::ProviderConfigProvidersResult;
    use serde_json::{from_value, json};

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let data = home.join(".cac");
    let project = temp.path().join("project");
    let directory = project.to_str().unwrap();
    let _cleanup = Cleanup(data.clone());
    let settings = |dir: &Path, file: &str, provider: &str, model: &str| {
        std::fs::create_dir_all(dir).unwrap();
        let doc = json!({"enterprise":{"providers":{(provider):{
            "apiBaseUrl":"https://127.0.0.1:1/v1", "apiKey":"test-only",
            "protocol":"openai", "mainModel":model
        }}}});
        std::fs::write(dir.join(file), doc.to_string()).unwrap();
    };
    settings(&data, "settings.json", "first", "model-a");
    settings(
        &project.join(".cac"),
        "settings.local.json",
        "second",
        "model-b",
    );
    let start = || {
        let result = Command::new(HOST)
            .args(["host", "start", "--data-dir"])
            .arg(&data)
            .current_dir(temp.path())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("CODEAGENT3_CONFIG_DIR", &data)
            .env_remove("CODEAGENT3_SETTINGS_DIR")
            .env_remove("CODEAGENT3_FLAG_SETTINGS_PATH")
            .output()
            .unwrap();
        assert!(result.status.success(), "resident startup failed");
    };
    start();
    let client = connect_or_start_resident_with_options(options(&data))
        .await
        .unwrap();
    let query = from_value(json!({"directory":directory,"refresh":true})).unwrap();
    let catalog = || client.config_providers(Some(&query));
    let assert_user_only = |result: ProviderConfigProvidersResult| {
        assert!(
            result
                .providers
                .iter()
                .any(|p| p.id == "first" && p.models.contains_key("model-a"))
        );
        assert!(!result.providers.iter().any(|p| p.id == "second"));
        assert!(!result.default.contains_key("second"));
    };
    // No selector, then an existing directory with no workspace registration.
    assert_user_only(client.config_providers(None).await.unwrap().data.unwrap());
    assert_user_only(catalog().await.unwrap().data.unwrap());
    let create = from_value(json!({"directory":directory})).unwrap();
    let user_choice = json!({"model":{"providerID":"first","id":"model-a"}});
    let user_session = client
        .session_create(Some(&create), &from_value(user_choice.clone()).unwrap())
        .await
        .unwrap()
        .data
        .unwrap();
    assert_eq!(user_session.model.unwrap().id, "model-a");
    let registered = client
        .workspaces_create(&from_value(json!({"cwd":directory})).unwrap())
        .await
        .unwrap();
    let id = registered.data.unwrap().id;
    let by_id = from_value(json!({"workspace":id})).unwrap();
    let by_both = from_value(json!({"workspace":id,"directory":directory})).unwrap();
    let bound = from_value(json!({"workspace":id,"directory":directory})).unwrap();
    let choice = json!({"model":{"providerID":"second","id":"model-b"}});
    let create_project = from_value(choice.clone()).unwrap();
    assert_user_only(catalog().await.unwrap().data.unwrap());
    let restricted = client.config_providers(Some(&by_id)).await.unwrap();
    assert_user_only(restricted.data.unwrap());
    let trust =
        |trusted: bool| from_value(json!({"directory":directory,"trusted":trusted})).unwrap();
    client
        .workspaces_trust_update(&trust(true))
        .await
        .unwrap()
        .data
        .unwrap();
    // Create before querying the trusted catalog: the ID must work without a warm snapshot.
    let bound_session = client
        .session_create(Some(&bound), &create_project)
        .await
        .unwrap()
        .data
        .unwrap();
    assert_eq!(bound_session.model.unwrap().id, "model-b");
    for selector in [&query, &by_id, &by_both] {
        let result = client.config_providers(Some(selector)).await.unwrap();
        let rows = result.data.unwrap().providers;
        for (provider, model) in [("first", "model-a"), ("second", "model-b")] {
            assert!(
                rows.iter()
                    .any(|p| p.id == provider && p.models.contains_key(model))
            );
        }
    }
    let browser = client
        .interceptors()
        .request
        .r#use(std::sync::Arc::new(|mut req| {
            req.headers_mut()
                .insert("sec-fetch-mode", "cors".parse().unwrap());
            Ok(req)
        }));
    assert!(!catalog().await.unwrap().response.status().is_success());
    let denied = client.config_providers(Some(&by_id)).await.unwrap();
    assert_eq!(denied.response.status().as_u16(), 403);
    assert_eq!(
        client
            .config_providers(None)
            .await
            .unwrap()
            .response
            .status()
            .as_u16(),
        403
    );
    let update = from_value(choice.clone()).unwrap();
    // An ordinary request with the very same credential cannot borrow native access.
    assert!(
        client
            .session_update(&user_session.id, None, &update)
            .await
            .unwrap()
            .response
            .status()
            .is_client_error()
    );
    client.interceptors().request.eject(browser);
    let changed = client
        .session_update(&user_session.id, None, &update)
        .await
        .unwrap()
        .data
        .unwrap();
    assert_eq!(changed.model.unwrap().id, "model-b");
    let restore = from_value(user_choice).unwrap();
    client
        .session_update(&user_session.id, None, &restore)
        .await
        .unwrap()
        .data
        .unwrap();
    let session = client
        .session_create(Some(&create), &from_value(choice.clone()).unwrap())
        .await
        .unwrap()
        .data
        .unwrap();
    assert_eq!(session.model.unwrap().id, "model-b");
    for (provider, model) in [("first", "model-a"), ("second", "model-b")] {
        let update = from_value(json!({"model":{"providerID":provider,"id":model}})).unwrap();
        for session_id in [&session.id, &bound_session.id] {
            let changed = client
                .session_update(session_id, None, &update)
                .await
                .unwrap()
                .data
                .unwrap();
            assert_eq!(changed.model.unwrap().id, model);
        }
    }
    let provider = |path| {
        let settings: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        settings["provider"].clone()
    };
    assert_eq!(provider(data.join("settings.json")), "first");
    assert_eq!(provider(project.join(".cac/settings.local.json")), "second");
    let other = temp.path().join("other");
    std::fs::create_dir(&other).unwrap();
    client
        .workspaces_create(&from_value(json!({"cwd":other})).unwrap())
        .await
        .unwrap()
        .data
        .unwrap();
    client
        .workspaces_trust_update(&from_value(json!({"directory":other,"trusted":true})).unwrap())
        .await
        .unwrap()
        .data
        .unwrap();
    let other_query = from_value(json!({"directory":other})).unwrap();
    let mismatch = from_value(json!({"directory":other,"workspace":id})).unwrap();
    let conflict = client.config_providers(Some(&mismatch)).await.unwrap();
    assert_eq!(conflict.response.status().as_u16(), 404);
    assert_user_only(
        client
            .config_providers(Some(&other_query))
            .await
            .unwrap()
            .data
            .unwrap(),
    );
    assert_user_only(client.config_providers(None).await.unwrap().data.unwrap());
    drop(client);
    assert!(stop(&data));
    start();
    let client = connect_or_start_resident_with_options(options(&data))
        .await
        .unwrap();
    let restored = client
        .session_get(&session.id, None)
        .await
        .unwrap()
        .data
        .unwrap();
    assert_eq!(restored.model.unwrap().id, "model-b");
    let restored_catalog = client.config_providers(Some(&by_id)).await.unwrap();
    assert!(
        restored_catalog
            .data
            .unwrap()
            .providers
            .iter()
            .any(|p| p.models.contains_key("model-b"))
    );
    client
        .workspaces_trust_update(&trust(false))
        .await
        .unwrap()
        .data
        .unwrap();
    let restricted = client.config_providers(Some(&by_id)).await.unwrap();
    assert_user_only(restricted.data.unwrap());
    let rejected = client
        .session_create(Some(&bound), &create_project)
        .await
        .unwrap();
    assert_eq!(rejected.response.status().as_u16(), 400);
    assert_user_only(
        client
            .config_providers(Some(&query))
            .await
            .unwrap()
            .data
            .unwrap(),
    );
    let user_choice = from_value(json!({"model":{"providerID":"first","id":"model-a"}})).unwrap();
    let changed = client
        .session_update(&session.id, None, &user_choice)
        .await
        .unwrap()
        .data
        .unwrap();
    assert_eq!(changed.model.unwrap().id, "model-a");
    assert_eq!(provider(project.join(".cac/settings.local.json")), "second");
    // Persisted metadata cannot authorize a new selection after revocation.
    let update = from_value(choice).unwrap();
    assert!(
        client
            .session_update(&session.id, None, &update)
            .await
            .unwrap()
            .response
            .status()
            .is_client_error()
    );
}

#[test]
fn helper_rejects_a_credential_dump_to_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let capture = tempfile::NamedTempFile::new().unwrap();
    let result = Command::new(HOST)
        .arg("resident-connect")
        .arg("--data-dir")
        .arg(tmp.path().join("new"))
        .stdout(capture.reopen().unwrap())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!result.success());
    assert_eq!(capture.as_file().metadata().unwrap().len(), 0);
    assert!(!tmp.path().join("new").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn resident_rejects_an_invalid_device_token_over_loopback_http() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let _cleanup = Cleanup(data.clone());
    let live = connect_or_start_resident_with_options(options(&data))
        .await
        .unwrap();
    let health = live.global_health().await.unwrap();
    let address = health.request.uri().authority().unwrap().as_str();
    assert_eq!(health.request.uri().scheme_str(), Some("http"));
    // Use the real host address with a valid-shaped but unissued token.
    let helper = tmp.path().join("wrong-host");
    let reply = serde_json::json!({"protocol":1,"instance_id":"1".repeat(64),"address":address,"token":"0".repeat(64),"expiry":u64::MAX});
    std::fs::write(&helper, format!("#!/bin/sh\nprintf '%s' '{reply}'\n")).unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let err = connect_or_start_resident_with_options(ResidentOptions::new(helper, data)).await;
    assert!(matches!(
        err,
        Err(codeagent_sdk::ResidentError::Unauthorized)
    ));
}

#[tokio::test]
async fn invalid_system_registration_never_falls_back_to_a_detached_host() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("service-registration-v1.sha256"),
        b"invalid",
    )
    .unwrap();
    assert!(matches!(
        connect_or_start_resident_with_options(options(tmp.path())).await,
        Err(codeagent_sdk::ResidentError::Discovery)
    ));
    assert!(!tmp.path().join("service.lock").exists());
    assert!(!tmp.path().join("resident-v1.bin").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn shared_directory_cannot_be_used_for_a_new_user_identity() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        connect_or_start_resident_with_options(options(tmp.path())).await,
        Err(codeagent_sdk::ResidentError::Discovery)
    ));
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

fn read_grant(data: &Path) -> std::process::Output {
    Command::new(HOST)
        .arg("resident-refresh")
        .arg("--data-dir")
        .arg(data)
        .output()
        .unwrap()
}

fn start_resident_at(data: &Path, address: &str) -> (std::process::Child, serde_json::Value) {
    use std::time::{Duration, Instant};
    // This fixture explicitly starts an owner; automatic discovery cannot clear UserStop.
    codeagent_plugin_updates_and_operations::shared_host::HostOperation::acquire(
        data,
        Duration::from_secs(5),
    )
    .unwrap()
    .set_running(true, None)
    .unwrap();
    let mut host = Command::new(HOST)
        .arg("resident-run")
        .arg("--data-dir")
        .arg(data.canonicalize().unwrap())
        .args(["--bind", address])
        .current_dir(data)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let old = loop {
        let result = read_grant(data);
        if result.status.success() {
            break serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap();
        }
        assert!(host.try_wait().unwrap().is_none());
        if start.elapsed() > Duration::from_secs(15) {
            host.kill().unwrap();
            host.wait().unwrap();
            panic!("host did not publish discovery");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    (host, old)
}

#[tokio::test]
async fn resident_connect_times_out_while_another_process_holds_the_lifecycle_lock() {
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let lock = std::fs::File::create_new(dir.path().join("service-lifecycle.lock")).unwrap();
    lock.lock().unwrap();

    let mut command = tokio::process::Command::new(HOST);
    command
        .arg("resident-connect")
        .arg("--data-dir")
        .arg(dir.path())
        .args(["--timeout-ms", "100"])
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("resident-connect must time out while the lifecycle lock is held")
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<String>(&output.stdout).unwrap(),
        "timeout"
    );
    assert!(!dir.path().join("service.lock").exists());
}

#[tokio::test]
async fn reconnect_after_killed_host_ignores_stale_discovery() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let _cleanup = Cleanup(data.clone());
    // Provision the data directory, then run a host for which the test owns a Child handle.
    drop(
        connect_or_start_resident_with_options(options(&data))
            .await
            .unwrap(),
    );
    assert!(stop(&data));
    let (mut host, old) = start_resident_at(&data, "127.0.0.1:0");
    host.kill().unwrap();
    host.wait().unwrap();
    assert!(data.join("service.lock").exists() && data.join("resident-v1.bin").exists());
    let new = connect_or_start_resident_with_options(options(&data))
        .await
        .unwrap();
    assert!(new.global_health().await.unwrap().data.unwrap().healthy);
    let fresh = read_grant(&data);
    assert!(fresh.status.success());
    let record: serde_json::Value = serde_json::from_slice(&fresh.stdout).unwrap();
    assert_ne!(record["instance_id"], old["instance_id"]);
}

#[cfg(unix)]
#[tokio::test]
async fn same_address_refresh_cannot_cross_service_runs() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let _cleanup = Cleanup(data.clone());
    drop(
        connect_or_start_resident_with_options(options(&data))
            .await
            .unwrap(),
    );
    // Forward a real credential through a pipe. Shorten only the advertised
    // expiry so every SDK request exercises the refresh path without a sleep.
    let helper = tmp.path().join("broker");
    std::os::unix::fs::symlink(HOST, tmp.path().join("core")).unwrap();
    std::fs::write(
        &helper,
        r#"#!/bin/sh
dir=$(dirname "$0")
expiry=$(($(date +%s) + 5))
"$dir/core" resident-refresh --data-dir "$3" | sed "s/\"expiry\":[0-9]*/\"expiry\":$expiry/"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let client = connect_or_start_resident_with_options(ResidentOptions::new(helper, data.clone()))
        .await
        .unwrap();
    assert!(client.global_health().await.unwrap().data.unwrap().healthy);
    let old = read_grant(&data);
    let record: serde_json::Value = serde_json::from_slice(&old.stdout).unwrap();
    assert!(stop(&data));
    let (mut replacement, fresh) = start_resident_at(&data, record["address"].as_str().unwrap());
    assert_ne!(record["instance_id"], fresh["instance_id"]);
    let failed = client.global_health().await.unwrap_err();
    assert!(
        matches!(failed,codeagent_sdk::SdkError::Transport(ref cause) if matches!(cause.downcast_ref(),Some(codeagent_sdk::ResidentError::Authentication)))
    );
    assert!(stop(&data));
    assert!(replacement.wait().unwrap().success());
}

#[cfg(unix)]
#[tokio::test]
async fn sdk_passes_custom_startup_budget_and_preserves_helper_timeout() {
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    let tmp = tempfile::tempdir().unwrap();
    let helper = tmp.path().join("broker");
    std::fs::write(&helper,"#!/bin/sh\n[ \"$4\" = --timeout-ms ] && [ \"$5\" = 90000 ] || exit 1\nprintf '\"timeout\"'\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut opts = ResidentOptions::new(helper, tmp.path().into());
    opts.startup_timeout = Duration::from_secs(90);
    assert!(matches!(
        connect_or_start_resident_with_options(opts).await,
        Err(codeagent_sdk::ResidentError::Timeout)
    ));
}

/// SDV: The new SDK launcher keeps standalone storage separate from a stopped shared owner.
#[tokio::test]
async fn sdv_standalone_sdk_owns_only_its_private_child() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().canonicalize().unwrap();
    assert!(
        Command::new(HOST)
            .args(["stop", "--data-dir"])
            .arg(&data)
            .output()
            .unwrap()
            .status
            .success()
    );
    let prior = std::fs::read(data.join("lifecycle.json")).unwrap();
    let mut options = codeagent_sdk::ServerOptions::new(&data, &data);
    options.binary_path = Some(HOST.into());
    options.timeout_ms = Some(30000);
    let child = connect_with(ConnectionMode::Standalone(options))
        .await
        .unwrap();
    assert!(
        child
            .client
            .global_health()
            .await
            .unwrap()
            .data
            .unwrap()
            .healthy
    );
    child.close().await.unwrap();
    assert_eq!(prior, std::fs::read(data.join("lifecycle.json")).unwrap());
    assert!(!data.join("resident-v1.bin").exists());
    assert!(!data.join("db/codeagent.sqlite").exists());
    let dir = std::fs::read_dir(data.join("runs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(!dir.join("lifecycle.json").exists());
    let owner = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("service.lock"))
        .unwrap();
    owner.try_lock().unwrap();
}

/// SDV: Opt-in idle shutdown releases the owner without persisting UserStop.
#[tokio::test]
async fn sdv_idle_policy_is_live_and_never_disables_demand_start() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let _cleanup = Cleanup(data.clone());
    let client = connect_or_start_resident_with_options(options(&data))
        .await
        .unwrap();
    assert!(client.global_health().await.unwrap().data.unwrap().healthy);
    drop(client);
    let grant = read_grant(&data);
    assert!(grant.status.success());
    let grant: serde_json::Value = serde_json::from_slice(&grant.stdout).unwrap();
    std::fs::write(
        data.join("host.json"),
        r#"{"host":{"idle_grace_seconds":0}}"#,
    )
    .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(read_grant(&data).status.success());
    std::fs::write(
        data.join("host.json"),
        r#"{"host":{"idle_exit_enabled":true,"idle_grace_seconds":0}}"#,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = codeagent_plugin_updates_and_operations::shared_host::status(&data).unwrap();
        assert!(status.control.desired_running);
        if !status.running {
            break;
        }
        assert!(Instant::now() < deadline, "idle host did not exit");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    std::fs::write(data.join("host.json"), "{}").unwrap();
    let next = connect_or_start_resident_with_options(options(&data))
        .await
        .unwrap();
    assert!(next.global_health().await.unwrap().data.unwrap().healthy);
    let current: serde_json::Value = serde_json::from_slice(&read_grant(&data).stdout).unwrap();
    assert_ne!(grant["instance_id"], current["instance_id"]);
}

/// SDV: An explicit restart hands off the same data root without UserStop.
#[tokio::test]
async fn sdv_restart_reuses_durable_endpoint_and_changes_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let _cleanup = Cleanup(data.clone());
    let client = connect_or_start_resident_with_options(options(&data))
        .await
        .unwrap();
    let old: serde_json::Value = serde_json::from_slice(&read_grant(&data).stdout).unwrap();
    let reply = Command::new(HOST)
        .args(["host", "restart", "--data-dir"])
        .arg(&data)
        .output()
        .unwrap();
    assert!(
        reply.status.success(),
        "{}",
        String::from_utf8_lossy(&reply.stderr)
    );
    let view: serde_json::Value = serde_json::from_slice(&reply.stdout).unwrap();
    assert_eq!(view["desired_running"], true);
    assert_eq!(view["installed_version"], view["running_version"]);
    let current: serde_json::Value = serde_json::from_slice(&read_grant(&data).stdout).unwrap();
    assert_eq!(old["address"], current["address"]);
    assert_ne!(old["instance_id"], current["instance_id"]);
    drop(client);
}
