mod support;

use axum::{Json, Router, extract::State, routing::get};
use codeagent_flaghub_sdk::{
    ConfigRefresher, FeatureCache, FeatureFlagApiClient, FeatureFlagApiClientOptions,
    RefreshOutcome, RefresherOptions,
};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};

#[derive(Default)]
struct Backend {
    version_calls: AtomicUsize,
    config_calls: AtomicUsize,
    fetched: Notify,
    release: Notify,
}

#[tokio::test]
async fn timer_starts_once_uses_version_checks_and_stops_polling() {
    let backend = Arc::new(Backend::default());
    let (base_url, server) = support::serve(Router::new()
        .route("/ff/config/version", get(|State(state): State<Arc<Backend>>| async move {
            state.version_calls.fetch_add(1, Ordering::SeqCst);
            Json(json!({"data": 5_u64}))
        }))
        .route("/ff/config", get(|State(state): State<Arc<Backend>>| async move {
            state.config_calls.fetch_add(1, Ordering::SeqCst);
            state.fetched.notify_one();
            state.release.notified().await;
            Json(json!({"data":{"version":5_u64,"features":{"preview":{"valueType":"boolean","defaultValue":"true"}}}}))
        }))
        .with_state(backend.clone())).await;
    let cache = Arc::new(FeatureCache::with_path(None));
    let api = Arc::new(
        FeatureFlagApiClient::new(FeatureFlagApiClientOptions {
            base_url,
            ..Default::default()
        })
        .unwrap(),
    );
    let notified = Arc::new(Notify::new());
    let notify = notified.clone();
    let refresher = ConfigRefresher::new(
        cache.clone(),
        api,
        Some(RefresherOptions {
            interval_ms: Some(50),
            on_refresh_success: Some(Arc::new(move || notify.notify_one())),
        }),
    );
    refresher.start().unwrap();
    refresher.start().unwrap();
    timeout(Duration::from_secs(3), backend.fetched.notified())
        .await
        .unwrap();
    assert_eq!(
        refresher.check_and_refresh().await,
        RefreshOutcome::Unchanged
    );
    assert_eq!(backend.version_calls.load(Ordering::SeqCst), 1);
    backend.release.notify_one();
    timeout(Duration::from_secs(3), notified.notified())
        .await
        .unwrap();
    assert_eq!(cache.get_version(), 5);
    timeout(Duration::from_secs(3), async {
        while backend.version_calls.load(Ordering::SeqCst) < 3 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(backend.config_calls.load(Ordering::SeqCst), 1);

    refresher.stop();
    sleep(Duration::from_millis(75)).await;
    let stopped = backend.version_calls.load(Ordering::SeqCst);
    sleep(Duration::from_millis(125)).await;
    assert_eq!(backend.version_calls.load(Ordering::SeqCst), stopped);
    server.abort();
}
