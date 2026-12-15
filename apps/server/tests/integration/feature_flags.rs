//! Verify that the default Core can serve local flags without a vendor provider.

use axum::{Router, http::StatusCode};
use configuration_and_feature_flags_contracts::feature_flags::{FeatureSource, OverrideLevel};
use core_bootstrap::{LocalService, ReasonCode, StatusFile};
use serde_json::json;
use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::oneshot, time::timeout};

const TEST_DIRECTORY: &str = "CODEAGENT_BASE_FEATURE_FLAGS_TEST_DIRECTORY";
const SDK_CACHE: &str = ".cac/feature-flag-cache.json";
const CACHED_FLAGS: &str = r#"{"version":8,"features":{"flaghub_only":{"valueType":"boolean","defaultValue":"true","rules":[]}}}"#;

/// `--exact` name of a test in this file, whether it builds alone or as a module of `integration`.
fn exact_test_name(name: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_owned(),
    }
}

#[tokio::test]
async fn base_core_ignores_flaghub_configuration_without_a_provider() {
    if let Some(directory) = env::var_os(TEST_DIRECTORY) {
        check_local_flags(Path::new(&directory)).await;
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().canonicalize().unwrap();
    fs::create_dir(directory.join(".cac")).unwrap();
    fs::write(directory.join(SDK_CACHE), CACHED_FLAGS).unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let observed = requests.clone();
    let app = Router::new().fallback(move || {
        let observed = observed.clone();
        async move {
            observed.fetch_add(1, Ordering::Relaxed);
            StatusCode::SERVICE_UNAVAILABLE
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let output = tokio::task::spawn_blocking(move || {
        Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                exact_test_name("base_core_ignores_flaghub_configuration_without_a_provider")
                    .as_str(),
            ])
            .env(TEST_DIRECTORY, &directory)
            .env("HOME", &directory)
            .env("USERPROFILE", &directory)
            .env("FF_API_BASE_URL", backend)
            .env("FF_SDK_KEY", "fixture-project-key")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("CODEAGENT3_X_AUTH_TOKEN", "fixture-old-token")
            .env(
                "CODEAGENT3_INTERNAL_FC_OVERRIDES",
                r#"{"process_flag": true}"#,
            )
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    assert_eq!(
        fs::read_to_string(temp.path().join(SDK_CACHE)).unwrap(),
        CACHED_FLAGS
    );
    server.abort();
}

async fn check_local_flags(directory: &Path) {
    let data = directory.join("core");
    let service = timeout(
        Duration::from_secs(8),
        LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), "fixture"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        StatusFile::new(&data).read().unwrap().unwrap().reason_code,
        ReasonCode::Ready
    );
    let flags = service.feature_flags().unwrap();
    let evaluation = flags.eval_feature("process_flag");
    assert_eq!(evaluation.value, json!(true));
    assert_eq!(
        evaluation.source,
        FeatureSource::Override(OverrideLevel::Process)
    );
    assert!(!flags.is_on("flaghub_only"));
    assert!(flags.get_feature_value("unknown", true));
    let mut revisions = flags.subscribe();
    assert_eq!(*revisions.borrow_and_update(), 0);
    assert!(
        timeout(Duration::from_millis(150), revisions.changed())
            .await
            .is_err()
    );

    let (stop, stopped) = oneshot::channel();
    let serve = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), serve)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        timeout(Duration::from_secs(2), revisions.changed())
            .await
            .unwrap()
            .is_err()
    );
}
