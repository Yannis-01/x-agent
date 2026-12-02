use super::{Client, CreateSession, SessionId, TcpListener, Terminal, timeout};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::get};
use core_bootstrap::LocalService;
use core_sdk::feature_flags::{ClientFeatureFlags, ClientType};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{process::Command, sync::oneshot, time::sleep};

const ISOLATED_HOME: &str = "CODEAGENT_TUI_FLAG_TEST_HOME";
const DEVICE_TOKEN: &str = "terminal-token";
const PROJECT_KEY: &str = "terminal-project";
const WAIT: Duration = Duration::from_secs(6);

#[tokio::test]
async fn terminal_and_core_refresh_independently_and_share_the_disk_cache() {
    if let Some(home) = env::var_os(ISOLATED_HOME) {
        run_core_and_terminal(Path::new(&home)).await;
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let fixture = Arc::new(FlagHub {
        terminal_ready: home.join("terminal-ready"),
        versions: AtomicUsize::new(0),
        configurations: AtomicUsize::new(0),
    });
    let rules = Router::new()
        .route("/ff/config/version", get(version))
        .route("/ff/config", get(configuration))
        .with_state(fixture.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let backend = tokio::spawn(async move { axum::serve(listener, rules).await.unwrap() });

    let output = timeout(
        Duration::from_secs(30),
        Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "feature_flags::terminal_and_core_refresh_independently_and_share_the_disk_cache",
            ])
            .env(ISOLATED_HOME, &home)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("FF_API_BASE_URL", endpoint)
            .env("FF_SDK_KEY", PROJECT_KEY)
            .env("CODEAGENT3_ENTRYPOINT", "cli3.x")
            .env_remove("CODEAGENT3_INTERNAL_FC_OVERRIDES")
            .env_remove("CODEAGENT3_X_AUTH_TOKEN")
            .env_remove("CODEAGENT3_SESSION_ACCESS_TOKEN")
            .env_remove("CODEAGENT3_WEBSOCKET_AUTH_FILE_DESCRIPTOR")
            .env_remove("GITHUB_ACTIONS")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fixture.versions.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.configurations.load(Ordering::SeqCst), 2);
    backend.abort();
}

struct FlagHub {
    terminal_ready: PathBuf,
    versions: AtomicUsize,
    configurations: AtomicUsize,
}

async fn version(State(fixture): State<Arc<FlagHub>>, headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers["authorization"], format!("Bearer {PROJECT_KEY}"));
    let request = fixture.versions.fetch_add(1, Ordering::SeqCst) + 1;
    if request == 2 {
        timeout(WAIT, async {
            while !fixture.terminal_ready.is_file() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("terminal must subscribe while the remote refresh is pending");
    }
    Json(json!({"data": request}))
}

async fn configuration(State(fixture): State<Arc<FlagHub>>, headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers["authorization"], format!("Bearer {PROJECT_KEY}"));
    let version = fixture.configurations.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({"data": {
        "version": version,
        "features": {
            "local_snapshot": {
                "defaultValue": "false", "valueType": "boolean",
                "rules": if version == 1 { vec![] } else { vec![json!({
                    "kind": "force", "value": "true", "enabled": true,
                    "conditions": [
                        {"attribute": "client_type", "operator": "=", "value": "cli"},
                        {"attribute": "session_id", "operator": "=", "value": "session-flag-cache"}
                    ]
                })] }
            }
        },
        "savedGroups": {},
        "experiments": {}
    }}))
}

async fn run_core_and_terminal(home: &Path) {
    let cache = home.join(".cac").join("feature-flag-cache.json");
    let service = LocalService::open(
        &home.join("core"),
        "127.0.0.1:0".parse().unwrap(),
        DEVICE_TOKEN,
    )
    .await
    .unwrap();
    let flags = service.feature_flags().unwrap();
    let mut snapshots = flags.subscribe();
    timeout(WAIT, snapshots.changed()).await.unwrap().unwrap();
    assert_eq!(*snapshots.borrow_and_update(), 1);
    let read_cache = || serde_json::from_slice::<Value>(&fs::read(&cache).unwrap()).unwrap();
    assert_eq!(read_cache()["version"], 1);

    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let core = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    let client = Client::connect(address, Some(DEVICE_TOKEN)).await.unwrap();
    let session: SessionId = client
        .create_session(&CreateSession {
            request_id: "flag-cache".into(),
            idempotency_key: "flag-cache-session".into(),
            workspace_id: "workspace-local".into(),
            title: "FlagHub cache".into(),
            config_profile: "config-default".into(),
        })
        .await
        .unwrap()
        .session_id
        .into();

    let mut terminal = Terminal::start(address, session.as_str());
    terminal.read("已订阅。").await;
    assert_eq!(read_cache()["version"], 1);
    fs::write(home.join("terminal-ready"), []).unwrap();

    timeout(WAIT, async {
        while read_cache()["version"] != 2 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("terminal must publish its refreshed cache");
    terminal.send("/quit");
    let exit = tokio::task::spawn_blocking(move || terminal.child.wait().unwrap());
    assert!(timeout(WAIT, exit).await.unwrap().unwrap().success());

    assert!(!snapshots.has_changed().unwrap());
    let context = [("session_id".into(), json!(session.as_str()))]
        .into_iter()
        .collect();
    assert!(!flags.get_feature_value_with("local_snapshot", false, &context));

    let cached = ClientFeatureFlags::start(ClientType::Cli, "terminal-fixture");
    let repeated = ClientFeatureFlags::start(ClientType::Cli, "terminal-fixture");
    assert!(!repeated.is_on("local_snapshot"));
    cached.set_session(&session);
    assert!(
        repeated.is_on("local_snapshot"),
        "startup must reuse the client's process state"
    );
    let mut revision = repeated.subscribe();
    revision.changed().await.unwrap();
    cached.shutdown().await;
    assert!(!revision.has_changed().unwrap());
    assert!(repeated.is_on("local_snapshot"));
    repeated.shutdown().await;
    assert!(revision.changed().await.is_err());

    stop.send(()).unwrap();
    timeout(WAIT, core).await.unwrap().unwrap().unwrap();
    assert!(!flags.is_active());
}
