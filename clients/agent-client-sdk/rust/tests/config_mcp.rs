use codeagent_sdk::types::{requests::config::ConfigPatch, responses::config::ConfigInfo};
use serde_json::{from_value, json, to_value};

#[test]
fn global_config_preserves_mcp_extensions_and_redacts_nested_credentials() {
    let body = json!({
        "mcpServers": {
            "market": {
                "type": "streamableHttp", "url": "https://example.test/mcp",
                "marketMcpId": "fixture-11", "custom": {"enabled": true},
                "headers": {"X-Auth-Token": "credential-marker"}
            },
            "other": {"type": "http", "url": "https://example.test/other",
                      "timeout": 15000, "disabled": false, "oauth": {}}
        },
        "allowedMcpServers": ["local", {"serverName": "other", "extra": true}],
        "deniedMcpServers": ["pattern-marker"],
        "autoMemoryEnabled": true
    });
    let info: ConfigInfo = from_value(body.clone()).unwrap();
    let patch: ConfigPatch = from_value(body.clone()).unwrap();
    assert_eq!(info.auto_memory_enabled, Some(true));
    assert_eq!(to_value(&info).unwrap(), body);
    assert_eq!(to_value(&patch).unwrap(), body);
    for debug in [format!("{info:?}"), format!("{patch:?}")] {
        assert!(!debug.contains("credential-marker"));
        assert!(!debug.contains("pattern-marker"));
    }
    let change = json!({"mcpServers": {"market": {"timeout": 30000}, "other": null}});
    let patch: ConfigPatch = from_value(change.clone()).unwrap();
    assert_eq!(to_value(patch).unwrap(), change);
}
