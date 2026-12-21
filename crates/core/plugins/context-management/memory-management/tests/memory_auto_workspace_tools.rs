use codeagent_plugin_memory_management::memory_auto_workspace::{
    ToolProjector, can_use_tool, project_tool_schemas,
};
use context_management_contracts::memory::{EXTRACTOR_ALLOWED_TOOL_NAMES, MemoryToolDecision};
use serde_json::json;

fn schemas() -> Vec<serde_json::Value> {
    vec![
        json!({"name": "Read", "description": "read"}),
        json!({"name": "Write", "description": "write"}),
        json!({"name": "Bash", "description": "shell"}),
        json!({"name": "ToolSearch", "description": "search"}),
        json!({"name": "Agent", "description": "spawn"}),
        json!({"name": "mcp__server__tool", "description": "mcp"}),
    ]
}

#[test]
fn allowlist_projection_keeps_allowed_and_marks_toolsearch_deferred() {
    assert_eq!(
        EXTRACTOR_ALLOWED_TOOL_NAMES,
        &[
            "Read",
            "Grep",
            "Glob",
            "Bash",
            "Edit",
            "Write",
            "ToolSearch"
        ]
    );
    let projected = project_tool_schemas(&schemas(), EXTRACTOR_ALLOWED_TOOL_NAMES);
    let names: Vec<&str> = projected
        .iter()
        .filter_map(|value| value.get("name").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(names, vec!["Read", "Write", "Bash", "ToolSearch"]);
    let search = projected
        .iter()
        .find(|value| value["name"] == "ToolSearch")
        .unwrap();
    assert_eq!(search["defer_loading"], true);
}

#[test]
fn refresh_tools_keeps_filtering() {
    let projector = ToolProjector::new(EXTRACTOR_ALLOWED_TOOL_NAMES);
    let first = projector.refresh_tools(&schemas());
    assert_eq!(first.len(), 4_usize);
    let second = projector.refresh_tools(&[
        json!({"name": "Edit"}),
        json!({"name": "Save"}),
        json!({"name": "Grep"}),
    ]);
    let names: Vec<&str> = second
        .iter()
        .filter_map(|value| value["name"].as_str())
        .collect();
    assert_eq!(names, vec!["Edit", "Grep"]);
}

#[test]
fn can_use_tool_enforces_allowlist_readonly_and_memory_dir() {
    let dir = if cfg!(windows) {
        r"D:\work\project\memory"
    } else {
        "/work/project/memory"
    };
    let inside = if cfg!(windows) {
        r"D:\work\project\memory\topic.md"
    } else {
        "/work/project/memory/topic.md"
    };
    let outside = if cfg!(windows) {
        r"D:\work\project\src\main.rs"
    } else {
        "/work/project/src/main.rs"
    };
    assert_eq!(
        can_use_tool("Read", &json!({}), dir),
        MemoryToolDecision::Allow
    );
    assert_eq!(
        can_use_tool("Write", &json!({"file_path": inside}), dir),
        MemoryToolDecision::Allow
    );
    assert!(matches!(
        can_use_tool("Write", &json!({"file_path": outside}), dir),
        MemoryToolDecision::Deny { .. }
    ));
    assert!(matches!(
        can_use_tool("Agent", &json!({}), dir),
        MemoryToolDecision::Deny { .. }
    ));
    assert_eq!(
        can_use_tool("Bash", &json!({"command": "ls -la"}), dir),
        MemoryToolDecision::Allow
    );
    assert!(matches!(
        can_use_tool("Bash", &json!({"command": "rm -rf x"}), dir),
        MemoryToolDecision::Deny { .. }
    ));
}
