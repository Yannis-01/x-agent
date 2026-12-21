//! Tests for memory-eliminate pure eviction, scanning, events and sync limit enforcement.

use std::{
    collections::HashMap,
    fs::{self, File},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use codeagent_plugin_memory_management::memory_eliminate::{
    InlineSpawner, MemoryEliminate, MemoryEliminateEventEmitter, classify_eviction,
    count_memory_files, default_memory_dir, enforce_memory_limit_with_stats,
    evict_memories_with_stats, is_memory_file_relative, parse_eviction_config, scan_memory_files,
};
use configuration_and_feature_flags_contracts::settings::{Document, SettingsValue};
use context_management_contracts::{
    CancellationToken,
    memory::{
        EvictionConfig, MemoryDeletePayload, MemoryEliminateApi, MemoryStatEntry, MemoryStats,
    },
};

const DAY_MS: i64 = 86_400_000_i64;

#[derive(Default)]
struct RecordingEmitter {
    deletes: Arc<Mutex<Vec<MemoryDeletePayload>>>,
}

impl MemoryEliminateEventEmitter for RecordingEmitter {
    fn emit_delete(&self, payload: MemoryDeletePayload) {
        self.deletes.lock().unwrap().push(payload);
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn write_file(dir: &std::path::Path, name: &str, mtime_ms_ago: i64) {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, "---\ndescription: test\n---\nbody").unwrap();
    let modified = SystemTime::now() - Duration::from_millis(mtime_ms_ago.max(0) as u64);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
}

fn stat(recall_count: i32, last_accessed_days_ago: i64, now: i64) -> MemoryStatEntry {
    MemoryStatEntry {
        recall_count,
        last_accessed_at_ms: (now - last_accessed_days_ago * DAY_MS).max(0) as u64,
        low_quality_recall_count: 0,
        last_negative_feedback_at_ms: 0,
        last_positive_feedback_at_ms: 0,
        low_quality_hit_count: 0,
    }
}

#[test]
fn eviction_config_parses_and_sanitizes_invalid_values() {
    assert_eq!(EvictionConfig::default().max_files, 150_i32);
    let mut document = Document::new();
    let mut block = Document::new();
    block.insert(
        "maxAgeDays".into(),
        SettingsValue::from(serde_json::json!(20)),
    );
    block.insert(
        "minRecallCount".into(),
        SettingsValue::from(serde_json::json!(2)),
    );
    block.insert(
        "protectionDays".into(),
        SettingsValue::from(serde_json::json!(5)),
    );
    block.insert(
        "maxFiles".into(),
        SettingsValue::from(serde_json::json!(100)),
    );
    document.insert("autoMemoryEviction".into(), SettingsValue::Object(block));
    let parsed = parse_eviction_config(&document);
    assert_eq!(parsed.max_age_days, 20_i32);
    assert_eq!(parsed.min_recall_count, 2_i32);
    assert_eq!(parsed.protection_days, 5_i32);
    assert_eq!(parsed.max_files, 100_i32);

    let invalid = EvictionConfig {
        max_age_days: 0,
        min_recall_count: -1,
        protection_days: 0,
        max_files: 0,
    }
    .sanitized();
    assert_eq!(invalid, EvictionConfig::default());
}

#[test]
fn scan_and_count_exclude_index_hidden_archive_and_non_markdown() {
    let temp = tempfile::tempdir().unwrap();
    write_file(temp.path(), "a.md", 1_000_i64);
    write_file(temp.path(), "nested/b.md", 2_000_i64);
    write_file(temp.path(), "MEMORY.md", 1_000_i64);
    write_file(temp.path(), ".hidden.md", 1_000_i64);
    write_file(temp.path(), ".archive/old.md", 1_000_i64);
    write_file(temp.path(), "notes.txt", 1_000_i64);
    let files = scan_memory_files(&temp.path().to_string_lossy()).unwrap();
    assert_eq!(files.len(), 2_usize);
    assert_eq!(
        count_memory_files(&temp.path().to_string_lossy()).unwrap(),
        2_u32
    );
    assert!(is_memory_file_relative("a.md"));
    assert!(is_memory_file_relative("nested/b.md"));
    assert!(!is_memory_file_relative("MEMORY.md"));
    assert!(!is_memory_file_relative(".archive/a.md"));
    assert!(!is_memory_file_relative("notes.txt"));
    assert!(count_memory_files(&temp.path().join("missing").to_string_lossy()).is_err());
}

#[test]
fn tiered_classification_respects_thresholds_and_protection_window() {
    let now = 1_000_i64 * DAY_MS;
    let config = EvictionConfig::default();
    let old = 20_i64 * DAY_MS;
    let young = 2_i64 * DAY_MS;
    let tier1 = classify_eviction(old, 1_i32, 4_i64, now, config, 1_u8);
    assert!(tier1.should_evict);
    assert_eq!(tier1.tier, Some(1_u8));
    let tier1_high_recall = classify_eviction(old, 3_i32, 4_i64, now, config, 1_u8);
    assert!(!tier1_high_recall.should_evict);

    let mid_age = 8_i64 * DAY_MS;
    let tier1_mid = classify_eviction(mid_age, 1_i32, 4_i64, now, config, 1_u8);
    assert!(!tier1_mid.should_evict);
    let tier2_mid = classify_eviction(mid_age, 1_i32, 4_i64, now, config, 2_u8);
    assert!(tier2_mid.should_evict);
    assert_eq!(tier2_mid.tier, Some(2_u8));
    let tier2_recall2 = classify_eviction(mid_age, 2_i32, 4_i64, now, config, 2_u8);
    assert!(!tier2_recall2.should_evict);

    let tier3 = classify_eviction(mid_age, 100_i32, 4_i64, now, config, 3_u8);
    assert!(tier3.should_evict);
    let protected = classify_eviction(young, 0_i32, 4_i64, now, config, 3_u8);
    assert!(!protected.should_evict);
    assert_eq!(protected.reason, "protected");
}

#[test]
fn evict_memories_evicts_until_limit_and_emits_delete_events() {
    let temp = tempfile::tempdir().unwrap();
    let now = now_ms();
    let old = 20_i64 * DAY_MS;
    write_file(temp.path(), "protected.md", DAY_MS);
    write_file(temp.path(), "old1.md", old);
    write_file(temp.path(), "old2.md", old);
    write_file(temp.path(), "old3.md", old);
    let mut stats = HashMap::new();
    stats.insert("protected.md".to_string(), stat(0_i32, 1_i64, now));
    stats.insert("old1.md".to_string(), stat(0_i32, 8_i64, now));
    stats.insert("old2.md".to_string(), stat(0_i32, 7_i64, now));
    stats.insert("old3.md".to_string(), stat(0_i32, 9_i64, now));
    let emitter = RecordingEmitter::default();
    let config = EvictionConfig {
        max_files: 2_i32,
        ..EvictionConfig::default()
    };
    let result = evict_memories_with_stats(
        &temp.path().to_string_lossy(),
        config,
        &stats,
        now,
        &emitter,
        "auto_eviction",
    )
    .unwrap();
    assert_eq!(result.evicted_count, 2_u32);
    assert!(temp.path().join("protected.md").exists());
    let deletes = emitter.deletes.lock().unwrap();
    assert_eq!(deletes.len(), 2_usize);
    assert!(deletes.iter().all(|event| event.reason == "auto_eviction"));
    assert!(
        deletes
            .iter()
            .all(|event| event.memory_dir.contains("memory") || !event.memory_dir.is_empty())
    );
    let remaining = count_memory_files(&temp.path().to_string_lossy()).unwrap();
    assert!(remaining <= 2_u32);
}

#[test]
fn enforce_memory_limit_is_noop_below_threshold_and_unavailable_dir() {
    let temp = tempfile::tempdir().unwrap();
    write_file(temp.path(), "a.md", DAY_MS);
    write_file(temp.path(), "b.md", DAY_MS);
    let emitter = RecordingEmitter::default();
    let config = EvictionConfig::default();
    let stats = MemoryStats::new();
    let result = enforce_memory_limit_with_stats(
        &temp.path().to_string_lossy(),
        &CancellationToken::new(),
        config,
        &stats,
        now_ms(),
        &emitter,
    )
    .unwrap();
    assert_eq!(result.evicted_count, 0_u32);
    assert!(result.tiers_used.is_empty());
    assert!(emitter.deletes.lock().unwrap().is_empty());

    let missing = temp.path().join("missing");
    let result = enforce_memory_limit_with_stats(
        &missing.to_string_lossy(),
        &CancellationToken::new(),
        config,
        &stats,
        now_ms(),
        &emitter,
    )
    .unwrap();
    assert_eq!(result.evicted_count, 0_u32);
}

#[test]
fn enforce_memory_limit_rescans_tiers_and_handles_cancel() {
    let temp = tempfile::tempdir().unwrap();
    let now = now_ms();
    let old = 20_i64 * DAY_MS;
    for index in 0..5_u32 {
        write_file(temp.path(), &format!("old{index}.md"), old);
    }
    let mut stats = HashMap::new();
    for index in 0..5_u32 {
        stats.insert(
            format!("old{index}.md"),
            stat(0_i32, index as i64 + 4_i64, now),
        );
    }
    let emitter = RecordingEmitter::default();
    let config = EvictionConfig {
        max_files: 2_i32,
        ..EvictionConfig::default()
    };
    let result = enforce_memory_limit_with_stats(
        &temp.path().to_string_lossy(),
        &CancellationToken::new(),
        config,
        &stats,
        now,
        &emitter,
    )
    .unwrap();
    assert_eq!(result.evicted_count, 3_u32);
    assert_eq!(result.tiers_used, vec![1_u8]);
    assert_eq!(emitter.deletes.lock().unwrap().len(), 3_usize);
    assert_eq!(
        count_memory_files(&temp.path().to_string_lossy()).unwrap(),
        2_u32
    );

    let temp2 = tempfile::tempdir().unwrap();
    for index in 0..4_u32 {
        write_file(temp2.path(), &format!("f{index}.md"), old);
    }
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let emitter2 = RecordingEmitter::default();
    let result = enforce_memory_limit_with_stats(
        &temp2.path().to_string_lossy(),
        &cancelled,
        EvictionConfig {
            max_files: 1_i32,
            ..EvictionConfig::default()
        },
        &stats,
        now,
        &emitter2,
    )
    .unwrap();
    assert_eq!(result.evicted_count, 0_u32);
    assert!(result.tiers_used.is_empty());
}

#[test]
fn default_memory_dir_is_derived_from_directory() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("project");
    fs::create_dir_all(dir.join(".git")).unwrap();
    let resolved = default_memory_dir(&dir.to_string_lossy());
    assert!(resolved.ends_with("memory"));
    assert!(resolved.contains("projects"));
}

#[test]
fn memory_eliminate_service_observe_and_config_update() {
    let temp = tempfile::tempdir().unwrap();
    write_file(temp.path(), "a.md", 1_000_i64);
    let emitter = RecordingEmitter::default();
    let service = MemoryEliminate::new(EvictionConfig::default(), None, Arc::new(emitter));
    let count = service
        .observe_directory(&temp.path().to_string_lossy())
        .unwrap();
    assert_eq!(count, 1_u32);
    let updated = EvictionConfig {
        max_files: 7_i32,
        ..EvictionConfig::default()
    };
    service.update_eviction_config(updated);
    assert_eq!(service.eviction_config().max_files, 7_i32);
}

#[test]
fn trigger_auto_eviction_checks_threshold_and_evicts_fire_and_forget() {
    let temp = tempfile::tempdir().unwrap();
    let now = now_ms();
    for index in 0..4_u32 {
        write_file(temp.path(), &format!("old{index}.md"), 20_i64 * DAY_MS);
    }
    let emitter = RecordingEmitter::default();
    let deletes = Arc::clone(&emitter.deletes);
    let service = MemoryEliminate::new(
        EvictionConfig {
            max_files: 2_i32,
            ..EvictionConfig::default()
        },
        None,
        Arc::new(emitter),
    )
    .with_spawner(Arc::new(InlineSpawner));
    let dir = temp.path().to_string_lossy().into_owned();
    service.trigger_auto_eviction(&dir);
    assert_eq!(count_memory_files(&dir).unwrap(), 2_u32);
    assert_eq!(deletes.lock().unwrap().len(), 2_usize);
    assert!(
        deletes
            .lock()
            .unwrap()
            .iter()
            .all(|event| event.reason == "auto_eviction")
    );
    let _ = (now, stat);
    service.trigger_auto_eviction(&dir);
    assert_eq!(count_memory_files(&dir).unwrap(), 2_u32);
}

#[test]
fn enforce_uses_tier2_and_tier3_after_tier1_exhaustion() {
    let temp = tempfile::tempdir().unwrap();
    let now = now_ms();
    write_file(temp.path(), "mid1.md", 8_i64 * DAY_MS);
    write_file(temp.path(), "mid2.md", 8_i64 * DAY_MS);
    write_file(temp.path(), "old_high_recall.md", 20_i64 * DAY_MS);
    write_file(temp.path(), "recent.md", DAY_MS);
    let mut stats = HashMap::new();
    stats.insert("mid1.md".to_string(), stat(1_i32, 10_i64, now));
    stats.insert("mid2.md".to_string(), stat(1_i32, 9_i64, now));
    stats.insert("old_high_recall.md".to_string(), stat(9_i32, 20_i64, now));
    stats.insert("recent.md".to_string(), stat(0_i32, 0_i64, now));
    let emitter = RecordingEmitter::default();
    let result = enforce_memory_limit_with_stats(
        &temp.path().to_string_lossy(),
        &CancellationToken::new(),
        EvictionConfig {
            max_files: 1_i32,
            ..EvictionConfig::default()
        },
        &stats,
        now,
        &emitter,
    )
    .unwrap();
    assert_eq!(result.evicted_count, 3_u32);
    assert_eq!(result.tiers_used, vec![2_u8, 3_u8]);
    assert!(temp.path().join("recent.md").exists());
}
