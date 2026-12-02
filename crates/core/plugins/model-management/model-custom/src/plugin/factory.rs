use super::CustomModelPlugin;
use crate::ProviderRegistration;
use cordis_plugin_sdk::{Context, FiberHandle};
use std::io;

pub struct Factory;

impl Factory {
    pub async fn activate(
        &self,
        context: &Context,
        config: ProviderRegistration,
    ) -> io::Result<FiberHandle> {
        context
            .plugin(CustomModelPlugin, config.into())
            .await
            .map_err(io::Error::other)
    }
}
