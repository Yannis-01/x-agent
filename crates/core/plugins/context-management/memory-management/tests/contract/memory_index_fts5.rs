//! Contract checks for the FTS5 implementation against the memory index port.
use codeagent_plugin_memory_management::memory_index_fts5::{DESCRIPTOR, Fts5Index, PLUGIN_ID};
use context_management_contracts::memory::{
    FindRelevantMemoriesOptions, MemoryIndex, MemoryIndexService,
};
use cordis_plugin_sdk::Service;

/// SDV for MemoryIndex trait behavior and slot identity.
/// # Brief
/// An empty memory directory returns an empty result through the contract
/// trait while the implementation registers under its own plugin identity.
#[test]
fn fts5_index_implements_memory_index_contract() {
    let directory = tempfile::tempdir().unwrap();
    let index = Fts5Index::new();
    let hits = MemoryIndex::find_relevant(
        &index,
        "rust memory",
        directory.path().to_str().unwrap(),
        &FindRelevantMemoriesOptions::default(),
    )
    .unwrap();
    assert!(hits.is_empty());
    assert_eq!(MemoryIndexService::NAME, "codeagent.memory.index");
    assert_eq!(PLUGIN_ID, "memory_management");
    assert_eq!(
        DESCRIPTOR.crate_name,
        Some("codeagent_plugin_memory_management")
    );
}
