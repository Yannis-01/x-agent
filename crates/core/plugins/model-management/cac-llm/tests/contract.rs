use codeagent_plugin_cac_llm::{CacLlmPlugin, DESCRIPTOR, PLUGIN_ID};
use cordis_plugin_sdk::{Plugin, Service};
use model_access_contracts::services::LlmRuntime;

#[test]
fn plugin_identity_and_existing_service_name_are_stable() {
    assert_eq!(PLUGIN_ID, "cac_llm");
    assert_eq!(DESCRIPTOR.domain, "model-management");
    assert_eq!(DESCRIPTOR.crate_name, Some("codeagent_plugin_cac_llm"));
    assert_eq!(CacLlmPlugin.name(), "cac-llm");
    assert_eq!(LlmRuntime::NAME, "codeagent.model.catalog");
}
