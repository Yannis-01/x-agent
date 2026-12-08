use codeagent_plugin_hook_management::{DESCRIPTOR, Factory, PLUGIN_ID};
use cordis_plugin_sdk::{Event, Service};
use hook_management_contracts::services::{CodeAgentHooksService, ExecuteCodeAgentHook};
use hook_management_contracts::{HookDecision, HookDefinition};
#[test]
fn independent_plugin_owns_a_typed_internal_bridge_and_shared_service() {
    assert_eq!(PLUGIN_ID, "hook_management");
    assert_eq!(Factory.descriptor(), DESCRIPTOR);
    assert_eq!(
        DESCRIPTOR.crate_name,
        Some("codeagent_plugin_hook_management")
    );
    assert_eq!(ExecuteCodeAgentHook::NAME, "codeagent_execute_hook");
    assert_eq!(CodeAgentHooksService::NAME, "codeagent.hooks");
    assert!(
        HookDecision::Deny > HookDecision::Defer
            && HookDecision::Defer > HookDecision::Ask
            && HookDecision::Ask > HookDecision::Allow
    );
}
#[test]
fn legacy_inprocess_callbacks_cannot_be_deserialized_as_executable_handlers() {
    for kind in ["function", "callback"] {
        let value = serde_json::json!({"type":kind,"command":"must-not-run"});
        assert!(serde_json::from_value::<HookDefinition>(value).is_err());
    }
}
