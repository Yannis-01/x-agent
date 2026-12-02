//! Exercise production Core assembly against the FlagHub wire contract.

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Uri},
    routing::get,
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use core_bootstrap::{LocalService, ReasonCode, StatusFile};
use core_contracts::{
    feature_flags::{FeatureSource, OverrideLevel},
    identity::AccountIdentity,
};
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
const FIRST_ACCOUNT_TOKEN: &str = "first-account-token-fixture";
const SECOND_ACCOUNT_TOKEN: &str = "second-account-token-fixture";
const CACHE_PATH: &str = ".cac/feature-flag-cache.json";
const PRODUCT_VERSION: &str = match option_env!("CODEAGENT3_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

#[tokio::test]
async fn feature_flags_follow_core_startup_and_account_changes() {
    run_acceptance(
        "feature_flags_follow_core_startup_and_account_changes",
        ProcessOverrides::Valid,
    )
    .await;
}

/// Malformed override JSON is discarded as a whole; every key falls back to the remote default.
#[tokio::test]
async fn invalid_process_overrides_fall_back_to_remote_defaults() {
    run_acceptance(
        "invalid_process_overrides_fall_back_to_remote_defaults",
        ProcessOverrides::Invalid,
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

async fn run_acceptance(test_name: &str, overrides: ProcessOverrides) {
    if let Some(dir) = env::var_os(TEST_DIR) {
        run_core(&PathBuf::from(dir), ProcessOverrides::from_env()).await;
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let cache = dir.join(CACHE_PATH);
    fs::create_dir(cache.parent().unwrap()).unwrap();
    let mut previous = targeted_flags("Old");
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

    let use_project_key = option_env!("FF_SDK_KEY").is_some_and(|key| !key.is_empty());
    let fixture = Arc::new(Fixture {
        use_project_key,
        first_request: dir.join("old-request-arrived"),
        release_new_request: dir.join("release-new-request"),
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
        .env("CODEAGENT3_X_AUTH_TOKEN", FIRST_ACCOUNT_TOKEN)
        .env("CODEAGENT3_INTERNAL_FC_OVERRIDES", overrides.json());
    if use_project_key {
        // Override a build-time key with a fixture key when the project authentication path is active.
        child.env("FF_SDK_KEY", "acceptance-project");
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
    assert_eq!(
        *fixture.requests.lock().unwrap(),
        ["/ff/config/version", "/ff/config/version", "/ff/config"]
    );
    let saved: Value = serde_json::from_slice(&fs::read(cache).unwrap()).unwrap();
    assert_eq!(saved["version"], 9);
    assert_eq!(
        saved["features"]["department_targeted"]["rules"][0]["conditions"][0]["value"],
        "New/"
    );
    fake.abort();
    assert!(fake.await.unwrap_err().is_cancelled());
}

struct Fixture {
    use_project_key: bool,
    first_request: PathBuf,
    release_new_request: PathBuf,
    requests: Mutex<Vec<String>>,
}

impl Fixture {
    fn observe(&self, uri: &Uri, headers: &HeaderMap) -> usize {
        let mut requests = self.requests.lock().unwrap();
        if self.use_project_key {
            assert_eq!(headers["authorization"], "Bearer acceptance-project");
            assert!(!headers.contains_key("x-auth-token"));
        } else {
            let token = if requests.is_empty() {
                FIRST_ACCOUNT_TOKEN
            } else {
                SECOND_ACCOUNT_TOKEN
            };
            assert_eq!(headers["x-auth-token"], token);
            assert!(!headers.contains_key("authorization"));
        }
        requests.push(uri.to_string());
        requests.len()
    }
}

async fn version(State(fixture): State<Arc<Fixture>>, uri: Uri, headers: HeaderMap) -> Json<Value> {
    if fixture.observe(&uri, &headers) == 1 {
        fs::write(&fixture.first_request, []).unwrap();
        // The previous identity's request cannot complete.
        std::future::pending::<()>().await;
    }
    wait_for_file(&fixture.release_new_request).await;
    Json(json!({"data": 9}))
}

async fn config(State(fixture): State<Arc<Fixture>>, uri: Uri, headers: HeaderMap) -> Json<Value> {
    fixture.observe(&uri, &headers);
    Json(json!({"data": targeted_flags("New")}))
}

fn targeted_flags(department: &str) -> Value {
    json!({
        "version": 9,
        "features": {
            "department_targeted": {"defaultValue": "false", "valueType": "boolean", "rules": [{
                "kind": "force", "value": "true", "enabled": true,
                "conditions": [{"attribute": "department", "operator": "belongs", "value": format!("{department}/")}]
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

async fn run_core(dir: &Path, overrides: ProcessOverrides) {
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
    assert!(flags.is_on("department_targeted"));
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

    let accounts = service.account_identity_publisher().unwrap();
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

    wait_for_file(&dir.join("old-request-arrived")).await;
    let mut shared_disk = targeted_flags("New");
    shared_disk["lastRefreshAt"] = json!("2026-11-25T10:00:00.001Z");
    shared_disk["features"]["disk_only"] =
        json!({"defaultValue": "true", "valueType": "boolean", "rules": []});
    let next_cache = dir.join(".cac").join("incoming-cache.json");
    fs::write(&next_cache, shared_disk.to_string()).unwrap();
    fs::rename(next_cache, dir.join(CACHE_PATH)).unwrap();
    assert!(!flags.is_on("disk_only"));

    assert!(accounts.publish(AccountIdentity::new(
        "second".into(),
        "New/".into(),
        Some(SECOND_ACCOUNT_TOKEN.into())
    )));
    assert!(!flags.is_on("department_targeted"));
    timeout(Duration::from_secs(2), snapshots.changed())
        .await
        .expect("account rebuild should reload the shared cache while the remote request waits")
        .unwrap();
    assert_eq!(*snapshots.borrow_and_update(), 2);
    assert!(flags.is_on("disk_only"));
    assert!(flags.is_on("department_targeted"));

    fs::write(dir.join("release-new-request"), []).unwrap();
    timeout(Duration::from_secs(2), snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*snapshots.borrow_and_update(), 3);
    assert!(!flags.is_on("disk_only"));
    assert!(flags.is_on("department_targeted"));
    assert_eq!(
        flags.eval_feature("department_targeted").source,
        FeatureSource::Force
    );

    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(snapshots.changed().await.is_err());
    assert!(!flags.is_on("department_targeted"));
    assert!(!accounts.publish(AccountIdentity::default()));
}
