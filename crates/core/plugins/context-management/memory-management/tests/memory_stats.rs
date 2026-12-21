//! SDV for memory-stats persistence, buffering, locking and event integration.
use std::{collections::HashSet, fs, sync::Arc, time::Duration};

use codeagent_plugin_memory_management::memory_stats::{
    MemoryStatsConfig, MemoryStatsPlugin, MemoryStatsStore, cleanup_orphaned_stats,
    compute_recall_shape, degrade_memory_stat, merge_archived_stats, read_memory_stats,
};
use context_management_contracts::memory::{
    DegradeReason, MemoryDeleteEvent, MemoryDeletePayload, MemoryRecallEvent, MemoryRecallPayload,
    MemoryStatEntry, MemoryStatsService, MemoryWriteEvent, MemoryWritePayload,
};
use tempfile::TempDir;

fn stats_path(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join("_recallStats.json")
}

/// SDV for basic read/write and fail-soft missing/corrupt behavior.
/// # Brief
/// Missing and corrupt files return StatsUnavailable; degrade creates and updates directly.
#[test]
fn sdv_read_missing_corrupt_and_degrade_persists_directly() {
    let dir = tempfile::tempdir().unwrap();
    let missing = read_memory_stats(dir.path().to_str().unwrap());
    assert!(matches!(
        missing,
        Err(context_management_contracts::memory::MemoryError::StatsUnavailable)
    ));
    fs::write(stats_path(&dir), "{bad json").unwrap();
    assert!(matches!(
        read_memory_stats(dir.path().to_str().unwrap()),
        Err(context_management_contracts::memory::MemoryError::StatsUnavailable)
    ));
    assert!(matches!(
        degrade_memory_stat(
            dir.path().to_str().unwrap(),
            "a.md",
            DegradeReason::NegativeFeedback
        ),
        Err(context_management_contracts::memory::MemoryError::StatsUnavailable)
    ));
    fs::remove_file(stats_path(&dir)).unwrap();

    degrade_memory_stat(
        dir.path().to_str().unwrap(),
        "a.md",
        DegradeReason::NegativeFeedback,
    )
    .unwrap();
    let stats = read_memory_stats(dir.path().to_str().unwrap()).unwrap();
    let entry = stats.get("a.md").unwrap();
    assert_eq!(entry.recall_count, 0);
    assert_eq!(entry.low_quality_recall_count, 1);
    assert!(entry.last_negative_feedback_at_ms > 0);
}

/// SDV for recall shape calculation and stats entry field compatibility.
/// # Brief
/// RecallShape sums files, recalls, with-recall and never-recalled counts.
#[test]
fn sdv_recall_shape_and_entry_fields() {
    let mut stats = std::collections::HashMap::new();
    stats.insert(
        "a.md".into(),
        MemoryStatEntry {
            recall_count: 3,
            last_accessed_at_ms: 10,
            ..MemoryStatEntry::default()
        },
    );
    stats.insert(
        "b.md".into(),
        MemoryStatEntry {
            recall_count: 0,
            last_accessed_at_ms: 20,
            ..MemoryStatEntry::default()
        },
    );
    let shape = compute_recall_shape(&stats);
    assert_eq!(shape.total_files, 2);
    assert_eq!(shape.total_recalls, 3);
    assert_eq!(shape.files_with_recalls, 1);
    assert_eq!(shape.files_never_recalled, 1);
}

/// SDV for buffered recall events, flush and plugin timer.
/// # Brief
/// Mount the plugin, emit recall events, flush on timer/shutdown and verify persistence.
#[tokio::test]
async fn sdv_plugin_buffers_recalls_and_flushes_on_shutdown() {
    use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
    use cordis_plugin_sdk::Runtime;
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fs_fiber = context
        .plugin(FileSystemPlugin, FileSystemConfig::new(dir.path()))
        .await
        .unwrap();
    let stats_fiber = context
        .plugin(
            MemoryStatsPlugin,
            MemoryStatsConfig {
                flush_interval: Duration::from_millis(20),
            },
        )
        .await
        .unwrap();
    let service = context.get::<MemoryStatsService>().unwrap();
    for _ in 0..2_usize {
        context
            .emit::<MemoryRecallEvent>(
                codeagent_plugin_memory_management::event_envelope::envelope_for::<
                    MemoryRecallEvent,
                    _,
                >(MemoryRecallPayload {
                    memory_dir: dir.path().to_string_lossy().into_owned(),
                    filename: "a.md".into(),
                    source: "workspace".into(),
                }),
            )
            .unwrap();
    }
    // Non-markdown / MEMORY.md events are ignored.
    context
        .emit::<MemoryRecallEvent>(codeagent_plugin_memory_management::event_envelope::envelope_for::<MemoryRecallEvent, _>(MemoryRecallPayload {
            memory_dir: dir.path().to_string_lossy().into_owned(),
            filename: "MEMORY.md".into(),
            source: "workspace".into(),
        }))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    let stats = service
        .call(|svc, _| svc.read_memory_stats(dir.path().to_str().unwrap()))
        .unwrap()
        .unwrap();
    assert_eq!(stats.get("a.md").unwrap().recall_count, 2);
    assert!(!stats.contains_key("MEMORY.md"));

    context
        .emit::<MemoryRecallEvent>(codeagent_plugin_memory_management::event_envelope::envelope_for::<MemoryRecallEvent, _>(MemoryRecallPayload {
            memory_dir: dir.path().to_string_lossy().into_owned(),
            filename: "b.md".into(),
            source: "workspace".into(),
        }))
        .unwrap();
    stats_fiber.dispose().await.unwrap();
    let stats = read_memory_stats(dir.path().to_str().unwrap()).unwrap();
    assert_eq!(stats.get("b.md").unwrap().recall_count, 1);
    assert!(context.get::<MemoryStatsService>().is_err());
    fs_fiber.dispose().await.unwrap();
}

/// SDV for delete/write event subscriptions, remove, cleanup and archive merge.
/// # Brief
/// Verify event-driven cleanup and public cleanup/remove/merge operations.
#[tokio::test]
async fn sdv_cleanup_remove_merge_and_event_handlers() {
    let dir = tempfile::tempdir().unwrap();
    let store = MemoryStatsStore::new(MemoryStatsConfig::default());
    let memory_dir = dir.path().to_str().unwrap();
    fs::write(dir.path().join("a.md"), "x").unwrap();
    store.record_recall(memory_dir, "a.md", "workspace");
    store.record_recall(memory_dir, "orphan.md", "workspace");
    store.flush_all_buffers().unwrap();
    assert!(stats_path(&dir).is_file());

    let existing: HashSet<String> = HashSet::from(["a.md".into()]);
    let removed = cleanup_orphaned_stats(memory_dir, &existing).unwrap();
    assert_eq!(removed, 1);
    let stats = read_memory_stats(memory_dir).unwrap();
    assert!(!stats.contains_key("orphan.md"));
    assert_eq!(cleanup_orphaned_stats(memory_dir, &existing).unwrap(), 0);

    // Buffer removal prevents later flush resurrection.
    store.record_recall(memory_dir, "a.md", "workspace");
    store.remove_memory_stat(memory_dir, "a.md").unwrap();
    store.flush_all_buffers().unwrap();
    assert!(!read_memory_stats(memory_dir).unwrap().contains_key("a.md"));

    let mut map = std::collections::HashMap::new();
    map.insert(
        "foo.md".into(),
        MemoryStatEntry {
            recall_count: 2,
            last_accessed_at_ms: 10,
            low_quality_recall_count: 1,
            ..MemoryStatEntry::default()
        },
    );
    map.insert(
        ".archived/category/foo.md".into(),
        MemoryStatEntry {
            recall_count: 3,
            last_accessed_at_ms: 20,
            low_quality_recall_count: 2,
            ..MemoryStatEntry::default()
        },
    );
    codeagent_plugin_memory_management::memory_stats::write_memory_stats(memory_dir, &map).unwrap();
    let merged = merge_archived_stats(memory_dir).unwrap();
    assert_eq!(merged, 1);
    let stats = read_memory_stats(memory_dir).unwrap();
    assert_eq!(stats.len(), 1);
    let target = stats.get("foo.md").unwrap();
    assert_eq!(target.recall_count, 5);
    assert_eq!(target.last_accessed_at_ms, 20);
    assert_eq!(target.low_quality_recall_count, 3);

    // Event handlers: write event cleans orphans and merges archives; delete removes stats.
    let dir2 = tempfile::tempdir().unwrap();
    fs::write(dir2.path().join("keep.md"), "x").unwrap();
    let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    context
        .plugin(
            codeagent_plugin_fs::FileSystemPlugin,
            codeagent_plugin_fs::FileSystemConfig::new(dir2.path()),
        )
        .await
        .unwrap();
    context
        .plugin(MemoryStatsPlugin, MemoryStatsConfig::default())
        .await
        .unwrap();
    let service = context.get::<MemoryStatsService>().unwrap();
    codeagent_plugin_memory_management::memory_stats::write_memory_stats(
        dir2.path().to_str().unwrap(),
        &std::collections::HashMap::from([
            (
                "keep.md".into(),
                MemoryStatEntry {
                    recall_count: 1,
                    ..MemoryStatEntry::default()
                },
            ),
            (
                "gone.md".into(),
                MemoryStatEntry {
                    recall_count: 2,
                    ..MemoryStatEntry::default()
                },
            ),
        ]),
    )
    .unwrap();
    context
        .emit::<MemoryWriteEvent>(
            codeagent_plugin_memory_management::event_envelope::envelope_for::<MemoryWriteEvent, _>(
                MemoryWritePayload {
                    memory_dir: dir2.path().to_string_lossy().into_owned(),
                    filename: "keep.md".into(),
                    memory_type: "project".into(),
                },
            ),
        )
        .unwrap();
    let stats = service
        .call(|svc, _| svc.read_memory_stats(dir2.path().to_str().unwrap()))
        .unwrap()
        .unwrap();
    assert!(stats.contains_key("keep.md"));
    assert!(!stats.contains_key("gone.md"));
    context
        .emit::<MemoryDeleteEvent>(codeagent_plugin_memory_management::event_envelope::envelope_for::<MemoryDeleteEvent, _>(MemoryDeletePayload {
            memory_dir: dir2.path().to_string_lossy().into_owned(),
            filename: "keep.md".into(),
            reason: "delete".into(),
        }))
        .unwrap();
    let stats = read_memory_stats(dir2.path().to_str().unwrap()).unwrap();
    assert!(!stats.contains_key("keep.md"));
}

/// SDV for concurrent file locking and pending-flush merge.
/// # Brief
/// Concurrent degrade calls serialize so no update is lost.
#[test]
fn sdv_file_lock_serializes_concurrent_degrade() {
    let dir = tempfile::tempdir().unwrap();
    let memory_dir = dir.path().to_str().unwrap().to_string();
    codeagent_plugin_memory_management::memory_stats::write_memory_stats(
        &memory_dir,
        &std::collections::HashMap::from([(
            "a.md".into(),
            MemoryStatEntry {
                recall_count: 16,
                ..MemoryStatEntry::default()
            },
        )]),
    )
    .unwrap();
    let mut handles = Vec::new();
    for _ in 0..16_usize {
        let memory_dir = memory_dir.clone();
        handles.push(std::thread::spawn(move || {
            degrade_memory_stat(&memory_dir, "a.md", DegradeReason::NegativeFeedback).unwrap();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let stats = read_memory_stats(&memory_dir).unwrap();
    let entry = stats.get("a.md").unwrap();
    assert_eq!(entry.recall_count, 0);
    assert_eq!(entry.low_quality_recall_count, 16);

    let store = Arc::new(MemoryStatsStore::new(MemoryStatsConfig::default()));
    let mut writers = Vec::new();
    for _ in 0..4_usize {
        let store = Arc::clone(&store);
        let memory_dir = memory_dir.clone();
        writers.push(std::thread::spawn(move || {
            for _ in 0..25_usize {
                store.record_recall(&memory_dir, "b.md", "workspace");
            }
        }));
    }
    writers.push(std::thread::spawn({
        let store = Arc::clone(&store);
        move || {
            for _ in 0..10_usize {
                let _ = store.flush_all_buffers();
            }
        }
    }));
    for writer in writers {
        writer.join().unwrap();
    }
    store.flush_all_buffers().unwrap();
    let stats = read_memory_stats(&memory_dir).unwrap();
    assert_eq!(stats.get("b.md").unwrap().recall_count, 100);
}
