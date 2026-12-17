use super::*;
use hook_management_contracts::{HookEventMetadata, HookInfo, HookLevel, HookSourceKind};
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
    assert_eq!(object["event"], "PreToolUse");
    assert_eq!(object["source"], "userSettings");
    assert_eq!(object["config"]["command"], "echo fixture");
}

/// UT for the hooks.list entry projection with present optionals.
///
/// # Brief
/// - Set matcher, plugin name and unavailable reason.
/// - The wire entry keeps all three fields.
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
    assert_eq!(object["unavailableReason"], "hook.event_not_triggered");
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
