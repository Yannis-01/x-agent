pub use agent_contracts::identity::*;
pub(crate) use agent_identity::DeviceCredentialsPlugin;
pub use agent_identity::{create_credentials, token_digest};
pub use agent_service_contracts::DeviceCredentials;

#[cfg(test)]
#[path = "../tests/unit/device_credentials/tests.rs"]
mod tests;
