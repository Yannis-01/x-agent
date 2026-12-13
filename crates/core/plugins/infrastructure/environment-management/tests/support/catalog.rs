use cordis_plugin_sdk::Context;
use environment_management_contracts::{Declaration, EnvironmentRegistry};

pub fn catalog(context: &Context) -> Vec<Declaration> {
    context
        .get::<EnvironmentRegistry>()
        .unwrap()
        .call(|registry, _| registry.catalog())
        .unwrap()
        .unwrap()
}
