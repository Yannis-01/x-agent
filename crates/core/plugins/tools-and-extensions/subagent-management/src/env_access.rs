//! Environment settings consumed while constructing agent asset roots.

use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT3_ADDITIONAL_ASSETS_DIR"),
    Field::new("OPENCODE_CONFIG_DIR"),
);
