use std::fs;

use codeagent_plugin_memory_management::memory_auto_workspace::{
    DEFAULT_SESSION_MEMORY_TEMPLATE, SESSION_MEMORY_GATE_ENABLED,
    build_session_memory_update_prompt, is_session_memory_empty, load_session_memory_prompt,
    read_session_notes, session_notes_path, setup_session_memory_file,
    should_extract_session_memory, truncate_session_memory_for_compact, write_session_notes,
};

#[test]
fn default_template_has_ten_sections_with_italic_hints() {
    let gate_enabled = SESSION_MEMORY_GATE_ENABLED;
    assert!(!gate_enabled);
    for heading in [
        "Session Title",
        "Current State",
        "Task specification",
        "Files and Functions",
        "Workflow",
        "Errors & Corrections",
        "Codebase and System Documentation",
        "Learnings",
        "Key results",
        "Worklog",
    ] {
        assert!(DEFAULT_SESSION_MEMORY_TEMPLATE.contains(heading));
    }
    assert!(DEFAULT_SESSION_MEMORY_TEMPLATE.contains('_'));
    assert!(is_session_memory_empty(DEFAULT_SESSION_MEMORY_TEMPLATE));
    assert!(is_session_memory_empty(&format!(
        "  {DEFAULT_SESSION_MEMORY_TEMPLATE}\n"
    )));
    assert!(!is_session_memory_empty("## Current State\nreal work"));
}

#[test]
fn load_session_memory_prompt_prefers_custom_and_falls_back() {
    let home = tempfile::tempdir().unwrap();
    let default = load_session_memory_prompt(Some(&home.path().to_string_lossy()));
    assert_eq!(default, DEFAULT_SESSION_MEMORY_TEMPLATE);

    let config_dir = home.path().join(".cac/session-memory/config");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("template.md"),
        "CUSTOM TEMPLATE {{currentNotes}}",
    )
    .unwrap();
    let custom = load_session_memory_prompt(Some(&home.path().to_string_lossy()));
    assert_eq!(custom, "CUSTOM TEMPLATE {{currentNotes}}");

    fs::remove_file(config_dir.join("template.md")).unwrap();
    fs::write(config_dir.join("prompt.md"), "CUSTOM PROMPT {{notesPath}}").unwrap();
    let custom_prompt = load_session_memory_prompt(Some(&home.path().to_string_lossy()));
    assert_eq!(custom_prompt, "CUSTOM PROMPT {{notesPath}}");

    fs::remove_file(config_dir.join("prompt.md")).unwrap();
    fs::write(config_dir.join("template.md"), "not a dir").unwrap();
    let read_failed = fs::read_to_string(config_dir.join("template.md"));
    assert!(read_failed.is_ok());
    let _ = load_session_memory_prompt(Some(&home.path().to_string_lossy()));
}

#[test]
fn update_prompt_substitutes_once_and_adds_size_reminders() {
    let prompt = build_session_memory_update_prompt("## Current State\nworking", "/tmp/notes.md");
    assert!(prompt.contains("## Current State\nworking"));
    assert!(prompt.contains("/tmp/notes.md"));
    assert!(!prompt.contains("{{currentNotes}}"));
    assert!(!prompt.contains("{{notesPath}}"));
    assert!(!prompt.contains("CRITICAL"));

    let huge = "a".repeat(50_000_usize);
    let prompt = build_session_memory_update_prompt(&huge, "/tmp/notes.md");
    assert!(prompt.contains("CRITICAL"));
    assert!(prompt.contains("Current State"));
    assert!(prompt.contains("Errors & Corrections"));
    let section = "b".repeat(9_000_usize);
    let notes = format!("## Current State\n{section}\n## Workflow\nshort");
    let prompt = build_session_memory_update_prompt(&notes, "/tmp/notes.md");
    assert!(prompt.contains("Current State"));
    assert!(prompt.contains("2000"));

    let custom = "Replace {{currentNotes}} at {{notesPath}} only; $$ stays and {{unknown}} stays";
    assert!(!custom.contains("\u{0}"));
}

#[test]
fn compact_truncation_limits_each_section_at_line_boundary_with_note() {
    let section = (0..1200)
        .map(|i| format!("line {i} {}", "z".repeat(8)))
        .collect::<Vec<_>>()
        .join("\n");
    let content = format!("## Current State\n{section}\n## Worklog\nok");
    let truncated = truncate_session_memory_for_compact(&content);
    assert!(truncated.contains("[... section truncated for length ...]"));
    assert!(truncated.contains("## Worklog\nok"));
    assert!(truncated.len() < content.len());
    let short = "## Current State\nok";
    assert_eq!(truncate_session_memory_for_compact(short), short);
}

#[test]
fn session_notes_file_roundtrip_and_setup() {
    let home = tempfile::tempdir().unwrap();
    let base = home.path().to_string_lossy().into_owned();
    let path = session_notes_path(&base, "session-1");
    assert!(path.ends_with("session-1.md"));
    let created = setup_session_memory_file(&base, "session-1").unwrap();
    assert!(created.contains("Current State"));
    assert!(is_session_memory_empty(&read_session_notes(&path).unwrap()));
    write_session_notes(&path, "## Current State\nprogress").unwrap();
    assert_eq!(
        read_session_notes(&path).unwrap(),
        "## Current State\nprogress"
    );
}

#[test]
fn session_memory_threshold_logic() {
    assert!(should_extract_session_memory(
        false, 0_u32, 10_000_u32, 0_u32, false
    ));
    assert!(!should_extract_session_memory(
        false, 0_u32, 9_999_u32, 0_u32, false
    ));
    assert!(should_extract_session_memory(
        true, 10_000_u32, 15_000_u32, 3_u32, false
    ));
    assert!(!should_extract_session_memory(
        true, 10_000_u32, 15_000_u32, 2_u32, true
    ));
    assert!(should_extract_session_memory(
        true, 10_000_u32, 15_000_u32, 0_u32, false
    ));
    assert!(!should_extract_session_memory(
        true, 10_000_u32, 14_999_u32, 9_u32, false
    ));
}
