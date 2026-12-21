//! SDV for memory-index contract plugin lifecycle and registry behavior.
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use codeagent_plugin_memory_management::memory_index::{Factory, MemoryIndexPlugin};
use context_management_contracts::memory::{
    FindRelevantMemoriesOptions, MemoryError, MemoryIndex, MemoryIndexService, RelevantMemory,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use core_contracts::CancellationToken;

struct FakeIndex {
    calls: Arc<AtomicUsize>,
    result: Vec<RelevantMemory>,
}

impl MemoryIndex for FakeIndex {
    fn find_relevant(
        &self,
        _query: &str,
        _memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if opts
            .cancel_signal
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Ok(Vec::new());
        }
        Ok(self.result.clone())
    }
}

fn hit(path: &str) -> RelevantMemory {
    RelevantMemory {
        path: path.into(),
        mtime_ms: 7,
        description: "fake memory".into(),
        score_ratio: 1.0,
    }
}

struct Foreign;
impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        "test.foreign.memory-index"
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), std::io::Error> {
        Ok(())
    }
}

async fn mount() -> (Runtime, cordis_plugin_sdk::FiberHandle) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let fiber = runtime
        .context()
        .plugin(MemoryIndexPlugin, ())
        .await
        .unwrap();
    (runtime, fiber)
}

/// SDV for memory-index registry behavior.
/// # Brief
/// Mount the plugin, verify empty fallback, registration dispatch, cancellation,
/// duplicate registration rejection, unregistration and disposal.
#[tokio::test]
async fn sdv_registry_dispatches_and_degrades_empty() {
    let (runtime, fiber) = mount().await;
    let context = runtime.context();
    let service = context.get::<MemoryIndexService>().unwrap();
    let opts = FindRelevantMemoriesOptions::default();
    let empty = service
        .call(|svc, _| svc.find_relevant("query", "/mem", &opts))
        .unwrap()
        .unwrap();
    assert!(empty.is_empty());

    let calls = Arc::new(AtomicUsize::new(0));
    let first: Arc<dyn MemoryIndex> = Arc::new(FakeIndex {
        calls: Arc::clone(&calls),
        result: vec![hit("/mem/a.md")],
    });
    service
        .call(|svc, _| svc.register_index(Arc::clone(&first)))
        .unwrap()
        .unwrap();
    let hits = service
        .call(|svc, _| svc.find_relevant("query", "/mem", &opts))
        .unwrap()
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "/mem/a.md");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let cancelled = FindRelevantMemoriesOptions {
        cancel_signal: Some(CancellationToken::new()),
        ..FindRelevantMemoriesOptions::default()
    };
    if let Some(token) = cancelled.cancel_signal.as_ref() {
        token.cancel();
    }
    let empty = service
        .call(|svc, _| svc.find_relevant("query", "/mem", &cancelled))
        .unwrap()
        .unwrap();
    assert!(empty.is_empty());

    let second: Arc<dyn MemoryIndex> = Arc::new(FakeIndex {
        calls: Arc::new(AtomicUsize::new(0)),
        result: vec![hit("/mem/b.md")],
    });
    let error = service
        .call(|svc, _| svc.register_index(second))
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, MemoryError::Internal(_)));

    service
        .call(|svc, _| svc.unregister_index(&first))
        .unwrap()
        .unwrap();
    let empty = service
        .call(|svc, _| svc.find_relevant("query", "/mem", &opts))
        .unwrap()
        .unwrap();
    assert!(empty.is_empty());

    fiber.dispose().await.unwrap();
    assert!(context.get::<MemoryIndexService>().is_err());
}

/// SDV for memory-index factory ownership guard.
/// # Brief
/// A foreign component is rejected before apply runs.
#[tokio::test]
async fn sdv_factory_rejects_foreign_component() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner must be rejected");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

/// SDV for descriptor identity.
/// # Brief
/// The catalog resolves the plugin ID to this crate.
#[test]
fn sdv_descriptor_matches_catalog() {
    assert_eq!(
        codeagent_plugin_memory_management::memory_index::PLUGIN_ID,
        "memory_management"
    );
    assert_eq!(
        codeagent_plugin_memory_management::memory_index::DESCRIPTOR.crate_name,
        Some("codeagent_plugin_memory_management")
    );
}
