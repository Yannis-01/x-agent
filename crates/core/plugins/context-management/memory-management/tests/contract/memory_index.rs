//! Contract checks for the memory-index service slot and registry adapter.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use codeagent_plugin_memory_management::memory_index::{DESCRIPTOR, PLUGIN_ID};
use context_management_contracts::memory::{
    FindRelevantMemoriesOptions, MemoryError, MemoryIndex, MemoryIndexApi, MemoryIndexService,
    RelevantMemory,
};
use cordis_plugin_sdk::Service;

/// SDV for service slot identity and fail-soft error shape.
/// # Brief
/// The contract plugin publishes under the documented slot and exposes
/// stable error kinds without depending on another plugin implementation.
#[test]
fn memory_index_service_slot_and_error_kind_match_contract() {
    assert_eq!(MemoryIndexService::NAME, "codeagent.memory.index");
    assert_eq!(PLUGIN_ID, "memory_management");
    assert_eq!(
        DESCRIPTOR.crate_name,
        Some("codeagent_plugin_memory_management")
    );
    assert_eq!(MemoryError::Internal("probe".into()).kind(), "internal");
    assert_eq!(MemoryError::IndexUnavailable.kind(), "index_unavailable");
}

#[derive(Default)]
struct FakeIndexApi {
    registered: Arc<AtomicUsize>,
    unregistered: Arc<AtomicUsize>,
    queried: Arc<AtomicUsize>,
}

impl MemoryIndexApi for FakeIndexApi {
    fn register_index(&self, _: Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        self.registered.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn unregister_index(&self, _: &Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        self.unregistered.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn find_relevant(
        &self,
        _: &str,
        _: &str,
        _: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError> {
        self.queried.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
}

struct DummyIndex;

impl MemoryIndex for DummyIndex {
    fn find_relevant(
        &self,
        _: &str,
        _: &str,
        _: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError> {
        Ok(Vec::new())
    }
}

/// SDV for complete MemoryIndexService delegation.
/// # Brief
/// register_index/unregister_index/find_relevant all reach the wrapped API.
#[test]
fn memory_index_service_forwards_all_api_methods() {
    let registered = Arc::new(AtomicUsize::new(0));
    let unregistered = Arc::new(AtomicUsize::new(0));
    let queried = Arc::new(AtomicUsize::new(0));
    let service = MemoryIndexService::new(Box::new(FakeIndexApi {
        registered: Arc::clone(&registered),
        unregistered: Arc::clone(&unregistered),
        queried: Arc::clone(&queried),
    }));
    let index: Arc<dyn MemoryIndex> = Arc::new(DummyIndex);
    assert!(service.register_index(Arc::clone(&index)).is_ok());
    assert!(service.unregister_index(&index).is_ok());
    assert!(
        service
            .find_relevant("q", ".", &FindRelevantMemoriesOptions::default())
            .unwrap()
            .is_empty()
    );
    assert_eq!(registered.load(Ordering::SeqCst), 1_usize);
    assert_eq!(unregistered.load(Ordering::SeqCst), 1_usize);
    assert_eq!(queried.load(Ordering::SeqCst), 1_usize);
}
