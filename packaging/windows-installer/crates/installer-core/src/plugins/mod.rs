//! Built-in compile-time installer plugins.

pub mod core_runtime;
pub mod optional_components;

use crate::payload::PayloadManifest;
use crate::plugin_manager::PluginManager;
use std::collections::HashMap;

/// Registers the default CodeAgent built-in plugins into `manager`.
pub fn register_default_plugins(manager: &mut PluginManager) {
    manager.register(core_runtime::CoreRuntimePlugin::default());
    manager.register(optional_components::OptionalComponentsPlugin::default());
}

/// Registers only the mandatory Core runtime plugin (when optional components come from profile/external plugins).
pub fn register_core_plugin(manager: &mut PluginManager, manifest: Option<&PayloadManifest>) {
    let mut core_size_mb = None;
    if let Some(m) = manifest {
        if let Some(entry) = m
            .entries
            .iter()
            .find(|e| e.id == core_runtime::CORE_COMPONENT_ID)
        {
            let bytes = if entry.unpacked_bytes > 0 {
                entry.unpacked_bytes
            } else {
                entry.size_bytes
            };
            core_size_mb = Some((((bytes as f64) / (1024.0 * 1024.0) * 10.0).round() / 10.0).max(0.1));
        }
    }
    manager.register(core_runtime::CoreRuntimePlugin {
        size_mb_override: core_size_mb,
    });
}

/// Computes component size overrides (in MB) for all entries in `payload-manifest.json`.
/// Only overrides entries that have `unpacked_bytes > 0` (real packaged payload sizes).
pub fn manifest_size_overrides_mb(manifest: Option<&PayloadManifest>) -> HashMap<String, f64> {
    let mut map = HashMap::new();
    if let Some(m) = manifest {
        for entry in &m.entries {
            if entry.unpacked_bytes > 0 {
                let mb = (((entry.unpacked_bytes as f64) / (1024.0 * 1024.0) * 10.0).round()
                    / 10.0)
                    .max(0.1);
                map.insert(entry.id.clone(), mb);
            }
        }
    }
    map
}

/// Registers default built-in plugins with real sizes extracted from `payload-manifest.json`.
pub fn register_default_plugins_with_manifest(
    manager: &mut PluginManager,
    manifest: Option<&PayloadManifest>,
) {
    let mut core_size_mb = None;
    let mut opt_sizes = HashMap::new();

    if let Some(m) = manifest {
        for entry in &m.entries {
            let bytes = if entry.unpacked_bytes > 0 {
                entry.unpacked_bytes
            } else {
                entry.size_bytes
            };
            let mb = ((bytes as f64) / (1024.0 * 1024.0) * 10.0).round() / 10.0;
            let mb = mb.max(0.1);
            if entry.id == core_runtime::CORE_COMPONENT_ID {
                core_size_mb = Some(mb);
            } else {
                opt_sizes.insert(entry.id.clone(), mb);
            }
        }
    }

    manager.register(core_runtime::CoreRuntimePlugin {
        size_mb_override: core_size_mb,
    });
    manager.register(optional_components::OptionalComponentsPlugin {
        size_overrides_mb: opt_sizes,
    });
}
