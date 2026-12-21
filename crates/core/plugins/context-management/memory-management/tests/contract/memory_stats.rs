//! Contract checks for the memory-stats service slot and fail-soft reads.
use std::collections::HashSet;

use codeagent_plugin_memory_management::memory_stats::{
    MemoryStatsConfig, MemoryStatsStore, read_memory_stats,
};
use context_management_contracts::memory::{MemoryError, MemoryStatsService};
use cordis_plugin_sdk::Service;

/// SDV for MemoryStatsService slot identity and missing-file contract.
/// # Brief
/// Missing statistics fail soft with StatsUnavailable and the service slot
/// accepts a store implementation through the public fault-free constructor.
#[test]
fn memory_stats_service_slot_and_missing_file_contract() {
    assert_eq!(MemoryStatsService::NAME, "codeagent.memory.stats");
    let directory = tempfile::tempdir().unwrap();
    let result = read_memory_stats(directory.path().to_str().unwrap());
    assert!(matches!(result, Err(MemoryError::StatsUnavailable)));
    let service = MemoryStatsService::new(Box::new(MemoryStatsStore::new(
        MemoryStatsConfig::default(),
    )));
    assert!(service.flush_all_buffers().is_ok());
    assert_eq!(
        service
            .cleanup_orphaned_stats(directory.path().to_str().unwrap(), &HashSet::new())
            .unwrap(),
        0
    );
    assert_eq!(
        service
            .merge_archived_stats(directory.path().to_str().unwrap())
            .unwrap(),
        0
    );
    let shape = service.log_memory_recall_shape(directory.path().to_str().unwrap());
    assert_eq!(shape.total_files, 0);
}
