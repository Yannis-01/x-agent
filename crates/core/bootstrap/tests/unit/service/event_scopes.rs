use super::*;
use agent_event_journal::EventView;
use codeagent_plugin_plugin_framework::EventScopeDirectory as Registry;
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, EventVisibility, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use cordis_rs::{Event, InjectSpec, Listener, ListenerOptions, Runtime};
use core_contracts::sse_event::EventAppendError;
use core_runtime_services::event_scopes::{
    EventScopeRegistry, EventScopesService, normalize_workspace,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn test_workspace(name: &str) -> String {
    std::env::temp_dir()
        .join(format!("sse-scope-{name}"))
        .to_string_lossy()
        .into_owned()
}

#[tokio::test]
async fn native_loader_is_attached_before_event_scopes_are_mounted() {
    let directory = tempfile::tempdir().unwrap();
    let mut runtime = crate::service::builtin_runtime::BuiltinRuntime::new();
    crate::service::builtin_runtime::initialize(
        &mut runtime,
        directory.path(),
        core_runtime_services::LaunchMode::Interactive,
        None,
    )
    .await
    .unwrap();
    assert!(runtime.service::<cordis_loader::PluginLoader>().is_ok());
    let scopes = runtime.service::<EventScopesService>().unwrap();
    assert!(
        scopes
            .0
            .bind_session("s", &test_workspace("native-loader"), 1)
            .is_ok()
    );
}

struct Probe;
impl Event for Probe {
    const NAME: &'static str = "test.scope.probe";
    type Args = ();
    type Output = ();
}

#[tokio::test]
async fn scope_tree_is_owned_before_first_event_and_only_reaches_ancestors() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let registry = Registry::new(context.clone()).unwrap();
    let first = registry
        .bind_session("s1", &test_workspace("one"), 1)
        .unwrap();
    let other = registry
        .bind_session("s2", &test_workspace("two"), 1)
        .unwrap();
    let workspace = registry.workspace(&test_workspace("one")).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let observed = hits.clone();
    let namespace = workspace.namespace();
    let scope = workspace.scope().clone();
    let observer = context
        .inject("test.scope.observer", InjectSpec::none(), move |observer| {
            let scope = scope.clone();
            let observed = observed.clone();
            async move {
                observer
                    .with_event_namespace(namespace)
                    .map_err(std::io::Error::other)?
                    .with_event_scope(scope)
                    .map_err(std::io::Error::other)?
                    .on(Listener::<Probe>::observer_sync(move |_, _| {
                        observed.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    })
                    .options(ListenerOptions::scoped()))
                    .map_err(std::io::Error::other)?;
                Ok::<(), std::io::Error>(())
            }
        })
        .await
        .unwrap();
    observer.ready().await.unwrap();
    first
        .turn("t1".into(), "attempt1".into())
        .agent("main".into())
        .tool("tool1".into())
        .context()
        .emit::<Probe>(())
        .unwrap();
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    other.context().emit::<Probe>(()).unwrap();
    context.emit::<Probe>(()).unwrap();
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    assert!(
        registry
            .bind_session("s1", &test_workspace("two"), 1)
            .is_err()
    );
}

#[tokio::test]
async fn first_scoped_event_is_confirmed_without_any_sqlite_session() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let owner = context.plugin(EventScopesPlugin, ()).await.unwrap();
    owner.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let journal = Arc::new(agent_event_journal::EventJournal::temporary().unwrap());
    // 生产装配由会话控制插件登记 `session.status`；本用例不挂载插件，显式补上
    // 同一条登记，其余事件类型仍来自宿主的准入目录。
    let catalog = crate::service::public_events::catalog().unwrap();
    catalog
        .register("session.status", EventVisibility::Workspace)
        .unwrap();
    let bridge = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog,
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let binding = scopes
        .0
        .bind_session("native-session-no-sql-row", &test_workspace("one"), 1)
        .unwrap();
    let child = binding
        .turn("turn1".into(), "attempt1".into())
        .agent("main".into())
        .tool("tool1".into());
    let issued = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
    for event_type in ["not.registered", "global.config.updated"] {
        assert!(matches!(
            child
                .publish(
                    event_type.into(),
                    issued,
                    event_type.into(),
                    serde_json::json!({})
                )
                .await,
            Err(EventAppendError::InvalidContext)
        ));
    }
    assert_eq!(journal.position(), 0);
    let receipt = child
        .publish(
            "attempt1:delta:1".into(),
            issued,
            "message.part.delta".into(),
            serde_json::json!({"text": "hello"}),
        )
        .await
        .unwrap();
    let retry = child
        .publish(
            "attempt1:delta:1".into(),
            issued,
            "message.part.delta".into(),
            serde_json::json!({"text": "hello"}),
        )
        .await
        .unwrap();
    assert_eq!(receipt.event.id, retry.event.id);
    assert_eq!(journal.position(), 1);
    assert_eq!(
        journal
            .read(
                &EventView::workspace(normalize_workspace(&test_workspace("one")).unwrap()),
                0,
                64
            )
            .unwrap()
            .records[0]
            .event
            .id,
        receipt.event.id
    );
    assert!(
        journal
            .read(
                &EventView::workspace(normalize_workspace(&test_workspace("two")).unwrap()),
                0,
                64
            )
            .unwrap()
            .records
            .is_empty()
    );
    assert_eq!(
        journal
            .read(&EventView::global(None), 0, 64)
            .unwrap()
            .records
            .len(),
        1
    );
    child.close();
    assert!(matches!(
        child
            .publish(
                "closed-tool".into(),
                issued,
                "message.part.delta".into(),
                serde_json::json!({})
            )
            .await,
        Err(EventAppendError::Retired)
    ));
    binding
        .publish(
            "session-survives-tool".into(),
            issued,
            "session.status".into(),
            serde_json::json!({}),
        )
        .await
        .unwrap();
    assert_eq!(journal.position(), 2);
    scopes.0.release_session("native-session-no-sql-row", 1);
    assert!(matches!(
        binding
            .publish(
                "late".into(),
                issued,
                "session.status".into(),
                serde_json::json!({})
            )
            .await,
        Err(EventAppendError::Retired | EventAppendError::Busy)
    ));
    let process = scopes.0.process();
    assert!(matches!(
        process
            .publish(
                "wrong-origin".into(),
                issued,
                "session.status".into(),
                serde_json::json!({})
            )
            .await,
        Err(EventAppendError::InvalidContext)
    ));
    process
        .publish(
            "global-config".into(),
            issued,
            "global.config.updated".into(),
            serde_json::json!({}),
        )
        .await
        .unwrap();
    let global = journal.read(&EventView::global(None), 2, 64).unwrap();
    assert_eq!(global.records.len(), 1);
    assert!(global.records[0].workspace.is_none());

    let workspace = scopes.0.workspace(&test_workspace("one")).unwrap();
    let before = journal.position();
    workspace
        .publish_catalog_updated("fixture-catalog:1".into(), issued)
        .unwrap();
    assert!(matches!(
        workspace
            .session("session".into(), 1)
            .publish_catalog_updated("fixture-catalog:2".into(), issued),
        Err(EventAppendError::InvalidContext)
    ));
    let view = EventView::workspace(workspace.origin().workspace.clone().unwrap());
    let relevant = journal.read(&view, before, 64).unwrap();
    assert_eq!(relevant.records.len(), 1);
    let event = relevant.records[0].public_event().unwrap();
    assert_eq!(event.r#type, "CatalogUpdated");
    assert_eq!(event.properties, serde_json::json!({}));
    let other = EventView::workspace(normalize_workspace(&test_workspace("two")).unwrap());
    assert!(journal.read(&other, before, 64).unwrap().records.is_empty());

    bridge.dispose().await.unwrap();
    assert!(
        process
            .publish(
                "unmounted".into(),
                issued,
                "process.updated".into(),
                serde_json::json!({})
            )
            .await
            .is_err()
    );
    assert!(context.get::<SseEventBusService>().is_err());
    owner.dispose().await.unwrap();
    assert!(scopes.0.workspace(&test_workspace("new")).is_err());
}

#[tokio::test]
async fn failed_observer_registration_rolls_back_and_future_workspaces_recover() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let registry = Registry::new(runtime.context()).unwrap();
    registry.workspace(&test_workspace("existing")).unwrap();
    let observer = registry.observe(Arc::new(|binding| {
        if binding.origin().workspace.is_some() {
            panic!("broken observer")
        }
        Ok(())
    }));
    assert!(observer.is_err());
    assert!(registry.workspace(&test_workspace("existing")).is_ok());
    let registration = registry.observe(Arc::new(|_| Ok(()))).unwrap();
    assert!(
        registry
            .bind_session("new", &test_workspace("future"), 1)
            .is_ok()
    );
    drop(registration);
}

#[tokio::test]
async fn previous_generation_cannot_release_or_publish_into_a_reopened_session() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let registry = Registry::new(runtime.context()).unwrap();
    let old = registry
        .bind_session("same", &test_workspace("one"), 1)
        .unwrap();
    let current = registry
        .bind_session("same", &test_workspace("two"), 2)
        .unwrap();
    registry.release_session("same", 1);
    assert_eq!(registry.session("same").unwrap().origin(), current.origin());
    assert!(
        registry
            .bind_session("same", &test_workspace("one"), 1)
            .is_err()
    );
    assert!(matches!(
        old.publish(
            "late".into(),
            1,
            "session.status".into(),
            serde_json::json!({})
        )
        .await,
        Err(EventAppendError::Retired)
    ));
    registry.release_session("same", 2);
    assert!(registry.session("same").is_none());
}

#[tokio::test]
async fn real_session_creation_binds_the_workspace_before_its_public_event() {
    use crate::service::builtin_runtime::BuiltinRuntime;
    use codeagent_plugin_session_management::{
        codeagent::{
            session::config::SessionConfig, session_meta::SessionMetaConfig,
            transcript::Transcript, transcript_jsonl::JsonlStoreConfig,
        },
        plugin::codeagent::{
            session::SessionPlugin, session_meta::SessionMetaPlugin,
            transcript_jsonl::TranscriptJsonl,
        },
    };
    use context_management_contracts::{
        session::{
            CreateSessionParams,
            service::{SessionMetaService, SessionService},
        },
        transcript::service::TranscriptService,
    };
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config_home = directory.path().join("config");
    let mut runtime = BuiltinRuntime::new();
    let scopes = runtime
        .mount_service::<_, EventScopesService>(EventScopesPlugin, ())
        .await
        .unwrap();
    let bus = crate::mount_sse_event_bus(&mut runtime).await.unwrap();
    runtime
        .mount_service::<_, TranscriptService>(Transcript::new(), ())
        .await
        .unwrap();
    let backend = runtime
        .context()
        .plugin(TranscriptJsonl, JsonlStoreConfig::new(config_home.clone()))
        .await
        .unwrap();
    backend.ready().await.unwrap();
    runtime
        .mount_service::<_, SessionMetaService>(
            SessionMetaPlugin,
            SessionMetaConfig {
                config_home: Some(config_home.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    runtime
        .mount_service::<_, SessionService>(
            SessionPlugin,
            SessionConfig {
                config_home,
                brand: "fixture".into(),
            },
        )
        .await
        .unwrap();
    let params = CreateSessionParams {
        cwd: Some(workspace.clone()),
        ..Default::default()
    };
    let handle = runtime
        .context()
        .get::<SessionService>()
        .unwrap()
        .call_async(move |service, _| async move { service.api.create_session(params).await })
        .await
        .unwrap()
        .unwrap();
    let session = handle.context.session_id.as_str().to_owned();
    let key = normalize_workspace(&workspace.to_string_lossy()).unwrap();
    assert_eq!(
        scopes
            .0
            .session(&session)
            .unwrap()
            .origin()
            .workspace
            .as_deref(),
        Some(key.as_str())
    );
    let journal = bus.journal();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let journal = journal.clone();
            let key = key.clone();
            let session = session.clone();
            let found = tokio::task::spawn_blocking(move || {
                journal
                    .read(&EventView::workspace(key), 0, 64)
                    .unwrap()
                    .records
                    .iter()
                    .any(|record| {
                        record.event.event_type == "session.created"
                            && record.event.session_id.as_deref() == Some(&session)
                    })
            })
            .await
            .unwrap();
            if found {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        journal
            .read(
                &EventView::workspace(
                    normalize_workspace(&directory.path().join("other").to_string_lossy()).unwrap()
                ),
                0,
                64
            )
            .unwrap()
            .records
            .is_empty()
    );
    let mut state = crate::ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    let (_host, app) = crate::tests::sse_bus_support::router(state).await;
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("workspace", &workspace.to_string_lossy())
        .finish();
    let mut stream = crate::tests::sse_bus_support::open(
        &app,
        &format!("/api/v2/event?{query}"),
        Some(&journal.cursor(&EventView::workspace(key.clone()), 0)),
        None,
    )
    .await;
    let (_, event) =
        crate::tests::sse_bus_support::next_event(&mut stream, "session.created").await;
    assert_eq!(event["properties"]["sessionID"], session);
    assert!(!directory.path().join("db").exists());
    drop(stream);
    runtime.shutdown().await.unwrap();
}
