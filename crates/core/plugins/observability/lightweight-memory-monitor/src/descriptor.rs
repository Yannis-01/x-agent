//! 逻辑插件身份；Cordis 组件的服务名不是额外的插件 ID。

/// 本插件在 Core 插件清单中的目录项。
pub const DESCRIPTOR: &core_contracts::plugin_descriptor::LogicalPluginDescriptor =
    core_plugin_catalog::find("lightweight_memory_monitor")
        // PANIC-SAFETY: the plugin ID is a compile-time-fixed built-in identity and the catalog
        // registration is guarded by `sdv_descriptor_is_delivered_in_observability_domain`.
        .expect("lightweight_memory_monitor is a built-in plugin");
/// 本插件的逻辑插件 ID。
pub const PLUGIN_ID: &str = DESCRIPTOR.plugin_id;
