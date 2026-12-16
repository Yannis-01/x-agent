//! Editor-facing ACP command-line compatibility.
use core_bootstrap::cli::AcpStartup;

#[test]
fn acp_options_preserve_directory_order_and_keep_credentials_private() {
    let args = [
        "--apiKey",
        "test-secret",
        "--add-dir=one",
        "--appId=old",
        "--unknown",
        "--plugin-dir",
        "plugin-one",
        "--permission-mode=acceptEdits",
        "--appId",
        "app",
        "--disabled-mcp-servers",
        "one,two",
        "--allow-dangerously-skip-permissions",
        "--add-dir",
        "two words",
        "--plugin-dir=plugin-two",
    ];
    let startup = AcpStartup::parse(args.into_iter().map(Into::into));
    let env: std::collections::HashMap<_, _> = startup.environment().collect();
    assert!(!env.values().any(|value| *value == "test-secret"));
    assert_eq!(env["CODEAGENT3_ACP_ADD_DIRS"], r#"["one","two words"]"#);
    assert_eq!(
        env["CODEAGENT3_PLUGIN_DIRS"],
        r#"["plugin-one","plugin-two"]"#
    );
    assert_eq!(env["CODEAGENT3_LOCKED_MCP_SERVERS"], "one,two");
    assert_eq!(env["CODEAGENT3_ACP_MODE"], "true");
    assert_eq!(env["CODEAGENT3_DISABLE_BACKGROUND_TASKS"], "1");
    assert_eq!(env["ACP_PERMISSION_MODE"], "acceptEdits");
    assert_eq!(env["CODEAGENT3_ACP_ALLOW_BYPASS_PERMISSIONS"], "true");
}
