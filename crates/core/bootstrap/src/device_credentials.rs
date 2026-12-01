pub(crate) use codeagent_plugin_identity_and_credentials::DeviceCredentialsPlugin;
pub use codeagent_plugin_identity_and_credentials::{create_credentials, token_digest};
pub use core_contracts::identity::*;
pub use core_services::base::DeviceCredentials;

#[cfg(test)]
#[path = "../tests/unit/device_credentials/tests.rs"]
mod tests;
