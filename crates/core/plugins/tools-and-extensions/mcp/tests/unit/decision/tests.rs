//! 决策链对每一条规则的判断。

use super::*;
use mcp_contracts::McpTransportConfig;

fn entry(name: &str, scope: McpScope, declared_enabled: Option<bool>) -> McpServerEntry {
    McpServerEntry {
        name: name.to_owned(),
        scope,
        origin: None,
        transport: McpTransportConfig::Stdio {
            command: format!("run-{name}"),
            args: Vec::new(),
            env: Default::default(),
        },
        tool_overrides: Vec::new(),
        declared_enabled,
        call_timeout_ms: None,
        needs_auth: false,
        config_path: None,
    }
}

fn policy(json: serde_json::Value) -> Policy {
    let mut policy = Policy::default();
    policy.apply(&json);
    policy
}

#[test]
fn connects_an_ordinary_server() {
    assert_eq!(
        decide(&entry("a", McpScope::User, None), &Policy::default()),
        Verdict::Connect
    );
}

#[test]
fn deny_list_wins_and_cannot_be_overridden_by_the_allow_list() {
    let policy = policy(serde_json::json!({
        "deniedMcpServers": ["a", "run-b"],
        "allowedMcpServers": ["a", "b"]
    }));
    assert_eq!(
        decide(&entry("a", McpScope::User, None), &policy),
        Verdict::Denied("denied by the MCP server policy".to_owned())
    );
    assert_eq!(
        decide(&entry("b", McpScope::User, None), &policy),
        Verdict::Denied("denied by the MCP server policy".to_owned())
    );
    assert_eq!(
        decide(&entry("c", McpScope::User, None), &policy),
        Verdict::Denied("not included in the allowed MCP servers".to_owned())
    );
}

#[test]
fn allow_list_matches_the_endpoint_of_a_remote_server() {
    let mut remote = entry("remote", McpScope::User, None);
    remote.transport = McpTransportConfig::Http {
        url: "https://example.test/mcp".to_owned(),
        headers: Default::default(),
    };
    let policy = policy(serde_json::json!({ "allowedMcpServers": ["https://example.test/mcp"] }));
    assert_eq!(decide(&remote, &policy), Verdict::Connect);
}

#[test]
fn project_servers_are_approved_by_default_and_can_be_rejected() {
    let project = entry("p", McpScope::Project, None);
    assert_eq!(decide(&project, &Policy::default()), Verdict::Connect);

    let approval_required = policy(serde_json::json!({ "enableAllProjectMcpServers": false }));
    assert_eq!(decide(&project, &approval_required), Verdict::Pending);

    let approved = policy(serde_json::json!({
        "enableAllProjectMcpServers": false,
        "enabledMcpjsonServers": ["p"]
    }));
    assert_eq!(decide(&project, &approved), Verdict::Connect);

    let rejected = policy(serde_json::json!({ "disabledMcpjsonServers": ["p"] }));
    assert_eq!(
        decide(&project, &rejected),
        Verdict::Disabled("rejected for this project".to_owned())
    );

    // 审批只针对项目级的服务器。
    assert_eq!(
        decide(&entry("u", McpScope::User, None), &approval_required),
        Verdict::Connect
    );
}

#[test]
fn disabled_servers_follow_the_black_list_and_opt_in_servers_the_white_list() {
    let ordinary = entry("a", McpScope::User, None);
    let disabled = policy(serde_json::json!({ "disabledMcpServers": ["a"] }));
    assert_eq!(
        decide(&ordinary, &disabled),
        Verdict::Disabled("disabled".to_owned())
    );

    let opt_in = entry("b", McpScope::User, Some(false));
    let verdict = decide(&opt_in, &Policy::default());
    assert!(matches!(verdict, Verdict::Disabled(reason) if reason.contains("enabledMcpServers")));

    let enabled = policy(serde_json::json!({ "enabledMcpServers": ["b"] }));
    assert_eq!(decide(&opt_in, &enabled), Verdict::Connect);

    let opt_in_on = entry("c", McpScope::User, Some(true));
    assert_eq!(decide(&opt_in_on, &Policy::default()), Verdict::Connect);
}

#[test]
fn later_documents_replace_lists_but_keep_untouched_keys() {
    let mut policy = policy(serde_json::json!({ "disabledMcpServers": ["a"] }));
    policy.apply(&serde_json::json!({ "enabledMcpjsonServers": ["p"] }));
    assert!(policy.disabled.contains("a"));
    assert!(policy.approved_project.contains("p"));
    assert!(policy.approve_all_project);

    policy.apply(
        &serde_json::json!({ "disabledMcpServers": ["b"], "enableAllProjectMcpServers": false }),
    );
    assert_eq!(policy.disabled.iter().collect::<Vec<_>>(), vec!["b"]);
    assert!(!policy.approve_all_project);
}

/// List writes yield to I/O; same-name replacements and new denials must not start.
#[test]
fn ut_explicit_enable_does_not_admit_a_replaced_or_newly_denied_server() {
    let original = entry("server", McpScope::Project, None);
    let replaced = entry("server", McpScope::User, None);
    let denied = policy(serde_json::json!({"deniedMcpServers": ["run-server"]}));
    assert!(matches!(
        after_enable(&original, Some(replaced), &Policy::default()),
        Err(McpError::Conflict(_))
    ));
    assert!(matches!(
        after_enable(&original, Some(original.clone()), &denied),
        Err(McpError::PermissionDenied(_))
    ));
    assert_eq!(
        after_enable(&original, Some(original.clone()), &Policy::default()).unwrap(),
        original
    );
}
