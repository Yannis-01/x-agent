use crate::*;
use serde_json::json;

#[test]
fn maps_opencode_and_legacy_tool_names() {
    assert_eq!(map_tool_name("bash"), "Bash");
    assert_eq!(map_tool_name("task"), "Agent");
    assert_eq!(normalize_legacy_tool_name("Task"), "Agent");
    assert_eq!(normalize_legacy_tool_name("AgentOutputTool"), "TaskOutput");
}

#[test]
fn permission_match_is_case_insensitive_except_mcp_compound_names() {
    assert!(tool_names_equal("bash", "Bash"));
    assert!(!tool_names_equal("mcp__Docs__search", "mcp__docs__search"));
}

#[test]
fn parses_tool_declarations_without_splitting_parenthesized_arguments() {
    assert_eq!(
        parse_tool_list(&json!("Bash(git log:*) Read")),
        ["Bash(git log:*)", "Read"]
    );
    assert_eq!(
        parse_tool_list(&json!({"bash": true, "write": false})),
        ["bash"]
    );
    assert_eq!(parse_tool_list(&json!({"bash": false})), ["*"]);
}

#[test]
fn strips_json_comments_but_not_string_content() {
    let value = parse_jsonc(
        r#"{
      // comment
      "url": "https://example.test/*not a comment*/"
    }"#,
    )
    .unwrap();
    assert_eq!(value["url"], "https://example.test/*not a comment*/");
}

#[test]
fn converts_one_based_placeholders_and_maps_values() {
    assert_eq!(convert_argument_indices("$1 $2x $3."), "$0 $2x $2.");
    assert_eq!(infer_remote_type("https://example.test/sse"), "sse");
    assert_eq!(infer_remote_type("wss://example.test"), "ws");
    assert_eq!(map_effort("thinking"), Some("high"));
    assert_eq!(map_color("primary"), "blue");
}

#[test]
fn discovers_nearest_open_code_alias() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    let nested = root.join("src").join("nested");
    std::fs::create_dir_all(nested.join(".opencode").join("skill")).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let dirs = discover_compat_dirs(&nested, None, ".opencode", "skills");
    assert_eq!(dirs.len(), 1);
    assert!(same_path(&dirs[0], &nested.join(".opencode").join("skill")));
}
