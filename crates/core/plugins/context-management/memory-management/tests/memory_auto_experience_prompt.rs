use codeagent_plugin_memory_management::memory_auto_experience::{
    MAX_EXPERIENCES_PER_SESSION, MAX_TRAILING_RUNS, build_experience_extract_prompt,
    extract_written_paths,
};
use context_management_contracts::memory::{MemoryTranscriptMessage, MessageRole};

fn trajectory() -> Vec<MemoryTranscriptMessage> {
    vec![
        MemoryTranscriptMessage {
            id: "u1".into(),
            role: MessageRole::User,
            text: "构建报错，原因是缓存目录权限不足".into(),
            timestamp_ms: 1_i64,
            subtype: None,
            tool_calls: Vec::new(),
        },
        MemoryTranscriptMessage {
            id: "a1".into(),
            role: MessageRole::Assistant,
            text: "通过清理缓存并重启修复，测试通过".into(),
            timestamp_ms: 2_i64,
            subtype: None,
            tool_calls: Vec::new(),
        },
    ]
}

#[test]
fn prompt_contains_three_steps_triggers_sections_scores_and_categories() {
    let prompt = build_experience_extract_prompt(
        "/tmp/memory",
        &trajectory(),
        &["experience_debugging_cache.md".into()],
    );
    assert!(prompt.contains("Step 1"));
    assert!(prompt.contains("Step 2"));
    assert!(prompt.contains("Step 3"));
    assert!(prompt.contains("strong trigger"));
    assert!(prompt.contains("weak trigger"));
    assert!(prompt.contains("场景"));
    assert!(prompt.contains("关键信号"));
    assert!(prompt.contains("本质"));
    assert!(prompt.contains("做法"));
    assert!(prompt.contains("下次更快"));
    assert!(prompt.contains("适用边界"));
    assert!(prompt.contains("证据或例子"));
    assert!(prompt.contains("20"));
    assert!(prompt.contains("<50"));
    assert!(prompt.contains("S=85-100"));
    assert!(prompt.contains("coding-pattern"));
    assert!(prompt.contains("experience_<category>_<slug>.md"));
    assert!(prompt.contains("MEMORY.md"));
    assert!(prompt.contains("experience_debugging_cache.md"));
    assert!(prompt.contains("构建报错"));
    assert_eq!(MAX_EXPERIENCES_PER_SESSION, 1_u32);
    assert_eq!(MAX_TRAILING_RUNS, 2_u32);
}

#[test]
fn written_paths_diff_filters_index_and_hidden() {
    let before = vec!["experience_old.md".to_string()];
    let after = vec![
        "experience_old.md".to_string(),
        "experience_new.md".to_string(),
        "MEMORY.md".to_string(),
        ".hidden.md".to_string(),
        "notes.txt".to_string(),
    ];
    let written = extract_written_paths(&before, &after);
    assert_eq!(written, vec!["experience_new.md"]);
}
