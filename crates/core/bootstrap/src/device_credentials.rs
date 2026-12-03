pub(crate) use codeagent_plugin_identity_and_credentials::DeviceCredentialsPlugin;
pub use codeagent_plugin_identity_and_credentials::{create_credentials, token_digest};
pub use identity_and_credentials_contracts::identity::*;
pub use identity_and_credentials_contracts::services::DeviceCredentials;

#[cfg(test)]
#[path = "../tests/unit/device_credentials/tests.rs"]
mod tests;
