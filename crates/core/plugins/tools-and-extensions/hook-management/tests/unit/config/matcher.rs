use super::*;

/// UT for literal matcher alternation.
#[test]
fn ut_literal_alternation_matches_tool_names() {
    for dialect in [HookDialect::CodeAgent, HookDialect::Claude] {
        assert!(literal_match("Write|Edit", "Write", dialect));
        assert!(literal_match("Write|Edit", "Edit", dialect));
        assert!(!literal_match("Write|Edit", "Bash", dialect));
        assert!(literal_match("Bash", "Bash", dialect));
    }
}

/// UT for the legacy `Task` name of the `Agent` dispatch tool.
#[test]
fn ut_task_alias_matches_agent_dispatch_tool() {
    for dialect in [HookDialect::CodeAgent, HookDialect::Claude] {
        assert!(literal_match("Task", "Agent", dialect));
        assert!(literal_match("Agent", "Agent", dialect));
        assert!(literal_match("TaskOutput", "TaskOutput", dialect));
        assert!(!literal_match("Task", "TaskOutput", dialect));
    }
}

/// UT for server-level MCP matcher prefixes.
#[test]
fn ut_mcp_server_prefix_matches_every_tool_of_the_server() {
    for dialect in [HookDialect::CodeAgent, HookDialect::Claude] {
        assert!(literal_match(
            "mcp__plm-chrome-devtools",
            "mcp__plm-chrome-devtools__take_screenshot",
            dialect
        ));
        assert!(literal_match(
            "mcp__plm-chrome-devtools",
            "mcp__plm-chrome-devtools",
            dialect
        ));
        assert!(!literal_match(
            "mcp__plm-chrome-devtools",
            "mcp__other-server__take_screenshot",
            dialect
        ));
        // A full tool name still matches exactly, not by prefix.
        assert!(literal_match(
            "mcp__plm-chrome-devtools__take_screenshot",
            "mcp__plm-chrome-devtools__take_screenshot",
            dialect
        ));
        assert!(!literal_match(
            "mcp__plm-chrome-devtools__take_screenshot",
            "mcp__plm-chrome-devtools__other",
            dialect
        ));
    }
}

/// UT: non-MCP literals must not become prefix matches.
#[test]
fn ut_non_mcp_literal_is_not_a_prefix_match() {
    assert!(!literal_match("Bash", "BashOutput", HookDialect::CodeAgent));
    assert!(!literal_match("Write", "WriteFile", HookDialect::CodeAgent));
}

/// UT: Codex keeps its patch/agent alias mapping.
#[test]
fn ut_codex_alias_mapping_preserved() {
    assert!(literal_match("Write", "apply_patch", HookDialect::Codex));
    assert!(literal_match("apply_patch", "Write", HookDialect::Codex));
    assert!(literal_match("Agent", "spawn_agent", HookDialect::Codex));
    assert!(!literal_match("Task", "Agent", HookDialect::Codex));
}

/// UT: CodeAgent keeps the PowerShell/Bash matcher alias.
#[test]
fn ut_codeagent_shell_alias_mapping_preserved() {
    assert!(literal_match(
        "Bash",
        "PowerShell",
        HookDialect::CodeAgent
    ));
    assert!(literal_match(
        "PowerShell",
        "Bash",
        HookDialect::CodeAgent
    ));
    assert!(!literal_match("Bash", "PowerShell", HookDialect::Claude));
}
