//! SDV for experience feedback detection, degradation and index updates.
mod support;

use std::{fs, path::Path, sync::Arc};

use codeagent_plugin_memory_management::memory_experience::{
    MemoryExperience, MemoryExperienceConfig, POSITIVE_PATTERNS, STRONG_NEGATIVE_PATTERNS,
    WEAK_NEGATIVE_PATTERNS, detect_feedback,
};
use codeagent_plugin_memory_management::memory_stats::{read_memory_stats, write_memory_stats};
use context_management_contracts::memory::{
    FeedbackType, MemoryError, MemoryStatEntry, MemoryStats, RetrieveExitReason,
};
use support::{FakeEvents, FakeStats};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn experience_text() -> &'static str {
    "---\ntitle: Rust memory leak\ndescription: leak\ntype: experience\ncategory: debugging\nnature: pitfall\ntier: A\nqualityScore: 90\nkeywords: [rust, memory]\nproblemPatterns: [memory leak]\nupdated_at: \"2024-01-01T00:00:00Z\"\n---\n## 做法\nRestart service\n## 关键信号\nleak\n"
}

#[test]
fn pattern_counts_and_detection_groups() {
    assert_eq!(STRONG_NEGATIVE_PATTERNS.len(), 64_usize);
    assert_eq!(WEAK_NEGATIVE_PATTERNS.len(), 12_usize);
    assert_eq!(POSITIVE_PATTERNS.len(), 15_usize);
    assert!(detect_feedback("普通的问候").is_none());
    let negative = detect_feedback("这个经验不对").unwrap();
    assert_eq!(negative.feedback_type, FeedbackType::Negative);
    let weak = detect_feedback("引用的经验不好").unwrap();
    assert_eq!(weak.feedback_type, FeedbackType::Negative);
    assert_eq!(weak.matched_pattern, "不好");
    let fallthrough = detect_feedback("经验内容有点多余，谢谢").unwrap();
    assert_eq!(fallthrough.feedback_type, FeedbackType::Positive);
    assert_eq!(fallthrough.matched_pattern, "谢谢");
    let positive = detect_feedback("经验很有用").unwrap();
    assert_eq!(positive.feedback_type, FeedbackType::Positive);
}

#[test]
fn apply_feedback_degrades_and_marks_index_with_hit_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("experience_a.md"), experience_text());
    let memory_dir = root.to_string_lossy().into_owned();
    let events = FakeEvents::default();
    let (stats, stats_state) = FakeStats::service(Default::default());
    let experience = MemoryExperience::new(MemoryExperienceConfig {
        force_v2: Some(false),
        ..MemoryExperienceConfig::default()
    })
    .with_stats_service(stats)
    .with_event_emitter(Arc::new(events.clone()));
    experience.rebuild_index(&memory_dir).unwrap();
    experience
        .set_last_experience_hit_paths(vec!["experience_a.md".into()])
        .unwrap();
    assert_eq!(
        experience.get_last_experience_hit_paths().unwrap(),
        vec!["experience_a.md".to_string()]
    );

    let negative = detect_feedback("这个经验不对").unwrap();
    let applied = experience
        .apply_feedback(&memory_dir, vec!["experience_a.md".into()], negative)
        .unwrap();
    assert_eq!(applied.target_files, vec!["experience_a.md".to_string()]);
    assert_eq!(stats_state.lock().unwrap().degraded.len(), 1_usize);
    assert_eq!(stats_state.lock().unwrap().degraded[0].1, "experience_a.md");
    let index = experience.read_experience_index(&memory_dir).unwrap();
    assert_eq!(index.entries[0].low_quality_recall_count, 1_u32);
    assert!(!index.entries[0].positive_feedback);
    assert_eq!(events.state.lock().unwrap().feedback.len(), 1_usize);
    assert_eq!(
        events.state.lock().unwrap().feedback[0].feedback_type,
        "negative"
    );

    let positive = detect_feedback("经验很有用").unwrap();
    experience
        .apply_feedback(&memory_dir, vec!["experience_a.md".into()], positive)
        .unwrap();
    assert_eq!(stats_state.lock().unwrap().degraded.len(), 1_usize);
    let stats = read_memory_stats(&memory_dir).unwrap();
    let stat = stats.get("experience_a.md").unwrap();
    assert_eq!(stat.recall_count, 1_i32);
    assert!(stat.last_positive_feedback_at_ms > 0_u64);
    let index = experience.read_experience_index(&memory_dir).unwrap();
    assert_eq!(index.entries[0].low_quality_recall_count, 1_u32);
    assert!(index.entries[0].positive_feedback);
    assert_eq!(events.state.lock().unwrap().feedback.len(), 2_usize);

    let no_hits = experience
        .apply_feedback(
            &memory_dir,
            Vec::new(),
            detect_feedback("这个经验不对").unwrap(),
        )
        .unwrap();
    assert!(no_hits.target_files.is_empty());
    assert_eq!(events.state.lock().unwrap().feedback.len(), 2_usize);
    assert_eq!(stats_state.lock().unwrap().degraded.len(), 1_usize);
}

#[test]
fn positive_feedback_increments_recall_stats_and_records_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("experience_a.md"), experience_text());
    let memory_dir = root.to_string_lossy().into_owned();
    let initial: MemoryStats = [(
        "experience_a.md".to_owned(),
        MemoryStatEntry {
            recall_count: 2_i32,
            ..MemoryStatEntry::default()
        },
    )]
    .into_iter()
    .collect();
    write_memory_stats(&memory_dir, &initial).unwrap();
    let experience = MemoryExperience::new(MemoryExperienceConfig {
        force_v2: Some(false),
        ..MemoryExperienceConfig::default()
    })
    .with_event_emitter(Arc::new(FakeEvents::default()));
    experience.rebuild_index(&memory_dir).unwrap();

    let positive = detect_feedback("经验很有用").unwrap();
    experience
        .apply_feedback(&memory_dir, vec!["experience_a.md".into()], positive)
        .unwrap();

    let stats = read_memory_stats(&memory_dir).unwrap();
    let stat = stats.get("experience_a.md").unwrap();
    assert_eq!(stat.recall_count, 3_i32);
    assert!(stat.last_positive_feedback_at_ms > 0_u64);
}

#[test]
fn index_lock_failure_leaves_stats_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("experience_a.md"), experience_text());
    let memory_dir = root.to_string_lossy().into_owned();
    let (stats, stats_state) = FakeStats::service(Default::default());
    let experience = MemoryExperience::new(MemoryExperienceConfig {
        force_v2: Some(false),
        ..MemoryExperienceConfig::default()
    })
    .with_stats_service(stats);
    experience.rebuild_index(&memory_dir).unwrap();
    let lock_path = root.join("_experienceIndex.json.lock");
    fs::write(&lock_path, "held").unwrap();

    let negative = detect_feedback("这个经验不对").unwrap();
    let error = experience
        .apply_feedback(&memory_dir, vec!["experience_a.md".into()], negative)
        .unwrap_err();
    assert!(matches!(error, MemoryError::LockFailed(_)));
    assert!(stats_state.lock().unwrap().degraded.is_empty());

    let initial: MemoryStats = [(
        "experience_a.md".to_owned(),
        MemoryStatEntry {
            recall_count: 4_i32,
            last_positive_feedback_at_ms: 7_u64,
            ..MemoryStatEntry::default()
        },
    )]
    .into_iter()
    .collect();
    write_memory_stats(&memory_dir, &initial).unwrap();
    let positive = detect_feedback("经验很有用").unwrap();
    let error = experience
        .apply_feedback(&memory_dir, vec!["experience_a.md".into()], positive)
        .unwrap_err();
    assert!(matches!(error, MemoryError::LockFailed(_)));
    let stats = read_memory_stats(&memory_dir).unwrap();
    let stat = stats.get("experience_a.md").unwrap();
    assert_eq!(stat.recall_count, 4_i32);
    assert_eq!(stat.last_positive_feedback_at_ms, 7_u64);
    let _ = fs::remove_file(&lock_path);
}

#[test]
fn three_negative_feedbacks_hard_filter_retrieval() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("experience_a.md"), experience_text());
    let memory_dir = root.to_string_lossy().into_owned();
    let experience = MemoryExperience::new(MemoryExperienceConfig {
        force_v2: Some(false),
        ..MemoryExperienceConfig::default()
    });
    experience.rebuild_index(&memory_dir).unwrap();
    for _ in 0..3_i32 {
        let result = detect_feedback("这个经验不对").unwrap();
        experience
            .apply_feedback(&memory_dir, vec!["experience_a.md".into()], result)
            .unwrap();
    }
    let index = experience.read_experience_index(&memory_dir).unwrap();
    assert_eq!(index.entries[0].low_quality_recall_count, 3_u32);
    let retrieved = experience
        .retrieve_experiences("rust memory leak", &memory_dir, None)
        .unwrap();
    assert!(retrieved.experiences.is_empty());
    assert_eq!(retrieved.exit_reason, RetrieveExitReason::NoCandidates);
}
