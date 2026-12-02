mod support;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Uri},
    routing::get,
};
use codeagent_flaghub_sdk::{FeatureFlagSDK, RefreshOutcome, SdkInitOptions};
use serde_json::{Value, json};
use std::{fs, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, mpsc},
    time::timeout,
};

#[derive(Default)]
struct Backend {
    old_fetch: Notify,
    release_old: Notify,
}

async fn version(headers: HeaderMap) -> Json<Value> {
    let version = if headers["x-auth-token"] == "old-fixture" {
        6_u64
    } else {
        5_u64
    };
    Json(json!({"data":version}))
}

async fn config(State(state): State<Arc<Backend>>, uri: Uri, headers: HeaderMap) -> Json<Value> {
    let old = headers["x-auth-token"] == "old-fixture";
    if old {
        assert_eq!(uri.query(), Some("version=5"));
        state.old_fetch.notify_one();
        state.release_old.notified().await;
    } else {
        assert_eq!(headers["x-auth-token"], "new-fixture");
        assert!(uri.query().is_none());
    }
    let (version, value) = if old {
        (6_u64, "false")
    } else {
        (5_u64, "true")
    };
    Json(
        json!({"data":{"version":version,"features":{"preview":{"defaultValue":value,"valueType":"boolean"}}}}),
    )
}

#[tokio::test]
async fn sdk_reinitialization_accepts_same_version_for_new_identity_and_fences_old_refresh() {
    let backend = Arc::new(Backend::default());
    let (base_url, server) = support::serve(
        Router::new()
            .route("/ff/config/version", get(version))
            .route("/ff/config", get(config))
            .with_state(backend.clone()),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("feature-flag-cache.json");
    fs::write(
        &path,
        json!({
            "version":5_u64,"features":{"preview":{"valueType":"boolean","defaultValue":"false"}}
        })
        .to_string(),
    )
    .unwrap();

    let sdk = Arc::new(FeatureFlagSDK::with_cache_path(Some(path.clone())));
    let (events, mut publications) = mpsc::unbounded_channel();
    let unsubscribe = sdk.on_refresh(Arc::new(move || {
        let _ = events.send(());
    }));
    let options = |token: &str| SdkInitOptions {
        base_url: base_url.clone(),
        auth_token: Some(token.into()),
        user_id: Some(token.into()),
        ..Default::default()
    };
    sdk.init(options("old-fixture")).await.unwrap();
    assert!(!sdk.is_on("preview"));
    let before = sdk.clone();
    let old = tokio::spawn(async move { before.check_and_refresh().await });
    timeout(Duration::from_secs(3), backend.old_fetch.notified())
        .await
        .unwrap();

    sdk.set_override("local_only", "true");
    sdk.destroy();
    sdk.init(options("new-fixture")).await.unwrap();
    assert!(sdk.is_on("local_only"));
    assert_eq!(sdk.check_and_refresh().await, RefreshOutcome::Updated);
    timeout(Duration::from_secs(3), publications.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sdk.get_version(), 5);
    assert!(sdk.is_on("preview"));

    backend.release_old.notify_one();
    assert_eq!(
        timeout(Duration::from_secs(3), old).await.unwrap().unwrap(),
        RefreshOutcome::Unchanged
    );
    assert!(publications.try_recv().is_err());
    assert!(sdk.is_on("preview"));
    assert!(FeatureFlagSDK::with_cache_path(Some(path)).is_on("preview"));
    sdk.destroy();
    unsubscribe();
    server.abort();
}
