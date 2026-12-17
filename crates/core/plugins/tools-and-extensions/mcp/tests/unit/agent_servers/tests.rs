//! 内联服务器的登记规则：名称、来源的限制和登记请求。

use super::{fingerprint, inline_allowed, inline_request, registered_name};
use mcp_contracts::{McpAddSource, McpTransportConfig};
use serde_json::json;
use std::collections::BTreeMap;
use subagent_management_contracts::AgentSource;

fn fields(entries: &[(&str, serde_json::Value)]) -> BTreeMap<String, serde_json::Value> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

#[test]
fn a_registered_name_names_the_agent_type_the_session_and_the_position() {
    let first = registered_name("reviewer", "session-1", 0);
    let second = registered_name("reviewer", "session-1", 1);
    let other = registered_name("reviewer", "session-2", 0);
    assert_eq!(
        first,
        format!("agent:reviewer:{:016x}-0", fingerprint("session-1"))
    );
    assert!(second.ends_with("-1"), "{second}");
    assert_ne!(first, other, "two sessions never share a name");
    // 名称里不放会话标识本身。
    assert!(!first.contains("session-1"), "{first}");
    assert!(first.len() <= 160, "{first}");
}

#[test]
fn inline_servers_are_registered_for_user_builtin_and_plugin_definitions_only() {
    assert!(inline_allowed(Some(AgentSource::User)));
    assert!(inline_allowed(Some(AgentSource::Builtin)));
    assert!(inline_allowed(Some(AgentSource::Plugin)));
    // 项目级的定义可能来自克隆下来的仓库；来源查不到时也不登记。
    assert!(!inline_allowed(Some(AgentSource::Project)));
    assert!(!inline_allowed(None));
}

#[test]
fn an_inline_definition_becomes_a_request_that_is_never_written_to_settings() {
    let request = inline_request(
        "agent:reviewer:0000000000000001-0".to_owned(),
        &fields(&[
            ("command", json!("npx")),
            ("args", json!(["-y", "some-server"])),
        ]),
        "session-1",
    )
    .unwrap();
    assert!(!request.persist, "inline servers stay in memory");
    assert!(request.overwrite);
    assert_eq!(request.scope, None);
    assert_eq!(request.session_id.as_deref(), Some("session-1"));
    let McpAddSource::Config {
        transport,
        tool_overrides,
    } = request.source
    else {
        panic!("an inline definition carries its full configuration");
    };
    // 没有写 `type` 时按本地进程处理。
    assert_eq!(
        transport,
        McpTransportConfig::Stdio {
            command: "npx".to_owned(),
            args: vec!["-y".to_owned(), "some-server".to_owned()],
            env: BTreeMap::new(),
        }
    );
    assert!(tool_overrides.is_empty());
}

#[test]
fn an_invalid_inline_definition_is_rejected_before_it_reaches_the_registry() {
    let error = inline_request(
        "agent:reviewer:0000000000000001-0".to_owned(),
        &fields(&[("type", json!("carrier-pigeon"))]),
        "session-1",
    )
    .unwrap_err();
    assert!(error.contains("carrier-pigeon"), "{error}");
    assert!(
        inline_request(
            "agent:reviewer:0000000000000001-0".to_owned(),
            &fields(&[("type", json!("http"))]),
            "session-1",
        )
        .is_err(),
        "an http server without a URL is not a configuration"
    );
}
