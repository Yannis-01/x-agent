//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT3_ADDITIONAL_ASSETS_DIR"),
    Field::new("CODEAGENT3_CONFIG_DIR"),
    Field::new("CODEAGENT3_ENTRYPOINT"),
    Field::new("CODEAGENT3_INTERNAL_FC_OVERRIDES").sensitive(),
    Field::new("CODEAGENT3_SESSION_ACCESS_TOKEN").sensitive(),
    Field::new("CODEAGENT3_WEBSOCKET_AUTH_FILE_DESCRIPTOR").sensitive(),
    Field::new("FF_ENABLE_AUTO_REFRESH"),
    Field::new("GITHUB_ACTIONS"),
);
