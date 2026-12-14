use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin, UserGlobalSettings, settings::SettingsPaths,
};
use configuration_and_feature_flags_contracts::{
    services::{
        ConfigChanged, ConfigSchemaRegistry, RemoteSettingsChange, RemoteSettingsChanged,
        RemoteSettingsDocument, RemoteSettingsProvider, RemoteSettingsSnapshot,
        RemoteSettingsWriter, SettingsProvider,
    },
    settings::{ConfigRead, FieldSpec, Registration, SettingsError, WorkspaceBinding},
};
use cordis_plugin_sdk::{
    Context, FiberHandle, InjectSpec, Listener, ListenerOptions, ResourceError, Runtime,
    sdk::FunctionPlugin,
};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

fn document(value: Value) -> RemoteSettingsDocument {
    serde_json::from_value(value).unwrap()
}

async fn mount(ctx: &Context, root: &Path) -> FiberHandle {
    let paths = SettingsPaths {
        home_dir: root.into(),
        user_dir: root.join("user"),
        additional_dir: None,
    };
    let fiber = ctx
        .plugin(SettingsPlugin::default(), Some(paths))
        .await
        .unwrap();
    fiber.ready().await.unwrap();
    fiber
}

fn snapshot(ctx: &Context) -> Arc<RemoteSettingsSnapshot> {
    ctx.get::<RemoteSettingsProvider>()
        .unwrap()
        .call(|reader, _| reader.snapshot())
        .unwrap()
        .unwrap()
}

// A normal config.changed notification would indicate a leak into file-backed settings.
type Notice = Option<(RemoteSettingsChange, u64)>;

async fn expect_change(
    events: &mut mpsc::UnboundedReceiver<Notice>,
    revision: u64,
    changed: &[&str],
    removed: &[&str],
) {
    let (event, observed) = timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("remote change timed out")
        .expect("observer retired")
        .expect("unexpected config.changed");
    assert_eq!(event.revision, revision);
    assert_eq!(event.changed_keys, changed);
    assert_eq!(event.removed_keys, removed);
    // A newer snapshot can already be visible when queued notifications arrive.
    assert!(observed >= revision);
}

async fn observe(ctx: &Context) -> (FiberHandle, mpsc::UnboundedReceiver<Notice>) {
    let (send, events) = mpsc::unbounded_channel();
    let listener = FunctionPlugin::<()>::new("remote-observer", move |ctx, _| {
        let ordinary = send.clone();
        let remote = send.clone();
        async move {
            ctx.on(Listener::<ConfigChanged>::observer_sync(move |_, _| {
                let _ = ordinary.send(None);
                Ok(())
            })
            .options(ListenerOptions::global()))?;
            let reader = ctx.context().clone();
            ctx.on(
                Listener::<RemoteSettingsChanged>::observer_sync(move |_, change| {
                    let _ = remote.send(Some((change, snapshot(&reader).revision)));
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )?;
            Ok::<_, ResourceError>(())
        }
    })
    .inject(InjectSpec::none().require::<RemoteSettingsProvider>());
    let observer = ctx.plugin(listener, ()).await.unwrap();
    observer.ready().await.unwrap();
    (observer, events)
}

#[tokio::test]
async fn remote_publications_notify_in_order_and_allow_reentrant_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = mount(&ctx, tmp.path()).await;
    let (observer, mut events) = observe(&ctx).await;
    let writer = ctx.get::<RemoteSettingsWriter>().unwrap();
    let replace = |data| writer.call(|w, _| w.replace(data)).unwrap().unwrap();
    let clear = || writer.call(|w, _| w.clear()).unwrap().unwrap();
    assert_eq!(snapshot(&ctx).revision, 0);
    assert!(snapshot(&ctx).data.is_empty());
    assert_eq!(clear(), 0);
    let first = document(json!({"z": 9, "keep": 1, "drop": {}, "feature.v2/on": true}));
    assert_eq!(replace(first.clone()), 1);
    assert_eq!(replace(first), 1);
    let held = snapshot(&ctx);
    assert_eq!(held.revision, 1);
    assert_eq!(held.get_as::<bool>("feature.v2/on"), Some(true));
    assert_eq!(held.get_as::<bool>("keep"), None);
    expect_change(&mut events, 1, &["drop", "feature.v2/on", "keep", "z"], &[]).await;

    let next = document(json!({"keep": 1, "feature.v2/on": false, "added": [2]}));
    assert_eq!(replace(next.clone()), 2);
    assert_eq!(snapshot(&ctx).data, next);
    assert_eq!(clear(), 3);
    assert_eq!(clear(), 3);
    expect_change(&mut events, 2, &["added", "feature.v2/on"], &["drop", "z"]).await;
    expect_change(&mut events, 3, &[], &["added", "feature.v2/on", "keep"]).await;
    assert!(
        timeout(Duration::from_millis(100), events.recv())
            .await
            .is_err()
    );
    assert!(snapshot(&ctx).data.is_empty());
    assert_eq!(held.get_as::<bool>("feature.v2/on"), Some(true));
    observer.dispose().await.unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn concurrent_publications_commit_and_notify_in_the_same_order() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = mount(&ctx, tmp.path()).await;
    let (observer, mut events) = observe(&ctx).await;
    let writer = ctx.get::<RemoteSettingsWriter>().unwrap();
    let mut commits = std::thread::scope(|scope| {
        let mut jobs = vec![];
        for i in 0..8 {
            let writer = writer.clone();
            jobs.push(scope.spawn(move || {
                let key = format!("flag-{i}");
                let data = [(key.clone(), json!(false))].into_iter().collect();
                let rev = writer.call(|w, _| w.replace(data)).unwrap().unwrap();
                (rev, key)
            }));
        }
        jobs.into_iter()
            .map(|j| j.join().unwrap())
            .collect::<Vec<_>>()
    });
    commits.sort_unstable();
    let mut previous = vec![];
    for (i, (revision, key)) in commits.iter().enumerate() {
        assert_eq!(*revision, i as u64 + 1);
        expect_change(&mut events, *revision, &[key], &previous).await;
        previous = vec![key.as_str()];
    }
    assert!(!snapshot(&ctx).get_or(previous[0], true));
    observer.dispose().await.unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn backpressure_never_publishes_a_revision_without_its_notice() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = mount(&ctx, tmp.path()).await;
    let (observer, mut events) = observe(&ctx).await;
    let writer = ctx.get::<RemoteSettingsWriter>().unwrap();
    let publish = |n: u64| {
        writer
            .call(|w, _| w.replace(document(json!({"n": n}))))
            .unwrap()
    };
    // No await on this single-thread runtime until we have filled the notice queue.
    let mut last = 0;
    loop {
        assert!(last < 1024, "expected a bounded queue");
        match publish(last + 1) {
            Ok(rev) => {
                assert_eq!(rev, last + 1);
                last = rev;
            }
            Err(SettingsError::SourceBusy(_)) => break,
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(snapshot(&ctx).get_as::<u64>("n"), Some(last));
    assert_eq!(publish(last), Ok(last));
    // Removing all data remains possible even while other writes are blocked.
    assert_eq!(writer.call(|w, _| w.clear()).unwrap(), Ok(last + 1));
    assert!(snapshot(&ctx).data.is_empty());
    assert!(matches!(
        publish(last + 2),
        Err(SettingsError::SourceBusy(_))
    ));
    for revision in 1..=last {
        expect_change(&mut events, revision, &["n"], &[]).await;
    }
    expect_change(&mut events, last + 1, &[], &["n"]).await;
    assert_eq!(publish(last + 2), Ok(last + 2));
    expect_change(&mut events, last + 2, &["n"], &[]).await;
    observer.dispose().await.unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn unregistered_remote_keys_are_isolated_from_files_schema_and_ordinary_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let file = root.join("user/settings.json");
    let schema = root.join("user/settings.schema.json");
    fs::create_dir(root.join("user")).unwrap();
    let disk = r#"{"shared":false}"#;
    fs::write(&file, disk).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = mount(&ctx, root).await;
    let original_schema = fs::read(&schema).unwrap();
    let data = document(json!({"shared":true, "dynamic.key/v1":true}));
    ctx.get::<RemoteSettingsWriter>()
        .unwrap()
        .call(|writer, _| writer.replace(data))
        .unwrap()
        .unwrap();
    let value = ctx
        .get::<RemoteSettingsProvider>()
        .unwrap()
        .call(|reader, _| reader.get_as::<bool>("dynamic.key/v1"))
        .unwrap()
        .unwrap();
    assert_eq!(value, Some(true));
    assert_eq!(fs::read(&schema).unwrap(), original_schema);

    // Register a colliding name later. Only its physical value belongs to the normal views.
    ctx.get::<ConfigSchemaRegistry>()
        .unwrap()
        .call(|registry, _| {
            registry.register_fields(Registration::new("example", [FieldSpec::boolean("shared")]))
        })
        .unwrap()
        .unwrap();
    let binding = WorkspaceBinding {
        root: root.into(),
        directory: root.into(),
        enabled_sources: None,
        flag_document: None,
    };
    let read = ctx
        .get::<SettingsProvider>()
        .unwrap()
        .call_async(|reader, _| async move {
            let workspace = reader.bind_workspace(binding).await?;
            reader.read_config(&workspace, None).await
        })
        .await
        .unwrap()
        .unwrap();
    let ConfigRead::Workspace(view) = read else {
        panic!("expected a workspace view")
    };
    let desktop = ctx
        .get::<UserGlobalSettings>()
        .unwrap()
        .call_async(|settings, _| async move { settings.read().await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(view.effective, desktop);
    assert_eq!(json!(desktop), json!({"shared": false}));
    assert_eq!(snapshot(&ctx).get_as::<bool>("shared"), Some(true));
    assert_eq!(fs::read_to_string(file).unwrap(), disk);
    assert!(!root.join(".cac.json").exists());
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn retired_ports_cannot_read_or_write_after_an_empty_remount() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let data = || document(json!({"enabled": true}));
    let fiber = mount(&ctx, tmp.path()).await;
    // Keep the actual ports to check their retirement guard independently of service lookup.
    let reader = ctx
        .get::<RemoteSettingsProvider>()
        .unwrap()
        .call(|p, _| p.clone())
        .unwrap();
    let writer = ctx
        .get::<RemoteSettingsWriter>()
        .unwrap()
        .call(|p, _| p.clone())
        .unwrap();
    assert_eq!(writer.replace(data()).unwrap(), 1);
    assert_eq!(reader.snapshot().unwrap().data, data());
    fiber.dispose().await.unwrap();
    assert!(ctx.get::<RemoteSettingsProvider>().is_err());
    assert!(ctx.get::<RemoteSettingsWriter>().is_err());
    assert!(reader.snapshot().is_err());
    assert!(writer.replace(data()).is_err());

    let fresh = mount(&ctx, tmp.path()).await;
    assert!(writer.clear().is_err());
    assert!(reader.get_as::<bool>("enabled").is_err());
    assert_eq!(snapshot(&ctx).revision, 0);
    assert!(snapshot(&ctx).data.is_empty());
    fresh.dispose().await.unwrap();
}
