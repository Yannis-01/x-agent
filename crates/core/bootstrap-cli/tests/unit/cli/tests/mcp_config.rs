use super::*;

/// Native MCP JSON and a repeatable file path are accepted without changing environment state.
#[test]
fn ut_launch_parses_inline_and_file_mcp_configuration() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("mcp.json");
    std::fs::write(&file, r#"{"mcpServers":{"file":{"command":"tool"}}}"#).unwrap();
    let parsed = options(
        vec![
            "--data-dir".into(),
            root.path().as_os_str().into(),
            "--mcp-config".into(),
            r#"{"mcpServers":{"inline":{"command":"tool"}}}"#.into(),
            "--mcp-config".into(),
            file.into_os_string(),
            "--strict-mcp-config".into(),
        ]
        .into_iter(),
    )
    .unwrap()
    .unwrap();
    assert!(parsed.mcp_startup.is_active());
}

/// Invalid data produces an error without echoing configuration contents.
#[test]
fn ut_launch_invalid_mcp_configuration_is_not_echoed() {
    let failure = options(
        [
            "--data-dir".into(),
            "data".into(),
            "--mcp-config".into(),
            r#"{"mcpServers":"test-private-payload"}"#.into(),
        ]
        .into_iter(),
    )
    .err()
    .unwrap();
    assert_eq!(failure.kind(), io::ErrorKind::InvalidInput);
    assert!(!failure.to_string().contains("test-private-payload"));
}
