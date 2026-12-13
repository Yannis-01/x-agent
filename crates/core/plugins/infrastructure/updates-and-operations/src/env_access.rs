//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CLI_INSTALL_DIR"),
    Field::new("CODEAGENT3_CONFIG_DIR"),
    Field::new("CODEAGENT3_ENTRYPOINT"),
    Field::new("CODEAGENT3_SILENT_UPDATE_INITIAL_DELAY_MS"),
    Field::new("CODEAGENT3_SILENT_UPDATE_INTERVAL_MS"),
    Field::new("CODEAGENTCLI_INSTALL_DIR"),
    Field::new("CODEAGENT_RELEASE_LAUNCHER"),
    Field::new("CODEAGENT_RELEASE_PUBLIC_KEY"),
    Field::new("CODEAGENT_RELEASE_ROOT"),
    Field::new("CODEAGENT_UPDATE_CLIENT_TYPE"),
    Field::new("CODEAGENT_UPDATE_PACKAGE_TYPE"),
    Field::new("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE"),
    Field::new("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_VERSION_ACCESS"),
    Field::new("ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST"),
    Field::new("LOCALAPPDATA"),
    Field::new("NODE_EXTRA_CA_CERTS"),
    Field::new("PATH"),
);
