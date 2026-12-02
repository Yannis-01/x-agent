use super::CacLlmPlugin;
use cordis_plugin_sdk::{Context, FiberHandle};
use core_contracts::ModelRef;
use std::io;

pub struct Factory;

impl Factory {
    pub async fn activate(&self, context: &Context, default: ModelRef) -> io::Result<FiberHandle> {
        context
            .plugin(CacLlmPlugin, default)
            .await
            .map_err(io::Error::other)
    }
}
