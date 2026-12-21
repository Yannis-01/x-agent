use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tokio::sync::Notify;

impl Coordinator {
    async fn request(&self, scope: Scope) -> io::Result<()> {
        if let Some(pending) = self.begin(scope)? {
            self.submit(pending, Default::default()).await?;
        }
        Ok(())
    }
}

fn publisher(count: Arc<AtomicUsize>) -> RefreshPublisher {
    Arc::new(move || {
        count.fetch_add(1, SeqCst);
        Box::pin(async {})
    })
}
fn reader(revision: Arc<AtomicUsize>) -> CatalogReader {
    Arc::new(move |_| {
        let value = revision.load(SeqCst);
        Box::pin(async move {
            Ok(crate::CatalogRead {
                providers: vec![],
                defaults: BTreeMap::from([("default".into(), value.to_string())]),
                declared: Default::default(),
            })
        })
    })
}

#[test]
fn deployment_notifications_are_owned_until_all_forced_refreshes_release() {
    let (coord, _rx) = Coordinator::new(None, Some(publisher(Default::default())), None);
    let activity = coord.deployment_refresh_activity();
    assert!(!(activity.0)());
    let deployment = coord.begin(None).unwrap().unwrap();
    let workspace = coord
        .begin(Some(ModelRouteScope::new(
            "owner".to_owned(),
            Some("workspace".to_owned()),
        )))
        .unwrap()
        .unwrap();
    assert!((activity.0)());
    drop(deployment);
    assert!((activity.0)());
    drop(workspace);
    assert!(!(activity.0)());

    let (without_publisher, _rx) = Coordinator::new(None, None, None);
    let _pending = without_publisher.begin(None).unwrap().unwrap();
    assert!(!(without_publisher.deployment_refresh_activity().0)());
}

#[tokio::test(start_paused = true)]
async fn forced_refresh_coalesces_and_only_completes_after_publication() {
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let changes = Arc::new(AtomicUsize::new(0));
    let revision = Arc::new(AtomicUsize::new(0));
    let read = reader(revision.clone());
    let refresh: CatalogRefresh = {
        let calls = calls.clone();
        let release = release.clone();
        Arc::new(move |_, trigger| {
            assert!(matches!(trigger, CatalogTrigger::Force(_)));
            let release = release.clone();
            let n = calls.fetch_add(1, SeqCst);
            Box::pin(async move {
                if n == 0 {
                    release.notified().await;
                }
                if n == 3 {
                    return Err(io::Error::other("failed"));
                }
                Ok(())
            })
        })
    };
    let (coord, rx) = Coordinator::new(
        Some(refresh),
        Some(publisher(finished.clone())),
        Some(publisher(changes.clone())),
    );
    coord.observe(None, true).await;
    coord.snapshot(None, &read).await.unwrap();
    let task = tokio::spawn(coord.clone().run(rx, read));
    coord.request(None).await.unwrap();
    drain().await;
    coord.request(None).await.unwrap();
    coord.observe(None, false).await;
    assert_eq!(calls.load(SeqCst), 1);
    assert_eq!(finished.load(SeqCst), 0);
    revision.store(1, SeqCst);
    release.notify_one();
    drain().await;
    assert_eq!(changes.load(SeqCst), 1);
    assert_eq!(finished.load(SeqCst), 1);
    assert_eq!(
        calls.load(SeqCst),
        2,
        "the second request rechecks settings"
    );
    for expected in [2, 2, 3] {
        coord.request(None).await.unwrap();
        drain().await;
        assert_eq!(finished.load(SeqCst), expected);
        assert_eq!(changes.load(SeqCst), 1);
    }
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn timer_refreshes_deployment_and_active_scopes_then_expires_and_stops() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let refresh: CatalogRefresh = Arc::new(move |scope, trigger| {
        assert_eq!(trigger, CatalogTrigger::Periodic);
        log.lock().unwrap().push(scope);
        Box::pin(async { Ok(()) })
    });
    let (coord, rx) = Coordinator::new(Some(refresh), None, None);
    let scope = Some(ModelRouteScope::new(
        "owner".to_owned(),
        Some("workspace".to_owned()),
    ));
    coord.observe(scope.clone(), true).await;
    let task = tokio::spawn(coord.run(rx, reader(Default::default())));
    drain().await;
    tokio::time::advance(INTERVAL - Duration::from_secs(1)).await;
    drain().await;
    assert!(seen.lock().unwrap().is_empty());
    tokio::time::advance(Duration::from_secs(1)).await;
    drain().await;
    seen.lock().unwrap().sort();
    assert_eq!(*seen.lock().unwrap(), vec![None, scope]);
    seen.lock().unwrap().clear();
    tokio::time::advance(ACTIVE_TTL).await;
    drain().await;
    assert_eq!(*seen.lock().unwrap(), vec![None]);
    task.abort();
    let _ = task.await;
    tokio::time::advance(INTERVAL).await;
    assert_eq!(seen.lock().unwrap().len(), 1);
}

// Give both the dispatcher and the independently scheduled worker time to run.
async fn drain() {
    for _ in 0..12 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn slow_workspace_does_not_block_other_scopes_or_exceed_limit() {
    let started = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let gates = Arc::new(tokio::sync::Semaphore::new(0));
    let refresh: CatalogRefresh = {
        let started = started.clone();
        let gates = gates.clone();
        Arc::new(move |_, _| {
            let gates = gates.clone();
            let n = started.fetch_add(1, SeqCst);
            Box::pin(async move {
                if n != 1 {
                    gates.acquire().await.unwrap().forget();
                }
                Ok(())
            })
        })
    };
    let (coord, rx) = Coordinator::new(Some(refresh), Some(publisher(finished.clone())), None);
    let task = tokio::spawn(coord.clone().run(rx, reader(Default::default())));
    for id in 0..(WORKERS + 3) {
        coord
            .request(Some(ModelRouteScope::new(
                "owner".to_owned(),
                Some(format!("workspace-{id}")),
            )))
            .await
            .unwrap();
    }
    drain().await;
    assert_eq!(finished.load(SeqCst), 1);
    assert_eq!(started.load(SeqCst), WORKERS + 1);
    gates.add_permits(WORKERS + 3);
    drain().await;
    assert_eq!(finished.load(SeqCst), WORKERS + 3);
    task.abort();
}

#[test]
fn digest_includes_only_visible_contributor_metadata() {
    use model_access_contracts::services::{CatalogContribution, ContributionModel};
    let digest = |id: &str, status: &str, load: u32, window: f64| {
        let mut response = http::project_catalog(
            crate::CatalogRead {
                providers: vec![crate::CatalogProviderRead {
                    id: "visible".into(),
                    name: "Visible".into(),
                    custom: true,
                    model_ids: vec!["chat".into()],
                    unavailable_reason: None,
                }],
                defaults: Default::default(),
                declared: Default::default(),
            },
            None,
            None,
            true,
        );
        http::merge_catalog_contribution(
            &mut response,
            CatalogContribution {
                provider_id: id.to_owned(),
                top_level: BTreeMap::from([("status".into(), status.into())]),
                models: BTreeMap::from([(
                    "chat".into(),
                    ContributionModel {
                        max_input_tokens: Some(window),
                        fields: BTreeMap::from([("load".into(), load.into())]),
                        ..Default::default()
                    },
                )]),
            },
        );
        http::catalog_digest(&response)
    };
    let first = digest("visible", "ready", 1, 4096.);
    assert_ne!(first, digest("visible", "busy", 1, 4096.));
    assert_ne!(first, digest("visible", "ready", 2, 4096.));
    assert_ne!(first, digest("visible", "ready", 1, 2048.));
    assert_eq!(
        digest("hidden", "ready", 1, 4096.),
        digest("hidden", "busy", 2, 2048.)
    );
}

#[tokio::test(start_paused = true)]
async fn pending_timeout_releases_scope_without_a_success_event() {
    let finished = Arc::new(AtomicUsize::new(0));
    let (coord, rx) = Coordinator::new(
        Some(Arc::new(|_, _| Box::pin(std::future::pending()))),
        Some(publisher(finished.clone())),
        None,
    );
    let task = tokio::spawn(coord.clone().run(rx, reader(Default::default())));
    coord.request(None).await.unwrap();
    drain().await;
    tokio::time::advance(INTERVAL + Duration::from_secs(1)).await;
    drain().await;
    assert!(coord.state.lock().unwrap().pending.is_empty());
    assert_eq!(finished.load(SeqCst), 0);
    task.abort();
}
