use super::retrieve;
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_rs::sdk::PropertyContextExt as _;
use core_contracts::CallContext;
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::{runtime::Builder, sync::oneshot, time::timeout};

#[test]
fn retrieval_can_fall_back_while_the_blocking_pool_is_still_busy() {
    let data = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(data.path().join("memory.sqlite")).unwrap();
    let memory = Arc::new(codeagent_plugin_memory_management::SqliteMemory::new(store));
    let runtime = Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let (started, active) = oneshot::channel();
        let (release, hold) = mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = hold.recv();
        });
        active.await.unwrap();
        let mut scope = CallContext::new(
            "retrieval-request".into(),
            "retrieval-trace".into(),
            Instant::now() + Duration::from_secs(4),
            "local-user".into(),
        );
        scope.workspace_id = Some("workspace-local".into());
        scope.session_id = Some("memory-session".into());
        // 保持唯一阻塞线程被占用，证明模型无需等 SQLite 任务开始运行。
        let result = timeout(
            Duration::from_millis(500),
            retrieve(memory, &scope, "query", 4096, None),
        )
        .await;
        drop(release);
        blocker.await.unwrap();
        assert!(result.expect("检索超过预算后应及时放弃").is_none());
    });
}

#[tokio::test]
async fn managed_memory_binding_supplies_context_from_its_own_store() {
    use super::{model_messages, turn_memory};
    use crate::ServerState;
    use codeagent_plugin_agent_runtime::v1::agent_loop::KernelMessage;
    use codeagent_plugin_memory_management::{
        MemoryService, MemoryWrite, SqliteMemory, SqliteMemoryPlugin,
    };
    use codeagent_plugin_session_management::storage::SqliteStoragePlugin;
    use cordis_rs::{PreparedPlugin, Runtime};

    let mut scope = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(4),
        "user".into(),
    );
    scope.workspace_id = Some("workspace".into());
    let now = "2026-11-24T00:00:00Z";
    let store = SqliteStore::open_in_memory().unwrap();
    let memory_store = SqliteStore::open_in_memory().unwrap();
    memory_store
        .create_workspace("workspace", "user", "root", "p", now)
        .unwrap();
    let memory = SqliteMemory::new(memory_store.clone());
    memory
        .insert(
            &scope,
            MemoryWrite {
                document_id: "from-service",
                source_type: "session_summary",
                content: "needle",
                content_digest: "digest",
                schema_version: "v1",
                now,
            },
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let storage = context
        .spawn(PreparedPlugin::prepare(SqliteStoragePlugin, memory_store).unwrap())
        .await
        .unwrap();
    let retrieval = context
        .spawn(PreparedPlugin::prepare(SqliteMemoryPlugin, ()).unwrap())
        .await
        .unwrap();
    let mut state = ServerState::with_storage(store.clone());
    state.managed_memory = Some(
        context
            .reflect()
            .get::<MemoryService>(cordis_rs::ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    );

    let resolved = turn_memory(&state, &store).unwrap();
    let messages = model_messages(
        Some(resolved),
        &scope,
        Vec::new(),
        "needle".into(),
        4096,
        None,
    )
    .await;

    assert!(matches!(&messages[..], [
        KernelMessage::RetrievedContext(text),
        KernelMessage::User(query),
    ] if text.contains("from-service") && query == "needle"));
    retrieval.dispose().await.unwrap();
    storage.dispose().await.unwrap();
}
