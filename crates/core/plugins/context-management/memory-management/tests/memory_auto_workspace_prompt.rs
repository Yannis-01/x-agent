use std::{collections::HashMap, fs, time::Duration};

use codeagent_plugin_memory_management::memory_auto_workspace::{
    build_memory_prompt, ensure_memory_dir_exists, scan_memory_directory, session_start_inject,
    truncate_entrypoint_content, validate_memory_index,
};
use context_management_contracts::memory::{MemoryFrontmatterType, MemoryStatEntry};

fn stat(recall_count: i32, accessed_ms: u64) -> MemoryStatEntry {
    MemoryStatEntry {
        recall_count,
        last_accessed_at_ms: accessed_ms,
        low_quality_recall_count: 0,
        last_negative_feedback_at_ms: 0,
        last_positive_feedback_at_ms: 0,
        low_quality_hit_count: 0,
    }
}

#[test]
fn entrypoint_truncation_line_byte_and_both() {
    let line_content = (0..201)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let truncated = truncate_entrypoint_content(&line_content);
    assert!(truncated.was_line_truncated);
    assert!(!truncated.was_byte_truncated);
    assert!(truncated.content.contains("[WARNING]"));
    assert!(truncated.content.lines().count() <= 203_usize);

    let long_line = "x".repeat(1000_usize);
    let many = vec![long_line.as_str(); 30].join("\n");
    let truncated = truncate_entrypoint_content(&many);
    assert!(truncated.was_byte_truncated);
    assert!(truncated.content.len() <= 25_200_usize);
    assert!(truncated.content.contains("byte limit"));

    let both = (0..210)
        .map(|i| format!("line {i} {}", "y".repeat(200)))
        .collect::<Vec<_>>()
        .join("\n");
    let truncated = truncate_entrypoint_content(&both);
    assert!(truncated.was_line_truncated);
    assert!(truncated.was_byte_truncated);
    assert!(truncated.content.contains("line and byte limits"));
}

#[test]
fn validate_memory_index_removes_only_dangling_pointers() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("topic.md"), "# topic").unwrap();
    fs::write(
        temp.path().join("MEMORY.md"),
        "- [Topic](topic.md) — ok\n- [Gone](gone.md) — dangling\n- [Web](https://example.com) — url\n- [NotMd](notes.txt) — skip\n",
    )
    .unwrap();
    let removed = validate_memory_index(&temp.path().to_string_lossy()).unwrap();
    assert_eq!(removed, 1_usize);
    let content = fs::read_to_string(temp.path().join("MEMORY.md")).unwrap();
    assert!(content.contains("topic.md"));
    assert!(!content.contains("gone.md"));
    assert!(content.contains("https://example.com"));
    assert!(content.contains("notes.txt"));
    let removed_again = validate_memory_index(&temp.path().to_string_lossy()).unwrap();
    assert_eq!(removed_again, 0_usize);
    let missing = temp.path().join("no-memory");
    assert_eq!(
        validate_memory_index(&missing.to_string_lossy()).unwrap(),
        0_usize
    );
}

#[test]
fn build_memory_prompt_handles_empty_and_truncated_index() {
    let temp = tempfile::tempdir().unwrap();
    let prompt = build_memory_prompt(&temp.path().to_string_lossy(), "auto memory");
    assert!(prompt.contains("auto memory"));
    assert!(prompt.contains("## MEMORY.md"));
    assert!(prompt.contains("currently empty"));
    let big = "x".repeat(26_000_usize);
    fs::write(temp.path().join("MEMORY.md"), big).unwrap();
    let prompt = build_memory_prompt(&temp.path().to_string_lossy(), "auto memory");
    assert!(prompt.contains("[WARNING]"));
}

#[test]
fn session_start_inject_respects_switch_and_cleans_dangling() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("memory");
    let disabled = session_start_inject(&missing.to_string_lossy(), false).unwrap();
    assert!(disabled.is_none());
    assert!(!missing.exists());

    let enabled = session_start_inject(&missing.to_string_lossy(), true)
        .unwrap()
        .unwrap();
    assert!(enabled.contains("## MEMORY.md"));
    assert!(missing.exists());

    fs::write(missing.join("MEMORY.md"), "- [Gone](gone.md) — dangling\n").unwrap();
    let _ = session_start_inject(&missing.to_string_lossy(), true).unwrap();
    let content = fs::read_to_string(missing.join("MEMORY.md")).unwrap();
    assert!(!content.contains("gone.md"));
}

#[test]
fn ensure_memory_dir_is_idempotent() {
    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join("a/b/c");
    ensure_memory_dir_exists(&nested.to_string_lossy()).unwrap();
    ensure_memory_dir_exists(&nested.to_string_lossy()).unwrap();
    assert!(nested.is_dir());
}

#[test]
fn scan_directory_filters_sorts_limits_enriches_and_times_out() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("a.md"),
        "---\ndescription: first\ntype: project\n---\nbody",
    )
    .unwrap();
    fs::write(
        temp.path().join("b.md"),
        "---\ndescription: second\n---\nbody",
    )
    .unwrap();
    fs::write(temp.path().join("MEMORY.md"), "index").unwrap();
    fs::write(temp.path().join(".hidden.md"), "hidden").unwrap();
    fs::create_dir_all(temp.path().join(".archive")).unwrap();
    fs::write(temp.path().join(".archive/old.md"), "old").unwrap();
    fs::write(temp.path().join("notes.txt"), "notes").unwrap();
    let mut stats = HashMap::new();
    stats.insert("a.md".to_string(), stat(4_i32, 123_456_u64));
    let result = scan_memory_directory(&temp.path().to_string_lossy(), &stats, 2_000_u32, 1_usize);
    assert!(!result.timed_out);
    assert_eq!(result.headers.len(), 1_usize);
    let all = scan_memory_directory(&temp.path().to_string_lossy(), &stats, 2_000_u32, 150_usize);
    assert_eq!(all.headers.len(), 2_usize);
    assert!(
        all.headers
            .iter()
            .any(|h| h.filename == "a.md" && h.recall_count == 4_i64)
    );
    assert!(
        all.headers
            .iter()
            .any(|h| h.r#type == Some(MemoryFrontmatterType::Project))
    );
    let timed = scan_memory_directory(&temp.path().to_string_lossy(), &stats, 0_u32, 150_usize);
    assert!(timed.timed_out);
    assert!(timed.headers.is_empty());
    let _ = Duration::from_millis(1);
}
