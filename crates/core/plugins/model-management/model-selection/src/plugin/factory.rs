use super::{ModelSelectionPlugin, SelectionConfig};
use cordis_plugin_sdk::{Context, FiberHandle};
use std::io;

pub struct Factory;

impl Factory {
    pub async fn activate(
        &self,
        context: &Context,
        config: SelectionConfig,
    ) -> io::Result<FiberHandle> {
        context
            .plugin(ModelSelectionPlugin, config)
            .await
            .map_err(io::Error::other)
    }
}
