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

#[test]
fn model_port_service_name_is_stable() {
    use agent_runtime_contracts::agent_kernel::AgentKernelModelPortService;
    use codeagent_plugin_cac_llm::ModelPortPlugin;
    assert_eq!(
        AgentKernelModelPortService::NAME,
        "agent_kernel.model_port.v1"
    );
    assert_eq!(ModelPortPlugin.name(), "agent_kernel.model_port.v1");
}
