//! 验证记忆插件在 SQLite Service 就绪后发布具备 FTS5 检索能力的服务。

use codeagent_plugin_memory_management::{
    MemoryRetrieval, MemorySearchLimits, MemoryService, MemoryWrite, SqliteMemory,
    SqliteMemoryPlugin,
};
use codeagent_plugin_session_management::storage::{SqliteStoragePlugin, SqliteStore};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::CallContext;
use std::time::{Duration, Instant};
use tokio::{runtime::Handle, time::timeout};

#[tokio::test]
async fn memory_requires_sqlite_and_searches_the_committed_scope() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let memory_fiber = context
        .spawn(PreparedPlugin::prepare(SqliteMemoryPlugin, ()).unwrap())
        .await
        .unwrap();
    assert!(context.get::<MemoryService>().is_err());

    let store = SqliteStore::open_in_memory().unwrap();
    let writer = SqliteMemory::new(store.clone());
    let now = "2026-11-24T00:00:00Z";
    store.create_workspace("w", "u", "w", "p", now).unwrap();
    let prior_revision = memory_fiber.state().revision;
    let storage_fiber = context
        .spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store).unwrap())
        .await
        .unwrap();
    let memory = timeout(Duration::from_secs(5), async {
        let mut revision = prior_revision;
        loop {
            if let Ok(Some(memory)) = context
                .reflect()
                .get::<MemoryService>(cordis_plugin_sdk::ServiceVisibility::Published)
            {
                break memory;
            }
            revision = memory_fiber.wait_state(revision).await.unwrap().revision;
        }
    })
    .await
    .unwrap();

    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "u".into(),
    );
    call.workspace_id = Some("w".into());
    writer
        .insert(
            &call,
            MemoryWrite {
                document_id: "memory",
                source_type: "session_summary",
                content: "Café",
                content_digest: "digest",
                schema_version: "v1",
                now,
            },
        )
        .unwrap();
    let hits = memory
        .search(
            &call,
            "CAFE",
            MemorySearchLimits {
                max_results: 1,
                max_snippet_bytes: 100,
            },
        )
        .unwrap();
    assert_eq!(hits[0].reference_id, "memory");

    let prior_revision = memory_fiber.state().revision;
    storage_fiber.dispose().await.unwrap();
    timeout(Duration::from_secs(5), async {
        let mut revision = prior_revision;
        while context.get::<MemoryService>().is_ok() {
            revision = memory_fiber.wait_state(revision).await.unwrap().revision;
        }
    })
    .await
    .unwrap();
    memory_fiber.dispose().await.unwrap();
}
