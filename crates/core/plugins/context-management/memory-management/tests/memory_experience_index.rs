//! SDV for experience index reading, self-healing, legacy rebuild and backfill.
mod support;

use std::{fs, path::Path};

use codeagent_plugin_memory_management::memory_experience::{
    MemoryExperience, MemoryExperienceConfig, build_refine_prompt, compute_index_stats,
    is_index_corrupted, read_experience_index, rebuild_experience_index,
};
use context_management_contracts::memory::{ExperienceIndex, MemoryError};
use support::{FakeEvents, stats_entry};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn valid_experience(title: &str, keywords: &str) -> String {
    format!(
        "---\ntitle: {title}\ndescription: {title} description\ntype: experience\ncategory: debugging\nnature: pitfall\ntier: A\nqualityScore: 90\nkeywords: [{keywords}]\nproblemPatterns: [memory leak]\nupdated_at: \"2024-01-01T00:00:00Z\"\n---\n## 做法\nRestart the service after clearing the leak.\n## 关键信号\nERR_404 memory leak\n## 场景\nRust memory leak debugging\n## 证据或例子\nObserved with tests.\n"
    )
}

fn service(v2: bool) -> MemoryExperience {
    MemoryExperience::new(MemoryExperienceConfig {
        force_v2: Some(v2),
        ..MemoryExperienceConfig::default()
    })
}

#[test]
fn rebuild_heals_and_preserves_fields() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("experience_a.md"),
        &valid_experience("Rust memory leak", "rust, memory"),
    );
    write(
        &root.join("experience_b.md"),
        &valid_experience("Build cache", "build, cache"),
    );
    write(
        &root.join("experience_invalid.md"),
        "---\ntitle: Bad\ntype: experience\ncategory: debugging\n---\nmissing nature\n",
    );
    write(
        &root.join("experience_other.md"),
        "---\ntitle: Other\ntype: project\ncategory: debugging\nnature: pitfall\ntier: A\n---\nnot experience\n",
    );
    let memory_dir = root.to_string_lossy().into_owned();
    let experience = service(true);
    experience.rebuild_index(&memory_dir).unwrap();
    let index = experience.read_experience_index(&memory_dir).unwrap();
    assert_eq!(index.entries.len(), 2_usize);
    assert_eq!(index.active_count, 2_u32);
    assert!(!is_index_corrupted(&index));
    let lexical = experience.read_lexical_index(&memory_dir).unwrap();
    assert_eq!(lexical.total_entries, 2_u32);
    assert!(lexical.df.contains_key("rust"));
    assert!(
        lexical
            .avg_field_length
            .get("title")
            .copied()
            .unwrap_or(0.0)
            > 0.0
    );

    let mut stored = index.clone();
    stored.entries[0].updated_at = serde_json::json!(1234_i64);
    stored.entries[0].low_quality_recall_count = 2_u32;
    stored.entries[0].positive_feedback = true;
    fs::write(
        root.join("_experienceIndex.json"),
        serde_json::to_vec_pretty(&stored).unwrap(),
    )
    .unwrap();
    fs::write(root.join("lexical-v1.json"), "{corrupt").unwrap();
    let lexical = experience.read_lexical_index(&memory_dir).unwrap();
    assert_eq!(lexical.entries.len(), 2_usize);
    let rebuilt_index = experience.read_experience_index(&memory_dir).unwrap();
    let preserved = rebuilt_index
        .entries
        .iter()
        .find(|entry| entry.filename == "experience_a.md")
        .expect("entry preserved");
    assert_eq!(preserved.updated_at, serde_json::json!(1234_i64));
    assert_eq!(preserved.low_quality_recall_count, 2_u32);
    assert!(preserved.positive_feedback);
    assert!(
        lexical
            .entries
            .iter()
            .any(|entry| entry.filename == "experience_a.md"
                && entry.updated_at == serde_json::json!(1234_i64)
                && entry.low_quality_recall_count == 2_u32
                && entry.positive_feedback)
    );

    fs::write(root.join("_experienceIndex.json"), "{broken").unwrap();
    let healed = experience.read_experience_index(&memory_dir).unwrap();
    assert_eq!(healed.entries.len(), 2_usize);
    assert!(!is_index_corrupted(&healed));
}

#[test]
fn legacy_rebuild_defaults_penalty_and_archived_count() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("experience_legacy.md"),
        "---\ncategory: debugging\nnature: pitfall\nqualityScore: 80\nkeywords: [rust]\nupdated_at: \"2024-02-02T00:00:00Z\"\n---\nbody\n",
    );
    write(
        &root.join("experience_second.md"),
        "---\nname: Second title\ncategory: testing\nnature: technique\ntier: A\nquality_score: 70\n---\nbody\n",
    );
    write(&root.join(".archived/debugging/old.md"), "archived\n");
    let existing = ExperienceIndex {
        entries: vec![
            serde_json::from_value(serde_json::json!({
                "filename": "experience_legacy.md",
                "title": "legacy",
                "category": "debugging",
                "nature": "pitfall",
                "tier": "B",
                "qualityScore": 80.0,
                "keywords": ["rust"],
                "problemPatterns": [],
                "updatedAt": "2024-02-02T00:00:00Z",
                "lowQualityRecallCount": 1,
                "positiveFeedback": true
            }))
            .unwrap(),
        ],
        ..ExperienceIndex::default()
    };
    fs::write(
        root.join("_experienceIndex.json"),
        serde_json::to_vec_pretty(&existing).unwrap(),
    )
    .unwrap();
    rebuild_experience_index(&root.to_string_lossy()).unwrap();
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("_experienceIndex.json")).unwrap()).unwrap();
    assert_eq!(raw["archivedCount"], 1_i64);
    let entries = raw["entries"].as_array().unwrap();
    let first = entries
        .iter()
        .find(|entry| entry["filename"] == "experience_legacy.md")
        .unwrap();
    assert_eq!(first["tier"], "B");
    assert_eq!(first["title"], "experience_legacy");
    assert!(first["updatedAt"].is_string());
    assert_eq!(first["qualityScore"], 72.0_f64);
    assert_eq!(first["lowQualityRecallCount"], 1_i64);
    assert_eq!(first["positiveFeedback"], true);
    let second = entries
        .iter()
        .find(|entry| entry["filename"] == "experience_second.md")
        .unwrap();
    assert_eq!(second["title"], "Second title");
    assert_eq!(second["tier"], "A");
}

#[test]
fn backfills_missing_low_quality_from_stats() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("experience_a.md"),
        &valid_experience("Rust leak", "rust"),
    );
    let mut old_index = serde_json::json!({
        "lastUpdated": "2024-01-01T00:00:00Z",
        "activeCount": 1,
        "archivedCount": 0,
        "entries": [{
            "filename": "experience_a.md",
            "title": "Rust leak",
            "category": "debugging",
            "nature": "pitfall",
            "tier": "A",
            "qualityScore": 90.0,
            "keywords": ["rust"],
            "problemPatterns": ["memory leak"],
            "updatedAt": "2024-01-01T00:00:00Z"
        }]
    });
    fs::write(
        root.join("_experienceIndex.json"),
        serde_json::to_vec_pretty(&old_index).unwrap(),
    )
    .unwrap();
    let (stats_service, _state) = support::FakeStats::service(stats_entry("experience_a.md", 2));
    let experience = MemoryExperience::new(MemoryExperienceConfig {
        force_v2: Some(false),
        ..MemoryExperienceConfig::default()
    })
    .with_stats_service(stats_service);
    let index = experience
        .read_experience_index(&root.to_string_lossy())
        .unwrap();
    assert_eq!(index.entries[0].low_quality_recall_count, 2_u32);
    let mut root_dir = root.to_path_buf();
    let _ = &mut root_dir;
    let raw: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("_experienceIndex.json")).unwrap()).unwrap();
    assert_eq!(raw["entries"][0]["lowQualityRecallCount"], 2_i64);

    old_index["entries"][0]
        .as_object_mut()
        .unwrap()
        .remove("qualityScore");
    fs::write(
        root.join("_experienceIndex.json"),
        serde_json::to_vec_pretty(&old_index).unwrap(),
    )
    .unwrap();
    let (other_stats, _) = support::FakeStats::service(stats_entry("other.md", 5));
    let missing =
        read_experience_index(&root.to_string_lossy(), Some(other_stats.as_ref())).unwrap();
    assert_eq!(missing.entries[0].low_quality_recall_count, 0_u32);
}

#[test]
fn list_get_delete_and_refine_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("experience_a.md"),
        &valid_experience("Rust leak", "rust"),
    );
    write(
        &root.join("experience_b.md"),
        &valid_experience("Build cache", "build"),
    );
    let memory_dir = root.to_string_lossy().into_owned();
    let events = FakeEvents::default();
    let experience = service(true).with_event_emitter(std::sync::Arc::new(events.clone()));
    experience.rebuild_index(&memory_dir).unwrap();
    let page = experience
        .list_experiences(&memory_dir, Some(1), Some(0))
        .unwrap();
    assert_eq!(page.total, 2_u32);
    assert_eq!(page.files.len(), 1_usize);
    assert!(page.has_more);
    let file = experience
        .get_experience(&memory_dir, "experience_a.md")
        .unwrap();
    assert_eq!(file.frontmatter.category.as_str(), "debugging");
    let error = experience
        .get_experience(&memory_dir, "../escape.md")
        .unwrap_err();
    assert!(matches!(error, MemoryError::PathForbidden(_)));
    experience
        .delete_experience(&memory_dir, "experience_a.md")
        .unwrap();
    assert!(!root.join("experience_a.md").exists());
    assert_eq!(events.state.lock().unwrap().deletes.len(), 1_usize);
    let after = experience.read_experience_index(&memory_dir).unwrap();
    assert_eq!(after.entries.len(), 1_usize);

    let prompt = build_refine_prompt("/mem", "size", &after).unwrap();
    assert!(prompt.contains("Step 0"));
    assert!(prompt.contains("Step 7"));
    assert!(prompt.contains("SKILL"));
    assert!(prompt.contains("experience_b.md"));
    let stats = compute_index_stats(&after.entries);
    assert_eq!(stats.total_entries, 1_u32);
}
