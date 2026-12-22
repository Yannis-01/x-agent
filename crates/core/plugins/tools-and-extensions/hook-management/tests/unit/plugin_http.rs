use super::*;
use hook_management_contracts::{
    HookDefinition, HookEventMetadata, HookInfo, HookLevel, HookSourceKind, LEGACY_EVENTS,
    hook_list_metadata,
};
use serde_json::json;

fn info() -> HookInfo {
    HookInfo {
        config: json!({"type": "command", "command": "echo fixture"}),
        plugin_name: None,
        unavailable_reason: None,
        matcher: None,
        handler_type: "command".into(),
        source: HookSourceKind::Settings,
        id: "hook-1".into(),
        event: "PreToolUse".into(),
        origin_id: "settings".into(),
        level: HookLevel::User,
        trigger_available: true,
        enabled: true,
    }
}

#[test]
fn ut_source_name_distinguishes_settings_layers() {
    let mut entry = info();
    entry.source = HookSourceKind::Settings;
    entry.origin_id = "settings:Additional:fixture".into();
    assert_eq!(entry_json(&entry)["source"], "additionalSettings");
    entry.origin_id = "settings:Project:fixture".into();
    assert_eq!(entry_json(&entry)["source"], "projectSettings");
    entry.origin_id = "settings:Local:fixture".into();
    assert_eq!(entry_json(&entry)["source"], "localSettings");
    entry.origin_id = "settings:User:fixture".into();
    assert_eq!(entry_json(&entry)["source"], "userSettings");
}

/// UT for the hooks.list entry projection.
///
/// # Brief
/// - Build an entry with all optional fields unset.
/// - The wire entry must omit the optional keys instead of emitting null.
#[test]
fn ut_entry_json_omits_null_optionals() {
    let value = entry_json(&info());
    let object = value.as_object().unwrap();
    assert!(!object.contains_key("matcher"));
    assert!(!object.contains_key("pluginName"));
    assert!(!object.contains_key("unavailableReason"));
    for key in [
        "id",
        "handlerType",
        "originId",
        "enabled",
        "triggerAvailable",
    ] {
        assert!(!object.contains_key(key), "{key} must stay private");
    }
    assert_eq!(object["event"], "PreToolUse");
    assert_eq!(object["source"], "userSettings");
    assert_eq!(object["config"]["command"], "echo fixture");
}

/// UT for the hooks.list entry projection with present optionals.
///
/// # Brief
/// - Set matcher and plugin name; the wire entry keeps exactly those.
/// - Internal bookkeeping (id/handlerType/originId/enabled/triggerAvailable/
///   unavailableReason) never reaches the closed `HookEntry` contract.
#[test]
fn ut_entry_json_keeps_present_optionals() {
    let mut entry = info();
    entry.matcher = Some("Read".into());
    entry.plugin_name = Some("demo".into());
    entry.unavailable_reason = Some("hook.event_not_triggered".into());
    let value = entry_json(&entry);
    let object = value.as_object().unwrap();
    assert_eq!(object["matcher"], "Read");
    assert_eq!(object["pluginName"], "demo");
    assert!(!object.contains_key("unavailableReason"));
    for key in [
        "id",
        "handlerType",
        "originId",
        "enabled",
        "triggerAvailable",
    ] {
        assert!(!object.contains_key(key), "{key} must stay private");
    }
}

/// UT for the config projection whitelist.
///
/// # Brief
/// - Non-contract fields (timeout_ms/additionalContextLimit/onFailure) drop.
/// - Unset optionals drop instead of emitting explicit null.
#[test]
fn ut_hook_list_metadata_keeps_only_contract_fields_without_nulls() {
    let definition: HookDefinition = serde_json::from_value(json!({
        "type": "command",
        "command": "echo fixture",
        "timeout": null,
        "shell": null,
        "timeout_ms": 5,
        "additionalContextLimit": null,
        "onFailure": "block",
    }))
    .unwrap();
    let value = hook_list_metadata(&serde_json::to_value(&definition).unwrap());
    let object = value.as_object().unwrap();
    assert_eq!(object["command"], "echo fixture");
    assert_eq!(object["type"], "command");
    for key in [
        "timeout",
        "shell",
        "timeout_ms",
        "additionalContextLimit",
        "onFailure",
    ] {
        assert!(!object.contains_key(key), "{key} must not reach the wire");
    }
}

/// Conformance: the served `hooks.list` document must decode through the
/// generated OpenAPI contract, for every handler type, without relaxation.
#[test]
fn ut_hooks_list_document_satisfies_the_openapi_contract() {
    let bodies = [
        json!({"type": "command", "command": "echo fixture"}),
        json!({"type": "prompt", "prompt": "verify"}),
        json!({"type": "agent", "prompt": "verify"}),
        json!({"type": "http", "url": "http://127.0.0.1:1/hook"}),
        json!({"type": "mcp_tool", "server": "demo", "tool": "echo"}),
    ];
    let entries: Vec<HookInfo> = bodies
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let definition: HookDefinition = serde_json::from_value(body.clone()).unwrap();
            let mut entry = info();
            entry.id = format!("hook-{index}");
            entry.handler_type = body["type"].as_str().unwrap().into();
            entry.config = hook_list_metadata(&serde_json::to_value(&definition).unwrap());
            entry.matcher = (index == 0).then(|| "Bash".into());
            entry
        })
        .collect();
    let catalog: Vec<HookEventMetadata> = LEGACY_EVENTS
        .iter()
        .map(|event| HookEventMetadata {
            event: (*event).into(),
            trigger_available: true,
            can_block: false,
        })
        .collect();
    let names = catalog
        .iter()
        .map(|event| event.event.as_str())
        .collect::<Vec<_>>();
    assert!(wire_catalog(&entries, false, &event_metadata_json(&catalog), &names).is_some());
    let document = list_document(&entries, false, &catalog);
    assert_eq!(document["total"].as_u64(), Some(entries.len() as u64));
    let decoded: core_wire::responses::hooks::HooksListResponse200 =
        serde_json::from_value(document).expect("hooks.list must satisfy its OpenAPI contract");
    assert_eq!(decoded.total, entries.len() as f64);
    let group = &decoded.events["PreToolUse"];
    assert_eq!(group.len(), entries.len());
    assert_eq!(group[0].matcher.as_deref(), Some("Bash"));
    for entry in group {
        let config = serde_json::to_value(&entry.config).unwrap();
        let object = config.as_object().unwrap();
        assert!(object.values().all(|value| !value.is_null()));
        for key in ["timeout_ms", "additionalContextLimit", "onFailure"] {
            assert!(!object.contains_key(key));
        }
    }
}

/// UT for the hooks.list event catalogue projection.
///
/// # Brief
/// - Events with a matcher field expose it; events without omit the key.
/// - Display text stays empty so client catalogues are not overwritten.
#[test]
fn ut_event_metadata_json_exposes_matcher_field_and_empty_display_text() {
    let catalog = vec![
        HookEventMetadata {
            event: "PreToolUse".into(),
            trigger_available: true,
            can_block: true,
        },
        HookEventMetadata {
            event: "Stop".into(),
            trigger_available: true,
            can_block: false,
        },
    ];
    let metadata = event_metadata_json(&catalog);
    let pre = metadata[0].as_object().unwrap();
    assert_eq!(pre["event"], "PreToolUse");
    assert_eq!(pre["matcherField"], "tool_name");
    assert_eq!(pre["summary"], "");
    assert_eq!(pre["description"], "");
    let stop = metadata[1].as_object().unwrap();
    assert_eq!(stop["event"], "Stop");
    assert!(!stop.contains_key("matcherField"));
}

/// UT: hooks.list requires an authenticated principal, like other extension reads.
#[test]
fn ut_hooks_list_authorization_matches_extension_reads() {
    assert!(
        authorize(Some(
            core_runtime_services::http_server::RequestPrincipal::Launcher
        ),)
        .is_ok()
    );
    assert!(
        authorize(Some(
            core_runtime_services::http_server::RequestPrincipal::Device {
                owner_id: "local-user".into(),
            }
        ),)
        .is_ok()
    );
    assert!(authorize(None).is_err());
}

#[test]
fn hooks_list_preserves_unrecognized_events_and_config() {
    let mut entry = info();
    entry.event = "CustomEvent".into();
    entry.config = json!({"type":"command","command":"echo test","timeout":5,"custom":true});
    let document = list_document(&[entry.clone()], true, &[]);
    assert_eq!(document["events"]["CustomEvent"][0]["config"], entry.config);
    assert_eq!(document["hooksDisabled"], true);
}

#[test]
fn hooks_query_preserves_session_selection_and_sdk_directory() {
    for (query, expected) in [
        ("directory=demo&workspace=main", None),
        ("directory=demo&sessionId=s1&workspace=main", Some("s1")),
    ] {
        let uri = format!("/api/v2/hooks?{query}").parse().unwrap();
        let Query(parsed) = Query::<HooksQuery>::try_from_uri(&uri).unwrap();
        let (directory, session) = parsed.location();
        assert_eq!(directory.as_deref(), Some("demo"));
        assert_eq!(session.as_deref(), expected);
    }
}

#[test]
fn hooks_list_keeps_integer_timeout_on_known_events() {
    let mut entry = info();
    entry.config["timeout"] = json!(5);
    let document = list_document(&[entry], false, &[]);
    assert_eq!(
        document["events"]["PreToolUse"][0]["config"]["timeout"].as_u64(),
        Some(5)
    );
}
