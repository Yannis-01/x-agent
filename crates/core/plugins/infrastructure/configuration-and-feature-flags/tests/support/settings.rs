use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths},
};
use cordis_plugin_sdk::{Context, FiberHandle};
use std::sync::Arc;

/// These lifecycle tests inspect the engine prepared for the mounted plugin.
pub async fn mount(context: &Context, paths: SettingsPaths) -> (FiberHandle, Arc<SettingsEngine>) {
    let fiber = context.plugin(SettingsPlugin, Some(paths)).await.unwrap();
    let input = fiber
        .effective_config()
        .unwrap()
        .get::<Arc<SettingsEngine>>()
        .unwrap();
    (fiber, Arc::clone(input.as_ref()))
}
