use super::*;
use agent_event_journal::EventView;
use codeagent_plugin_plugin_framework::EventScopeDirectory as Registry;
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, EventVisibility, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use cordis_rs::{Event, InjectSpec, Listener, ListenerOptions, Runtime};
use core_contracts::sse_event::{EventAppendError, EventAppendInput};
use core_runtime_services::event_scopes::{
    EventScopeRegistry, EventScopesService, SessionVisibility, normalize_workspace,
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
            .bind_session("s", &test_workspace("native-loader"), 1, SessionVisibility::Public)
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
        .bind_session("s1", &test_workspace("one"), 1, SessionVisibility::Public)
        .unwrap();
    let other = registry
        .bind_session("s2", &test_workspace("two"), 1, SessionVisibility::Public)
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
            .bind_session("s1", &test_workspace("two"), 1, SessionVisibility::Public)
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
        .bind_session(
            "native-session-no-sql-row",
            &test_workspace("one"),
            1,
            SessionVisibility::Public,
        )
        .unwrap();
    let child = binding
        .turn("turn1".into(), "attempt1".into())
        .agent("main".into())
        .tool("tool1".into());
    let issued = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64;
    // 目录准入：未登记的事件名被拒。`global.config.updated` 迁统一信封（全局发）
    // 后目录可见性为 WorkspaceOrProcess，工作区作用域的写入不再被拒；反向错配
    // （进程绑定写工作区事件）由下方 `session.status` 用例覆盖。
    assert!(matches!(
        child
            .publish_input(
                "not.registered".into(),
                issued,
                EventAppendInput::new(
                    "not.registered",
                    child.origin().session.clone(),
                    serde_json::json!({})
                )
            )
            .await,
        Err(EventAppendError::InvalidContext)
    ));
    assert_eq!(journal.position(), 0);
    let receipt = child
        .publish_input(
            "attempt1:delta:1".into(),
            issued,
            EventAppendInput::new(
                "agent-runtime/loop.llm_chunk_received",
                child.origin().session.clone(),
                serde_json::json!({"text": "hello"}),
            ),
        )
        .await
        .unwrap();
    let retry = child
        .publish_input(
            "attempt1:delta:1".into(),
            issued,
            EventAppendInput::new(
                "agent-runtime/loop.llm_chunk_received",
                child.origin().session.clone(),
                serde_json::json!({"text": "hello"}),
            ),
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
            .publish_input(
                "closed-tool".into(),
                issued,
                EventAppendInput::new(
                    "agent-runtime/loop.llm_chunk_received",
                    child.origin().session.clone(),
                    serde_json::json!({})
                )
            )
            .await,
        Err(EventAppendError::Retired)
    ));
    binding
        .publish_input(
            "session-survives-tool".into(),
            issued,
            EventAppendInput::new(
                "session.status",
                binding.origin().session.clone(),
                serde_json::json!({}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(journal.position(), 2);
    scopes.0.release_session("native-session-no-sql-row", 1);
    assert!(matches!(
        binding
            .publish_input(
                "late".into(),
                issued,
                EventAppendInput::new(
                    "session.status",
                    binding.origin().session.clone(),
                    serde_json::json!({})
                )
            )
            .await,
        Err(EventAppendError::Retired | EventAppendError::Busy)
    ));
    let process = scopes.0.process();
    assert!(matches!(
        process
            .publish_input(
                "wrong-origin".into(),
                issued,
                EventAppendInput::new(
                    "session.status",
                    process.origin().session.clone(),
                    serde_json::json!({})
                )
            )
            .await,
        Err(EventAppendError::InvalidContext)
    ));
    process
        .publish_input(
            "global-config".into(),
            issued,
            EventAppendInput::new(
                "global.config.updated",
                process.origin().session.clone(),
                serde_json::json!({}),
            ),
        )
        .await
        .unwrap();
    let global = journal.read(&EventView::global(None), 2, 64).unwrap();
    assert_eq!(global.records.len(), 1);
    assert!(global.records[0].workspace.is_none());

    // CatalogUpdated 的直写口（publish_catalog_updated）已随 SSE 死代码封门删除：
    // 该事件没有生产写入方，休眠目录条目一并移除，这里不再覆盖它的发布语义。

    bridge.dispose().await.unwrap();
    assert!(
        process
            .publish_input(
                "unmounted".into(),
                issued,
                EventAppendInput::new(
                    "process.updated",
                    process.origin().session.clone(),
                    serde_json::json!({})
                )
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
            .bind_session("new", &test_workspace("future"), 1, SessionVisibility::Public)
            .is_ok()
    );
    drop(registration);
}

#[tokio::test]
async fn previous_generation_cannot_release_or_publish_into_a_reopened_session() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let registry = Registry::new(runtime.context()).unwrap();
    let old = registry
        .bind_session("same", &test_workspace("one"), 1, SessionVisibility::Public)
        .unwrap();
    let current = registry
        .bind_session("same", &test_workspace("two"), 2, SessionVisibility::Public)
        .unwrap();
    registry.release_session("same", 1);
    assert_eq!(registry.session("same").unwrap().origin(), current.origin());
    assert!(
        registry
            .bind_session("same", &test_workspace("one"), 1, SessionVisibility::Public)
            .is_err()
    );
    assert!(matches!(
        old.publish_input(
            "late".into(),
            1,
            EventAppendInput::new(
                "session.status",
                old.origin().session.clone(),
                serde_json::json!({})
            )
        )
        .await,
        Err(EventAppendError::Retired)
    ));
    registry.release_session("same", 2);
    assert!(registry.session("same").is_none());
}

#[tokio::test]
async fn real_session_creation_binds_the_workspace_before_its_public_event() {
    let crate::service::session_fixture::LiveSession {
        mut runtime,
        directory,
        workspace,
        session,
        scopes,
        bus,
    } = crate::service::session_fixture::create().await;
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
                        // 信封路径按领域名落账，读侧才翻成 wire 名 `session.created`。
                        record.event.event_type == "session-management/session/created"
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

/// 会话可见性记在绑定上：只在绑定时声明一次，派生绑定继承，同一代次不允许改写。
#[tokio::test]
async fn session_visibility_is_declared_once_and_inherited() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let registry = Registry::new(context.clone()).unwrap();
    let workspace = test_workspace("visibility");
    let silent = registry
        .bind_session("silent", &workspace, 1, SessionVisibility::Silent)
        .unwrap();
    assert_eq!(silent.visibility(), SessionVisibility::Silent);
    // 派生绑定（turn / agent / tool）继承父绑定的可见性。
    assert_eq!(
        silent
            .turn("t1".into(), "attempt1".into())
            .agent("main".into())
            .tool("tool1".into())
            .visibility(),
        SessionVisibility::Silent
    );
    // 同一代次重复绑定：可见性不一致按错误报告，不静默改写。
    assert!(
        registry
            .bind_session("silent", &workspace, 1, SessionVisibility::Public)
            .is_err(),
        "visibility cannot change implicitly within one generation"
    );
    assert_eq!(
        registry.session("silent").unwrap().visibility(),
        SessionVisibility::Silent
    );
    // 普通会话显式声明为公开，默认来源也是公开。
    let public = registry
        .bind_session("public", &workspace, 1, SessionVisibility::Public)
        .unwrap();
    assert_eq!(public.visibility(), SessionVisibility::Public);
    assert_eq!(
        core_runtime_services::event_scopes::EventOrigin::default().visibility,
        SessionVisibility::Public
    );
}