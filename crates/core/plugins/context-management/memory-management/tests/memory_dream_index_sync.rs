use std::fs;

use codeagent_plugin_memory_management::memory_dream::{
    rebuild_experience_index_files, validate_memory_index,
};
use context_management_contracts::memory::{ExperienceIndex, MemoryError};

#[test]
fn rebuild_index_preserves_low_quality_and_positive_flags() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("experience_debugging_cache.md"),
        "---\ntype: experience\ntitle: Cache fix\ndescription: fix cache\ncategory: debugging\nnature: pitfall\ntier: A\nqualityScore: 88\nkeywords:\n  - cache\nproblemPatterns:\n  - build error\n---\n## 场景\nbody",
    )
    .unwrap();
    let existing = ExperienceIndex {
        last_updated: "1".into(),
        last_refined: None,
        active_count: 1,
        archived_count: 0,
        entries: vec![context_management_contracts::memory::ExperienceIndexEntry {
            filename: "experience_debugging_cache.md".into(),
            title: "old".into(),
            category: context_management_contracts::memory::ExperienceCategory::Debugging,
            nature: context_management_contracts::memory::ExperienceNature::Pitfall,
            tier: context_management_contracts::memory::TierLevel::B,
            quality_score: 1.0,
            keywords: vec![],
            problem_patterns: vec![],
            updated_at: serde_json::json!(5_i64),
            low_quality_recall_count: 2,
            positive_feedback: true,
        }],
        corrupted: false,
    };
    fs::write(
        dir.join("_experienceIndex.json"),
        serde_json::to_vec(&existing).unwrap(),
    )
    .unwrap();
    rebuild_experience_index_files(&dir.to_string_lossy()).unwrap();
    let index: ExperienceIndex =
        serde_json::from_slice(&fs::read(dir.join("_experienceIndex.json")).unwrap()).unwrap();
    assert_eq!(index.entries.len(), 1_usize);
    assert_eq!(index.entries[0].low_quality_recall_count, 2_u32);
    assert!(index.entries[0].positive_feedback);
    assert_eq!(index.active_count, 1_u32);
    let lexical: context_management_contracts::memory::LexicalIndex =
        serde_json::from_slice(&fs::read(dir.join("lexical-v1.json")).unwrap()).unwrap();
    assert_eq!(lexical.entries.len(), 1_usize);
    assert_eq!(lexical.total_entries, 1_u32);
    assert!(lexical.df.contains_key("cache"));
}

#[test]
fn local_validate_removes_dangling_pointers() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    fs::write(temp.path().join("experience_a.md"), "x").unwrap();
    fs::write(
        temp.path().join("MEMORY.md"),
        "- [A](experience_a.md) — ok\n- [B](experience_b.md) — gone\n",
    )
    .unwrap();
    let removed = validate_memory_index(&dir).unwrap();
    assert_eq!(removed, 1_usize);
    let content = fs::read_to_string(temp.path().join("MEMORY.md")).unwrap();
    assert!(content.contains("experience_a.md"));
    assert!(!content.contains("experience_b.md"));
    let missing: Result<usize, MemoryError> =
        validate_memory_index(&temp.path().join("missing").to_string_lossy());
    assert_eq!(missing.unwrap(), 0_usize);
}
