//! Exercise production Core assembly against the FlagHub wire contract.

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Uri},
    routing::get,
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use core_bootstrap::{LocalService, ReasonCode, StatusFile};
use core_contracts::feature_flags::{FeatureSource, OverrideLevel};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::{sleep, timeout},
};

const TEST_DIR: &str = "CODEAGENT_FEATURE_FLAGS_ACCEPTANCE_DIR";
/// Selects the process override payload the child process runs with.
const OVERRIDES_MODE: &str = "CODEAGENT_FEATURE_FLAGS_ACCEPTANCE_OVERRIDES";
const BEARER_TOKEN: &str = "local-fixture-bearer";
const PROJECT_KEY: &str = "acceptance-project";
const CACHE_PATH: &str = ".cac/feature-flag-cache.json";
const PRODUCT_VERSION: &str = match option_env!("CODEAGENT3_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

#[tokio::test]
async fn feature_flags_start_core_with_project_key_and_no_login() {
    run_acceptance(
        "feature_flags_start_core_with_project_key_and_no_login",
        ProcessOverrides::Valid,
        true,
    )
    .await;
}

/// Malformed override JSON is discarded as a whole; every key falls back to the remote default.
#[tokio::test]
async fn invalid_process_overrides_fall_back_to_remote_defaults() {
    run_acceptance(
        "invalid_process_overrides_fall_back_to_remote_defaults",
        ProcessOverrides::Invalid,
        true,
    )
    .await;
}

#[tokio::test]
async fn core_without_project_key_ignores_inherited_login_token() {
    // A product build with an embedded key cannot exercise the missing-key path.
    if option_env!("FF_SDK_KEY").is_some_and(|key| !key.is_empty()) {
        return;
    }
    run_acceptance(
        "core_without_project_key_ignores_inherited_login_token",
        ProcessOverrides::Valid,
        false,
    )
    .await;
}

#[derive(Clone, Copy)]
enum ProcessOverrides {
    Valid,
    Invalid,
}

impl ProcessOverrides {
    fn from_env() -> Self {
        match env::var(OVERRIDES_MODE).as_deref() {
            Ok("invalid") => Self::Invalid,
            _ => Self::Valid,
        }
    }

    fn json(self) -> &'static str {
        match self {
            Self::Valid => r#"{"process_override":false,"structured":{"limit":8}}"#,
            Self::Invalid => r#"{"process_override":false,"structured":{"#,
        }
    }
}

async fn run_acceptance(test_name: &str, overrides: ProcessOverrides, remote_enabled: bool) {
    if let Some(dir) = env::var_os(TEST_DIR) {
        run_core(
            &PathBuf::from(dir),
            ProcessOverrides::from_env(),
            remote_enabled,
        )
        .await;
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let cache = dir.join(CACHE_PATH);
    fs::create_dir(cache.parent().unwrap()).unwrap();
    let mut previous = flag_payload(8);
    previous["lastRefreshAt"] = json!("2026-11-25T10:00:00.000Z");
    fs::write(&cache, previous.to_string()).unwrap();
    fs::write(
        dir.join(".cac.json"),
        json!({
            "enterpriseUserDetailCache": {"w3account": "first", "departmentPath": "Old"}
        })
        .to_string(),
    )
    .unwrap();

    let fixture = Arc::new(Fixture {
        request_arrived: dir.join("flaghub-request-arrived"),
        release_request: dir.join("release-flaghub-request"),
        requests: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route("/ff/config/version", get(version))
        .route("/ff/config", get(config))
        .with_state(fixture.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = format!("http://{}", listener.local_addr().unwrap());
    let fake = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args(["--exact", test_name])
        .env(TEST_DIR, &dir)
        .env(
            OVERRIDES_MODE,
            match overrides {
                ProcessOverrides::Valid => "valid",
                ProcessOverrides::Invalid => "invalid",
            },
        )
        .env("HOME", &dir)
        .env("USERPROFILE", &dir)
        .env("FF_API_BASE_URL", backend)
        .env_remove("FF_ENABLE_AUTO_REFRESH")
        .env("CODEAGENT3_X_AUTH_TOKEN", "legacy-account-token-fixture")
        .env("CODEAGENT3_INTERNAL_FC_OVERRIDES", overrides.json());
    if remote_enabled {
        child.env("FF_SDK_KEY", PROJECT_KEY);
    } else {
        child.env_remove("FF_SDK_KEY");
    }
    let output = tokio::task::spawn_blocking(move || child.output().unwrap())
        .await
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let saved: Value = serde_json::from_slice(&fs::read(cache).unwrap()).unwrap();
    let requests = fixture.requests.lock().unwrap().clone();
    if remote_enabled {
        assert_eq!(requests, ["/ff/config/version", "/ff/config?version=8"]);
        assert_eq!(saved["version"], 9);
    } else {
        assert!(requests.is_empty());
        assert_eq!(saved["version"], 8);
    }
    fake.abort();
    assert!(fake.await.unwrap_err().is_cancelled());
}

struct Fixture {
    request_arrived: PathBuf,
    release_request: PathBuf,
    requests: Mutex<Vec<String>>,
}

impl Fixture {
    fn observe(&self, uri: &Uri, headers: &HeaderMap) {
        self.requests.lock().unwrap().push(uri.to_string());
        assert_eq!(headers["authorization"], format!("Bearer {PROJECT_KEY}"));
        assert!(!headers.contains_key("x-auth-token"));
    }
}

async fn version(State(fixture): State<Arc<Fixture>>, uri: Uri, headers: HeaderMap) -> Json<Value> {
    fixture.observe(&uri, &headers);
    fs::write(&fixture.request_arrived, []).unwrap();
    wait_for_file(&fixture.release_request).await;
    Json(json!({"data": 9}))
}

async fn config(State(fixture): State<Arc<Fixture>>, uri: Uri, headers: HeaderMap) -> Json<Value> {
    fixture.observe(&uri, &headers);
    Json(json!({"data": flag_payload(9)}))
}

fn flag_payload(version: u64) -> Value {
    json!({
        "version": version,
        "features": {
            "remote_update": {"defaultValue": (version == 9).to_string(), "valueType": "boolean", "rules": []},
            "department_targeted": {"defaultValue": "false", "valueType": "boolean", "rules": [{
                "kind": "force", "value": "true", "enabled": true,
                "conditions": [{"attribute": "department", "operator": "belongs", "value": "Old/"}]
            }]},
            "process_override": {"defaultValue": "true", "valueType": "boolean", "rules": []},
            "profile_override": {"defaultValue": "false", "valueType": "boolean", "rules": []},
            "model_targeted": {"defaultValue": "false", "valueType": "boolean", "rules": [{
                "kind": "force", "value": "true", "enabled": true,
                "conditions": [
                    {"attribute": "model_id", "operator": "=", "value": "preview-v1"},
                    {"attribute": "session_id", "operator": "=", "value": "fixture-session"}
                ]
            }]},
            "version_targeted": {"defaultValue": "false", "valueType": "boolean", "rules": [{
                "kind": "force", "value": "true", "enabled": true,
                "conditions": [{"attribute": "cli_version", "operator": "=", "value": PRODUCT_VERSION}]
            }]}
        },
        "savedGroups": {},
        "experiments": {}
    })
}

async fn wait_for_file(path: &Path) {
    timeout(Duration::from_secs(6), async {
        while !path.is_file() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing signal {}", path.display()));
}

async fn run_core(dir: &Path, overrides: ProcessOverrides, remote_enabled: bool) {
    let data = dir.join("core");
    let client_profile =
        Profile::from_yaml("test", "feature_flags: {profile_override: true}").unwrap();
    let service = timeout(
        Duration::from_secs(4),
        LocalService::open_with_profile(
            &data,
            "127.0.0.1:0".parse().unwrap(),
            BEARER_TOKEN,
            &client_profile,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        StatusFile::new(&data).read().unwrap().unwrap().reason_code,
        ReasonCode::Ready
    );
    let flags = service.feature_flags().unwrap();
    let mut snapshots = flags.subscribe();
    snapshots.changed().await.unwrap();
    assert_eq!(*snapshots.borrow_and_update(), 1);
    assert!(!flags.is_on("department_targeted"));
    assert!(!flags.is_on("remote_update"));
    assert!(flags.is_on("profile_override"));
    assert_eq!(
        flags.eval_feature("profile_override").source,
        FeatureSource::Override(OverrideLevel::Remote)
    );
    match overrides {
        ProcessOverrides::Valid => {
            assert!(!flags.is_on("process_override"));
            assert_eq!(
                flags.get_feature_value("structured", Value::Null),
                json!({"limit": 8})
            );
        }
        ProcessOverrides::Invalid => {
            assert!(flags.is_on("process_override"));
            assert_eq!(
                flags.eval_feature("process_override").source,
                FeatureSource::RemoteDefault
            );
            assert_eq!(
                flags.get_feature_value("structured", Value::Null),
                Value::Null
            );
        }
    }
    assert!(!flags.is_on("model_targeted"));
    assert!(
        flags.is_on("version_targeted"),
        "cli_version must match the Core product version"
    );
    assert!(
        flags.get_feature_value_with(
            "model_targeted",
            false,
            &[
                ("session_id".to_owned(), json!("fixture-session")),
                ("model_id".to_owned(), json!("preview-v1")),
            ]
            .into_iter()
            .collect()
        )
    );

    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let response = timeout(Duration::from_secs(3), async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let request = format!(
            "GET /api/v1/status HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {BEARER_TOKEN}\r\nConnection: close\r\n\r\n"
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        response
    }).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap()["status"],
        "ready"
    );

    if remote_enabled {
        wait_for_file(&dir.join("flaghub-request-arrived")).await;
        fs::write(dir.join("release-flaghub-request"), []).unwrap();
        timeout(Duration::from_secs(2), snapshots.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*snapshots.borrow_and_update(), 2);
        assert!(flags.is_on("remote_update"));
    } else {
        assert!(!matches!(
            timeout(Duration::from_millis(250), snapshots.changed()).await,
            Ok(Ok(()))
        ));
        assert!(flags.get_feature_value("unknown", true));
    }
    assert!(!flags.is_on("department_targeted"));

    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(snapshots.changed().await.is_err());
    assert!(!flags.is_on("remote_update"));
}
