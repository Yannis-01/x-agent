use codeagent_plugin_local_subprocess_executor::Factory;

#[test]
fn descriptor_owns_the_local_subprocess_logical_plugin() {
    assert_eq!(Factory.descriptor().plugin_id, "local_subprocess_executor");
    assert_eq!(
        Factory.descriptor().crate_name,
        Some("codeagent_plugin_local_subprocess_executor")
    );
}
