//! 读取沙箱配置的适配：登记配置项、读取配置并订阅配置变更通知。
use crate::{settings::SandboxSettings, state::SettingsCache};
use configuration_and_feature_flags_contracts::services::{
    ConfigChanged, ConfigSchemaRegistry, SettingsChange, SettingsProvider,
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use std::{io, sync::Arc};

/// 登记配置项并创建配置缓存；挂载了配置模块时订阅它的配置变更通知。
pub fn mount(
    ctx: &PluginRunContext,
    fallback: SandboxSettings,
) -> io::Result<Arc<SettingsCache>> {
    // 未登记的配置项不会出现在读取结果里。
    if let Ok(registry) = ctx.service_snapshot::<ConfigSchemaRegistry>() {
        registry
            .register_fields(crate::settings::field_registration())
            .map_err(io::Error::other)?;
    }
    let provider = ctx
        .service_snapshot::<SettingsProvider>()
        .ok()
        .map(|provider| (*provider).clone());
    let cache = Arc::new(SettingsCache::new(provider, fallback));
    let changed = Arc::clone(&cache);
    ctx.on::<ConfigChanged>(
        Listener::observer(move |_, _change: SettingsChange| {
            let changed = Arc::clone(&changed);
            async move {
                changed.refresh();
                Ok::<(), cordis_plugin_sdk::CallbackError>(())
            }
        })
        .options(ListenerOptions::global()),
    )
    .map_err(io::Error::other)?;
    Ok(cache)
}