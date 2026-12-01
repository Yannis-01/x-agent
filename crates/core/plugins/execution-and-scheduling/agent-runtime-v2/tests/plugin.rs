use codeagent_plugin_agent_runtime_v2::{Factory, PLUGIN_ID};

#[test]
fn v2_descriptor_and_factory_activation_use_the_v2_plugin_id() {
    assert_eq!(PLUGIN_ID, "agent_runtime_v2");
    assert_eq!(Factory::new().activation().plugin_id(), "agent_runtime_v2");
    assert_eq!(Factory.descriptor().plugin_id, "agent_runtime_v2");
}
