use super::*;
use crate::settings_http::{ConfigPrincipal, Selector, routes};
use axum::{
    Extension,
    body::Body,
    http::{Request, StatusCode},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use std::time::Duration;
use tower::ServiceExt;

async fn reaper_finished(host: &HostSettings) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while host.bindings.lock().unwrap().reaper_running {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn http_leases_release_on_error_and_after_the_last_overlapping_request() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let nested = root.join("nested");
    std::fs::create_dir_all(root.join(".cac")).unwrap();
    std::fs::create_dir_all(nested.join(".cac")).unwrap();
    let store = SqliteStore::open(temp.path().join("state.sqlite")).unwrap();
    store
        .create_workspace(
            "project",
            "local-user",
            root.to_str().unwrap(),
            "policy",
            "2026-11-01T00:00:00Z",
        )
        .unwrap();
    let mut runtime = BuiltinRuntime::new();
    let host = Arc::new(HostSettings::mount(&mut runtime).await.unwrap());
    let mut state = ServerState::with_storage(store);
    state.settings = Some(host.clone());
    let input = || WorkspaceSettingsInput {
        enabled_sources: Some(vec![ConfigSource::Project]),
        ..Default::default()
    };
    host.configure(input()).unwrap();
    let response = routes()
        .layer(Extension(ConfigPrincipal {
            owner: "local-user".into(),
            root: true,
        }))
        .with_state(state.clone())
        .oneshot(
            Request::patch("/api/v2/config?workspace=project")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"unregistered":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    reaper_finished(&host).await;
    assert!(host.bindings.lock().unwrap().opened.is_empty());

    let explicit = host.bind_registered(&state, "project", input()).unwrap();
    let locate = |dir: &Path| {
        host.locate(
            &state,
            "local-user",
            Selector {
                workspace: None,
                directory: Some(dir.to_str().unwrap().into()),
            },
        )
        .unwrap()
    };
    let request = locate(&root);
    assert_eq!(*request, explicit);
    let first = locate(&nested);
    let second = locate(&nested);
    let nested_handle = (*first).clone();
    assert_ne!(nested_handle, explicit);
    assert_eq!(*second, nested_handle);
    assert_eq!(host.handles("local-user").unwrap().len(), 1);
    drop(first);
    assert!(host.engine.source_paths(&nested_handle).is_ok());
    // Pause the disk side of retirement. Aborting the last reader must still finish on
    // a single-thread runtime, and a new binding must survive the previous cleanup.
    let blocked_host = host.clone();
    let resolved_handle = nested_handle.clone();
    let (holding, ready) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let blocker = tokio::task::spawn_blocking(move || {
        let _discovery = blocked_host.discovery.lock().unwrap();
        holding.send(()).unwrap();
        released.recv_timeout(Duration::from_secs(5)).unwrap();
        // Complete an overlapping discovery that selected the same handle before cancellation.
        blocked_host.lease_resolved(&resolved_handle)
    });
    ready.await.unwrap();
    let (reading, started) = tokio::sync::oneshot::channel();
    let reader = tokio::spawn(async move {
        let _lease = second;
        reading.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    started.await.unwrap();
    reader.abort();
    tokio::time::timeout(Duration::from_secs(1), reader)
        .await
        .unwrap()
        .unwrap_err();
    assert!(host.bindings.lock().unwrap().idle.contains(&nested_handle));
    release.send(()).unwrap();
    let reused = blocker.await.unwrap();
    reaper_finished(&host).await;
    assert_eq!(*reused, nested_handle);
    assert!(host.engine.source_paths(&reused).is_ok());
    drop(reused);
    let reopened = locate(&nested);
    reaper_finished(&host).await;
    assert_ne!(*reopened, nested_handle);
    assert!(host.engine.source_paths(&reopened).is_ok());
    assert!(matches!(
        host.engine.source_paths(&nested_handle),
        Err(SettingsError::UnknownWorkspace)
    ));
    host.close(&explicit);
    assert!(host.handles("local-user").unwrap().is_empty());
    assert!(host.subscribe(&explicit).is_err());
    assert!(
        host.prepare_child(&explicit, &mut Command::new("unused"))
            .await
            .is_err()
    );
    assert!(host.engine.source_paths(&request).is_ok());
    drop(request);
    reaper_finished(&host).await;
    assert!(matches!(
        host.engine.source_paths(&explicit),
        Err(SettingsError::UnknownWorkspace)
    ));
    assert!(host.engine.source_paths(&reopened).is_ok());
    drop(reopened);
    reaper_finished(&host).await;
    assert!(host.bindings.lock().unwrap().opened.is_empty());
    runtime.shutdown().await.unwrap();
}
