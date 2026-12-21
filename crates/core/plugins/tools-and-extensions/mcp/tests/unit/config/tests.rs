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
fn infers_stdio_for_a_command_without_a_type_but_keeps_native_values_strict() {
    let parsed = parse_server(&json!({ "command": "claude-server" })).unwrap();
    assert!(matches!(parsed.transport, McpTransportConfig::Stdio { .. }));
    assert!(
        parse_server(&json!({
            "command": "claude-server",
            "env": { "TOKEN": { "env": "TOKEN" } }
        }))
        .is_err()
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
            origin: None,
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
            origin: None,
            scope: McpScope::Project,
            config_path: Some("project".to_owned()),
            servers: [("shared".to_owned(), stdio("from-project"))]
                .into_iter()
                .collect(),
        },
        SourceServers {
            origin: None,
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
        origin: None,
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
        error.contains("must be one of stdio, http, sse or ws"),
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
        "env": { "IGNORED": "old" },
        "environment": { "TOKEN": "{env: TOKEN_VALUE}" }
    }))
    .unwrap();
    assert_eq!(
        local.transport.transport(),
        mcp_contracts::McpTransport::Stdio
    );
    assert!(
        matches!(local.transport, McpTransportConfig::Stdio { command, args, env } if command == "node" && args == ["server.js"] && env.get("TOKEN").map(String::as_str) == Some("${TOKEN_VALUE}") && !env.contains_key("IGNORED"))
    );

    let remote =
        parse_compat_server(&json!({ "type": "remote", "url": "https://example.test/sse" }))
            .unwrap();
    assert_eq!(
        remote.transport.transport(),
        mcp_contracts::McpTransport::Sse
    );

    let ws = parse_compat_server(&json!({
        "type": "remote",
        "url": "wss://example.test/mcp",
        "timeout": 5000
    }))
    .unwrap();
    assert!(matches!(ws.transport, McpTransportConfig::Ws { .. }));
    assert_eq!(ws.call_timeout_ms, None);
}

/// UT for OpenCode's nullish environment alias.
///
/// # Brief
/// - Declare `environment` as null and provide the legacy `env` object.
/// - Verify null does not mask the fallback object.
#[test]
fn ut_null_environment_falls_back_to_env() {
    let parsed = parse_compat_server(&json!({
        "type": "local",
        "command": ["node", "server.js"],
        "environment": null,
        "env": {"TOKEN": "fallback"}
    }))
    .unwrap();

    assert!(matches!(
        parsed.transport,
        McpTransportConfig::Stdio { env, .. }
            if env.get("TOKEN").map(String::as_str) == Some("fallback")
    ));
}

#[test]
fn expands_compat_file_values_relative_to_the_config_file() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("token.txt"), "secret\n").unwrap();
    let parsed = parse_compat_server_at(
        &json!({
            "type": "remote",
            "url": "https://example.test/{file:token.txt}",
            "headers": {
                "Authorization": "Bearer {file:token.txt}",
                "Missing": "{file:missing.txt}"
            }
        }),
        Some(temp.path()),
    )
    .unwrap();
    assert!(matches!(
        parsed.transport,
        McpTransportConfig::Http { url, headers }
            if url == "https://example.test/secret\n"
                && headers.get("Authorization").map(String::as_str) == Some("Bearer secret\n")
                && headers.get("Missing").map(String::as_str) == Some("{file:missing.txt}")
    ));
}

/// UT for bounded compatibility file expansion.
#[test]
fn oversized_compat_file_values_keep_the_original_placeholder() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("oversized.txt"),
        vec![b'x'; codeagent_extension_assets::DEFAULT_MAX_FILE_BYTES + 1],
    )
    .unwrap();
    let parsed = parse_compat_server_at(
        &json!({
            "type": "local",
            "command": ["node"],
            "environment": {"TOKEN": "{file:oversized.txt}"}
        }),
        Some(temp.path()),
    )
    .unwrap();
    assert!(matches!(
        parsed.transport,
        McpTransportConfig::Stdio { env, .. }
            if env.get("TOKEN").map(String::as_str) == Some("{file:oversized.txt}")
    ));
}

/// Native entries override compatibility entries, while an invalid earlier compatibility entry
/// does not hide a valid later one.
#[test]
fn merge_with_compat_preserves_native_priority_and_skips_invalid_shadowing() {
    let compat = [
        SourceServers {
            origin: None,
            scope: McpScope::Project,
            config_path: Some("first/opencode.json".to_owned()),
            servers: [("shared".to_owned(), json!({"type": "local", "command": []}))]
                .into_iter()
                .collect(),
        },
        SourceServers {
            origin: None,
            scope: McpScope::User,
            config_path: Some("second/opencode.json".to_owned()),
            servers: [
                (
                    "shared".to_owned(),
                    json!({"type": "local", "command": ["compat"]}),
                ),
                (
                    "native-wins".to_owned(),
                    json!({"type": "local", "command": ["compat"]}),
                ),
            ]
            .into_iter()
            .collect(),
        },
    ];
    let native = [SourceServers {
        origin: None,
        scope: McpScope::Project,
        config_path: Some(".mcp.json".to_owned()),
        servers: [("native-wins".to_owned(), stdio("native"))]
            .into_iter()
            .collect(),
    }];

    let merged = merge_with_compat(&native, &compat);
    assert!(matches!(
        &merged.servers["shared"].transport,
        McpTransportConfig::Stdio { command, .. } if command == "compat"
    ));
    assert_eq!(merged.servers["native-wins"].scope, McpScope::Project);
    assert!(matches!(
        &merged.servers["native-wins"].transport,
        McpTransportConfig::Stdio { command, .. } if command == "native"
    ));
    assert!(!merged.invalid.contains_key("shared"));
}

/// Mixed MCP imports normalize OpenCode entries without changing native enable semantics.
#[test]
fn ut_launch_detects_opencode_forms_per_entry() {
    let imported = parse_launch_document(
        r#"{"mcpServers": {
        "native": {"command":"native", "enabled":false},
        "local": {"command":["run", "one"], "environment":{"VALUE":"{env: VAR }"}},
        "remote": {"type":"remote","url":"https://example.invalid/feed/sse?x=1"},
        "disabled": {"type":"local","command":["skip"], "enabled":false}
    }}"#,
        None,
    )
    .unwrap();
    assert_eq!(
        parse_server(&imported["native"]).unwrap().declared_enabled,
        Some(false)
    );
    assert!(
        matches!(parse_server(&imported["local"]).unwrap().transport,
        McpTransportConfig::Stdio { command, args, env } if command == "run" && args == ["one"] && env["VALUE"] == "${VAR}")
    );
    assert!(matches!(
        parse_server(&imported["remote"]).unwrap().transport,
        McpTransportConfig::Sse { .. }
    ));
    assert!(!imported.contains_key("disabled"));
    assert!(
        parse_launch_document(r#"{/* note */ "mcp":{}}"#, None)
            .unwrap()
            .is_empty()
    );
    assert!(parse_launch_document("{}", None).is_err());
}

/// One document cannot multiply its allowed file reads across several server entries.
#[test]
fn ut_launch_file_expansion_has_a_shared_document_budget() {
    let directory = tempfile::tempdir().unwrap();
    let bytes = "a".repeat(codeagent_extension_assets::DEFAULT_MAX_FILE_BYTES);
    std::fs::write(directory.path().join("value.txt"), &bytes).unwrap();
    let servers = parse_launch_document(
        r#"{"mcp": {
        "a":{"type":"local", "command":["run"], "env":{"VALUE":"{file:./value.txt}"}},
        "b":{"type":"local", "command":["run"], "env":{"VALUE":"{file:./value.txt}"}}
    }}"#,
        Some(directory.path()),
    )
    .unwrap();
    assert_eq!(servers["a"]["env"]["VALUE"].as_str(), Some(bytes.as_str()));
    assert_eq!(
        servers["b"]["env"]["VALUE"].as_str(),
        Some("{file:./value.txt}")
    );
}

/// Resolve the endpoint before classifying it, and drop only WS timeout.
#[test]
fn ut_opencode_remote_classifies_the_expanded_endpoint() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("endpoint.txt");
    let raw = json!({"type":"remote", "url":"{file:./endpoint.txt}", "timeout":100});

    std::fs::write(&path, "wss://mcp.example.test/feed").unwrap();
    let websocket = parse_compat_server_at(&raw, Some(directory.path())).unwrap();
    assert!(matches!(websocket.transport, McpTransportConfig::Ws { .. }));
    assert_eq!(websocket.call_timeout_ms, None);

    std::fs::write(path, "https://mcp.example.test/feed/sse?q=example").unwrap();
    let sse = parse_compat_server_at(&raw, Some(directory.path())).unwrap();
    assert!(matches!(sse.transport, McpTransportConfig::Sse { .. }));
    assert_eq!(sse.call_timeout_ms, Some(100));
}
