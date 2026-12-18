//! Built-in compile-time installer plugins.

pub mod core_runtime;
pub mod optional_components;
pub mod win_restricted_sandbox;

use crate::payload::PayloadManifest;
use crate::plugin_manager::PluginManager;
use crate::plugins::win_restricted_sandbox::{SANDBOX_COMPONENT_ID, WinRestrictedSandboxPlugin};
use std::collections::HashMap;

/// Registers the default CodeAgent built-in plugins into `manager`.
pub fn register_default_plugins(manager: &mut PluginManager) {
    manager.register(core_runtime::CoreRuntimePlugin::default());
    manager.register(optional_components::OptionalComponentsPlugin::default());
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

/// Registers only the mandatory Core runtime plugin, and the sandbox
/// component when the profile asks for it. Optional components then come
/// from external plugins.
pub fn register_core_plugin(
    manager: &mut PluginManager,
    manifest: Option<&PayloadManifest>,
    include_sandbox: bool,
) {
    let sizes = manifest_size_overrides_mb(manifest);
    manager.register(core_runtime::CoreRuntimePlugin {
        size_mb_override: sizes.get(core_runtime::CORE_COMPONENT_ID).copied(),
    });
    if cfg!(windows) && include_sandbox {
        register_sandbox_plugin(manager, manifest, &sizes);
    }
}

fn register_sandbox_plugin(
    manager: &mut PluginManager,
    manifest: Option<&PayloadManifest>,
    sizes: &HashMap<String, f64>,
) {
    let payload_present = manifest
        .is_some_and(|m| m.entries.iter().any(|entry| entry.id == SANDBOX_COMPONENT_ID));
    let plugin = WinRestrictedSandboxPlugin::with_size(sizes.get(SANDBOX_COMPONENT_ID).copied())
        .with_payload_present(payload_present);
    manager.register(plugin);
}

/// Registers default built-in plugins with real sizes extracted from `payload-manifest.json`.
pub fn register_default_plugins_with_manifest(
    manager: &mut PluginManager,
    manifest: Option<&PayloadManifest>,
    include_sandbox: bool,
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
    if cfg!(windows) && include_sandbox {
        register_sandbox_plugin(manager, manifest, &manifest_size_overrides_mb(manifest));
    }
    manager.register(optional_components::OptionalComponentsPlugin {
        size_overrides_mb: opt_sizes,
    });
}
