use codeagent_plugin_environment_management::{DESCRIPTOR, Factory, PLUGIN_ID};
use cordis_plugin_sdk::Service;
use environment_management_contracts::{
    EnvironmentProvider, EnvironmentRegistry, EnvironmentWriter,
};

#[test]
fn environment_services_and_factory_have_stable_identities() {
    assert_eq!(PLUGIN_ID, "environment_management");
    assert_eq!(DESCRIPTOR.domain, "infrastructure");
    assert_eq!(
        Factory.descriptor().crate_name,
        Some("codeagent_plugin_environment_management")
    );
    assert_eq!(EnvironmentRegistry::NAME, "codeagent.environment.registry");
    assert_eq!(EnvironmentProvider::NAME, "codeagent.environment.provider");
    assert_eq!(EnvironmentWriter::NAME, "codeagent.environment.writer");
}
