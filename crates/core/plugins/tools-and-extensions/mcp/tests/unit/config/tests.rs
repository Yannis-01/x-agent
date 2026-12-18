//! 配置条目的解析、合并，以及项目文件的读写。

use super::*;
use serde_json::json;

fn stdio(command: &str) -> Value {
    json!({ "type": "stdio", "command": command })
}

#[test]
fn parses_a_stdio_server_with_optional_fields() {
    let parsed = parse_server(&json!({
        "type": "stdio",
        "command": "npx",
        "args": ["-y", "server"],
        "env": { "TOKEN": "secret", "PORT": 8080_i32, "DEBUG": true },
        "enabled": false,
        "timeout": 5000_i32,
        "tools": [{ "name": "write", "enabled": false, "description": "替代说明" }]
    }))
    .unwrap();
    assert_eq!(
        parsed.transport,
        McpTransportConfig::Stdio {
            command: "npx".to_owned(),
            args: vec!["-y".to_owned(), "server".to_owned()],
            env: [
                ("TOKEN".to_owned(), "secret".to_owned()),
                ("PORT".to_owned(), "8080".to_owned()),
                ("DEBUG".to_owned(), "true".to_owned()),
            ]
            .into_iter()
            .collect(),
        }
    );
    assert_eq!(parsed.declared_enabled, Some(false));
    assert_eq!(parsed.call_timeout_ms, Some(5000));
    assert!(!parsed.needs_auth);
    assert_eq!(
        parsed.tool_overrides,
        vec![McpToolOverride {
            name: "write".to_owned(),
            enabled: false,
            description: Some("替代说明".to_owned()),
        }]
    );
}

#[test]
fn parses_remote_servers_and_detects_missing_credentials() {
    let http = parse_server(&json!({
        "type": "http",
        "url": "https://example.test/mcp",
        "headers": { "Authorization": "Bearer token" },
        "oauth": { "clientId": "app" }
    }))
    .unwrap();
    assert_eq!(http.transport.url(), Some("https://example.test/mcp"));
    assert!(!http.needs_auth);

    let sse = parse_server(&json!({
        "type": "sse",
        "url": "https://example.test/sse",
        "oauth": {}
    }))
    .unwrap();
    assert_eq!(sse.transport.transport(), mcp_contracts::McpTransport::Sse);
    assert!(sse.needs_auth);
}

#[test]
fn rejects_entries_that_cannot_be_used() {
    let cases = [
        json!({ "type": "stdio" }),
        json!({ "type": "stdio", "command": "" }),
        json!({ "type": "http" }),
        json!({ "type": "http", "url": "" }),
        json!({ "type": "websocket", "url": "wss://example.test" }),
        json!({ "type": "stdio", "command": "npx", "args": "server" }),
        json!({ "type": "stdio", "command": "npx", "env": { "A": ["list"] } }),
        json!({ "type": "stdio", "command": "npx", "enabled": "no" }),
        json!({ "type": "stdio", "command": "npx", "timeout": 0_i32 }),
        json!({ "type": "stdio", "command": "npx", "tools": [{ "enabled": false }] }),
        json!("not an object"),
    ];
    for case in cases {
        assert!(parse_server(&case).is_err(), "{case} should be rejected");
    }
}

#[test]
fn merge_keeps_the_entry_from_the_highest_priority_source() {
    let sources = [
        SourceServers {
            scope: McpScope::User,
            config_path: Some("user".to_owned()),
            servers: [
                ("shared".to_owned(), stdio("from-user")),
                ("only-user".to_owned(), stdio("user")),
            ]
            .into_iter()
            .collect(),
        },
        SourceServers {
            scope: McpScope::Project,
            config_path: Some("project".to_owned()),
            servers: [("shared".to_owned(), stdio("from-project"))]
                .into_iter()
                .collect(),
        },
        SourceServers {
            scope: McpScope::Local,
            config_path: Some("local".to_owned()),
            servers: [("shared".to_owned(), json!({ "type": "stdio" }))]
                .into_iter()
                .collect(),
        },
    ];
    let merged = merge(&sources);

    // 本地级的条目无法解析：它不会遮蔽其他来源里同名的有效条目。
    let shared = merged.servers.get("shared").unwrap();
    assert_eq!(shared.scope, McpScope::Project);
    assert_eq!(
        shared.transport,
        parse_server(&stdio("from-project")).unwrap().transport
    );
    assert_eq!(
        merged.servers.get("only-user").unwrap().scope,
        McpScope::User
    );
    assert_eq!(merged.invalid.len(), 0);
}

#[test]
fn merge_reports_invalid_entries_that_have_no_valid_twin() {
    let sources = [SourceServers {
        scope: McpScope::Project,
        config_path: Some("project".to_owned()),
        servers: [("broken".to_owned(), json!({ "type": "stdio" }))]
            .into_iter()
            .collect(),
    }];
    let merged = merge(&sources);
    assert!(merged.servers.is_empty());
    let invalid = merged.invalid.get("broken").unwrap();
    assert_eq!(invalid.scope, McpScope::Project);
    assert!(invalid.reason.contains("command"));
}

#[test]
fn an_entry_with_a_command_but_no_type_is_a_stdio_server() {
    // 常见的 `.mcp.json` 写法不写 `type`，其余字段与显式写成 `stdio` 的条目相同。
    let fields = json!({
        "command": "uvx",
        "args": ["mcp-server-time"],
        "env": { "TOKEN": "secret" }
    });
    let mut explicit = fields.clone();
    explicit["type"] = json!("stdio");
    let parsed = parse_server(&fields).unwrap();
    assert_eq!(parsed.transport, parse_server(&explicit).unwrap().transport);

    // 既没有 `type` 也没有 `command` 时无法确定传输方式，仍然报告为配置有误。
    let error = parse_server(&json!({ "url": "http://127.0.0.1:1/mcp" })).unwrap_err();
    assert!(
        error.contains("must be one of stdio, http or sse"),
        "{error}"
    );
}

#[test]
fn project_file_keeps_unrelated_content_and_round_trips_servers() {
    let original = r#"{
  "mcpServers": { "keep": { "type": "stdio", "command": "keep" } },
  "other": [1, 2],
  "nested": { "a": true }
}"#;
    let servers = parse_project_file(original).unwrap();
    assert_eq!(servers.len(), 1);

    let updated = write_project_file(Some(original), "added", Some(&stdio("added"))).unwrap();
    assert!(updated.contains("\"other\": ["));
    assert!(updated.contains("\"nested\""));
    assert_eq!(parse_project_file(&updated).unwrap().len(), 2);

    let removed = write_project_file(Some(&updated), "keep", None).unwrap();
    let servers = parse_project_file(&removed).unwrap();
    assert_eq!(servers.len(), 1);
    assert!(servers.contains_key("added"));
    assert!(removed.ends_with('\n'));

    let fresh = write_project_file(None, "first", Some(&stdio("first"))).unwrap();
    assert_eq!(parse_project_file(&fresh).unwrap().len(), 1);
}

#[test]
fn project_file_rejects_content_that_cannot_be_preserved() {
    assert!(parse_project_file("[]").is_err());
    assert!(parse_project_file(r#"{"mcpServers": []}"#).is_err());
    assert!(parse_project_file("not json").is_err());
    assert!(write_project_file(Some("[]"), "x", None).is_err());
    assert!(write_project_file(Some(r#"{"mcpServers": 1}"#), "x", None).is_err());
}

#[test]
fn infers_claude_stdio_and_maps_opencode_transports() {
    let inferred = parse_compat_server(&json!({ "command": "claude-server" })).unwrap();
    assert!(matches!(
        inferred.transport,
        McpTransportConfig::Stdio { .. }
    ));

    let local = parse_compat_server(&json!({
        "type": "local",
        "command": ["node", "server.js"],
        "environment": { "TOKEN": { "env": "TOKEN_VALUE" } }
    }))
    .unwrap();
    assert_eq!(
        local.transport.transport(),
        mcp_contracts::McpTransport::Stdio
    );
    assert!(
        matches!(local.transport, McpTransportConfig::Stdio { command, args, .. } if command == "node" && args == ["server.js"])
    );

    let remote =
        parse_compat_server(&json!({ "type": "remote", "url": "https://example.test/sse" }))
            .unwrap();
    assert_eq!(
        remote.transport.transport(),
        mcp_contracts::McpTransport::Sse
    );
}
