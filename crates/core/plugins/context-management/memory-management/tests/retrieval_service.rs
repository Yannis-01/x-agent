//! 可替换记忆实现通过同一个类型化 Service 接入，并接受运行代次约束。

use codeagent_plugin_memory_management::{
    MemoryCandidate, MemoryError, MemoryRetrieval, MemorySearchLimits, MemoryService, MemoryWrite,
    SqliteMemory, SqliteMemoryPlugin,
};
use codeagent_plugin_session_management::storage::{SqliteStoragePlugin, SqliteStore};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, PreparedPlugin, ResourceError, Runtime,
};
use core_contracts::CallContext;
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::runtime::Handle;

struct TestRetriever {
    reference: &'static str,
    calls: Arc<AtomicUsize>,
}

impl MemoryRetrieval for TestRetriever {
    fn search(
        &self,
        context: &CallContext,
        query: &str,
        limits: MemorySearchLimits,
    ) -> Result<Vec<MemoryCandidate>, MemoryError> {
        assert_eq!(context.workspace_id.as_ref().unwrap().as_str(), "workspace");
        assert_eq!(limits.max_results, 1);
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(vec![MemoryCandidate {
            reference_id: self.reference.into(),
            session_id: context
                .session_id
                .as_ref()
                .map(|session| session.as_str().into()),
            source_type: "fixture".into(),
            snippet: query.into(),
            rank: 1.0,
        }])
    }
}

struct TestMemoryPlugin;

impl Plugin for TestMemoryPlugin {
    type Config = (&'static str, Arc<AtomicUsize>);
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "fixture.memory.alternative"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        codeagent_plugin_memory_management::publish_memory(
            &context,
            TestRetriever {
                reference: input.0,
                calls: input.1.clone(),
            },
        )?;
        Ok(())
    }
}

#[tokio::test]
async fn retrieval_slot_accepts_replacement_and_withdrawal_rejects_old_calls() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "subject".into(),
    );
    call.workspace_id = Some("workspace".into());
    let limits = MemorySearchLimits {
        max_results: 1,
        max_snippet_bytes: 64,
    };

    let first = context
        .spawn(PreparedPlugin::prepare(TestMemoryPlugin, ("first", calls.clone())).unwrap())
        .await
        .unwrap();
    // Retain a value snapshot to test the backend after Cordis withdrawal.
    let retired = context
        .get::<MemoryService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let mut no_workspace = call.clone();
    no_workspace.workspace_id = None;
    assert!(matches!(
        retired.search(&no_workspace, "match", limits),
        Err(MemoryError::MissingScope)
    ));
    assert_eq!(
        retired.search(&call, "match", limits).unwrap()[0].reference_id,
        "first"
    );
    first.dispose().await.unwrap();
    assert!(context.get::<MemoryService>().is_err());
    assert!(matches!(
        retired.search(&call, "match", limits),
        Err(MemoryError::Unavailable)
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    let store = SqliteStore::open_in_memory().unwrap();
    let now = "2026-11-24T00:00:00Z";
    store
        .create_workspace("workspace", "subject", "/fixture", "default", now)
        .unwrap();
    SqliteMemory::new(store.clone())
        .insert(
            &call,
            MemoryWrite {
                document_id: "replacement",
                source_type: "session_summary",
                content: "match",
                content_digest: "digest",
                schema_version: "v1",
                now,
            },
        )
        .unwrap();
    let storage = context
        .spawn(PreparedPlugin::prepare(SqliteStoragePlugin, store).unwrap())
        .await
        .unwrap();
    let second = context
        .spawn(PreparedPlugin::prepare(SqliteMemoryPlugin, ()).unwrap())
        .await
        .unwrap();
    let replacement = context.get::<MemoryService>().unwrap();
    assert_eq!(
        replacement
            .call(|replacement, _| replacement.search(&call, "match", limits))
            .unwrap()
            .unwrap()[0]
            .reference_id,
        "replacement"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    second.dispose().await.unwrap();
    storage.dispose().await.unwrap();
}
