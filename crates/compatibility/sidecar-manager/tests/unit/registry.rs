use super::*;
use crate::protocol::{HookMode, HookPhase};
use serde_json::json;

#[test]
fn ut_load_sequence_is_monotonic() {
    let mut registry = PluginRegistry::default();
    let first = manifest("second");
    let second = manifest("first");
    let first = registry.register(&first, json!("entry-2")).unwrap();
    let second = registry.register(&second, json!("entry-1")).unwrap();
    assert_eq!(first.load_seq, 1);
    assert_eq!(second.load_seq, 2);
    let sorted = registry.sorted();
    assert_eq!(sorted[0].plugin_id, "second");
    assert_eq!(sorted[1].plugin_id, "first");
}

#[test]
fn ut_ack_cursor_never_goes_backwards() {
    let mut registry = PluginRegistry::default();
    registry
        .register(&manifest("demo"), json!("entry"))
        .unwrap();
    registry.acknowledge("demo", "e1.20".to_owned()).unwrap();
    registry.acknowledge("demo", "e1.10".to_owned()).unwrap();
    assert_eq!(
        registry.get("demo").unwrap().event_cursor.as_deref(),
        Some("e1.20")
    );
}

#[test]
fn ut_invalid_cursor_is_rejected() {
    let mut registry = PluginRegistry::default();
    registry
        .register(&manifest("demo"), json!("entry"))
        .unwrap();
    registry.acknowledge("demo", "e1.20".to_owned()).unwrap();
    let error = registry
        .acknowledge("demo", "not-a-cursor".to_owned())
        .unwrap_err();
    assert_eq!(error, "invalid event cursor");
    assert_eq!(
        registry.get("demo").unwrap().event_cursor.as_deref(),
        Some("e1.20")
    );
}

#[test]
fn ut_unsupported_hook_declaration_is_rejected() {
    let mut registry = PluginRegistry::default();
    let mut manifest = manifest("demo");
    manifest.hooks = vec![HookDeclaration {
        event: "chat/message".to_owned(),
        phase: HookPhase::After,
        hook: "opencode.chat.before".to_owned(),
        mode: HookMode::Chain,
    }];
    let error = registry.register(&manifest, json!("entry")).unwrap_err();
    assert!(error.contains("unsupported standard event declaration"));
}

#[test]
fn ut_ecosystem_hook_name_is_adapter_owned() {
    let mut registry = PluginRegistry::default();
    let mut manifest = manifest("demo");
    manifest.hooks = vec![HookDeclaration {
        event: "chat/message".to_owned(),
        phase: HookPhase::Before,
        hook: "opencode.chat.before".to_owned(),
        mode: HookMode::Chain,
    }];
    registry.register(&manifest, json!("entry")).unwrap();
    assert_eq!(
        registry.get("demo").unwrap().hooks.first().unwrap().hook,
        "opencode.chat.before"
    );
}

fn manifest(plugin_id: &str) -> ManifestReport {
    ManifestReport {
        plugin_id: plugin_id.to_owned(),
        source_digest: None,
        hooks: Vec::new(),
        tools: Vec::new(),
        commands: Vec::new(),
        subscriptions: Vec::new(),
    }
}
