//! Bridge CodeAgent extension scripts into the native runtime.

use crate::service::runtime_plugins::extension_sidecar_sdk::CoreSidecarServiceRouter;
use codeagent_compatibility_sidecar_manager::{
    GrantKind, HookGrant, NodeProcessTransport, PluginLoadRequest, SDK_METHODS, SidecarBridge,
    SidecarPolicy,
};
use codeagent_plugin_ecosystem_compatibility::{
    COMPONENT_ID, ExtensionSidecarConfig, ExtensionSidecarPlugin, LOG_TARGET,
};
use core_contracts::PluginId;
use serde_json::json;
use std::{
    io,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) async fn mount_extension_sidecar(
    runtime: &mut crate::service::builtin_runtime::BuiltinRuntime,
    state: &crate::ServerState,
    data_dir: &Path,
) -> io::Result<()> {
    let requirements = state
        .host
        .execution_recovery
        .as_ref()
        .map(|journal| &journal.requirements);
    if let Some(registry) = requirements {
        registry.publish(Default::default())?;
    }
    let entries = discover_extensions(data_dir);
    if entries.is_empty() {
        tracing::info!(
            target: LOG_TARGET,
            data_dir = %data_dir.display(),
            "no CodeAgent extension scripts found; sidecar disabled"
        );
        return Ok(());
    }
    let scopes = requirements
        .and_then(|registry| registry.session_extensions())
        .cloned();
    let entries_by_id = plugin_ids(&entries);
    if let Some(scopes) = &scopes
        && entries_by_id
            .iter()
            .all(|(id, _)| scopes.sessions_for(id).is_empty())
    {
        return Ok(());
    }
    let workspace = Arc::from(std::env::current_dir()?.to_string_lossy().as_ref());
    let (node, entry, adapter_dir) = sidecar_runtime()?;
    let mut policy = SidecarPolicy::new(&node, &entry, &workspace);
    policy.allowed_entries = entries
        .iter()
        .map(|entry| Arc::from(entry.to_string_lossy().as_ref()))
        .collect();
    let transport = Arc::new(NodeProcessTransport::new(
        &node,
        &entry,
        &[format!("--adapter-dir={adapter_dir}")],
    ));
    let filter = scopes.clone().map(|grants| {
        Arc::new(move |plugin: &str, session: &str| grants.allows(plugin, session))
            as Arc<codeagent_compatibility_sidecar_manager::runtime::SessionFilter>
    });
    let bridge = match SidecarBridge::start_scoped(policy, transport, filter).await {
        Ok(bridge) => bridge,
        Err(error) => {
            tracing::warn!(target: LOG_TARGET, error = ?error, "CodeAgent extension sidecar unavailable");
            return Ok(());
        }
    };
    bridge
        .set_service_router(Arc::new(CoreSidecarServiceRouter {
            context: runtime.context(),
        }))
        .await;
    let mut loaded = std::collections::HashSet::new();
    for (plugin_id, entry) in entries_by_id {
        let mut request = load_request(&entry, &workspace, plugin_id.clone());
        if let Some(scopes) = &scopes {
            let sessions = scopes.sessions_for(&plugin_id);
            if sessions.is_empty() {
                continue;
            }
            for grant in &mut request.grants {
                grant.session_ids = sessions.clone();
                // A profile enables hooks and events, never ambient SDK writes.
                grant.capabilities.clear();
            }
        }
        if let Err(error) = bridge.load_plugin(request).await {
            tracing::warn!(
                target: LOG_TARGET,
                entry = %entry.display(),
                error = ?error,
                "CodeAgent extension load failed"
            );
        } else {
            loaded.insert(plugin_id);
        }
    }
    let plugins = bridge.snapshot().await.plugins;
    tracing::info!(target: LOG_TARGET, plugins = ?plugins, "CodeAgent extension sidecar plugins loaded");
    let Some(scope) = state
        .tool_runtime
        .as_ref()
        .map(|handle| handle.authority.root_scope().clone())
    else {
        if let Err(error) = bridge.shutdown().await {
            tracing::warn!(target: LOG_TARGET, error = ?error, "sidecar shutdown failed");
        }
        return Ok(());
    };
    let config = ExtensionSidecarConfig {
        bridge: bridge.clone(),
        scope,
        workspace,
    };
    let mounted = runtime
        .mount(PluginId::from(COMPONENT_ID), ExtensionSidecarPlugin, config)
        .await;
    match mounted {
        Ok(state) if state == cordis_rs::FiberState::Active => {}
        Ok(state) => return Err(io::Error::other(format!("{COMPONENT_ID} state: {state:?}"))),
        Err(error) => {
            if let Err(shutdown) = bridge.shutdown().await {
                tracing::warn!(target: LOG_TARGET, error = ?shutdown, "sidecar stop after mount failure failed");
            }
            return Err(io::Error::other(format!("mount {COMPONENT_ID}: {error}")));
        }
    }
    if let Some(registry) = requirements {
        registry.publish(loaded)?;
    }
    tracing::info!(target: LOG_TARGET, "CodeAgent extension sidecar mounted");
    Ok(())
}

fn sidecar_runtime() -> io::Result<(String, String, String)> {
    let node = env_value("CODEAGENT_SIDECAR_NODE", "node")?;
    let entry = match std::env::var_os("CODEAGENT_SIDECAR_RUNTIME") {
        Some(value) => value
            .into_string()
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "sidecar runtime is not UTF-8"))?,
        None => runtime_entry(),
    };
    let adapter_dir = match std::env::var_os("CODEAGENT_SIDECAR_ADAPTER_DIR") {
        Some(value) => value
            .into_string()
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "adapter path is not UTF-8"))?,
        None => default_adapter_dir(&entry),
    };
    Ok((node, entry, adapter_dir))
}

fn env_value(name: &str, fallback: &str) -> io::Result<String> {
    std::env::var_os(name)
        .map(|value| {
            value
                .into_string()
                .map_err(|_| io::Error::new(ErrorKind::InvalidData, format!("{name} is not UTF-8")))
        })
        .unwrap_or_else(|| Ok(fallback.to_owned()))
}

fn runtime_entry() -> String {
    let packaged = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .and_then(|bin| bin.parent().map(Path::to_path_buf))
        .map(|root| root.join("resources/sidecar/agent-plugin-host.mjs"))
        .filter(|path| path.exists());
    packaged
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../crates/compatibility/sidecar-manager/sidecar/agent-plugin-host.mjs")
                .to_string_lossy()
                .into_owned()
        })
}

fn default_adapter_dir(entry: &str) -> String {
    // TODO: Build integration is incomplete. The CI platform does not provide a
    // sidecar source checkout, and wiki_desktop.py does not package
    // resources/sidecar yet. Once both are wired, the packaged layout below is
    // used automatically.
    // Release packages place the built adapter beside the supervisor entry, so
    // the packaged layout is resolved before any local source checkout.
    let packaged = Path::new(entry)
        .parent()
        .unwrap_or(Path::new("."))
        .join("runtime");
    if packaged.is_dir() {
        return packaged.to_string_lossy().into_owned();
    }
    // Debug builds set CODEAGENT_AGENT_PLUGIN_HOST to a local AgentPluginHost
    // checkout; the adapter keeps its repository-relative location.
    if let Some(root) = std::env::var_os("CODEAGENT_AGENT_PLUGIN_HOST") {
        let directory = PathBuf::from(root).join("ts-runtime/packages/adapter-codeagent");
        if directory.is_dir() {
            return directory.to_string_lossy().into_owned();
        }
    }
    // Keep the sibling checkout as a convenience for the standard workspace
    // layout; CODEAGENT_AGENT_PLUGIN_HOST overrides it for other checkouts.
    let development = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../../AgentPluginHost/ts-runtime/packages/adapter-codeagent");
    if development.is_dir() {
        return development.to_string_lossy().into_owned();
    }
    PathBuf::from("AgentPluginHost/ts-runtime/packages/adapter-codeagent")
        .to_string_lossy()
        .into_owned()
}

fn discover_extensions(data_dir: &Path) -> Vec<PathBuf> {
    if let Some(value) = std::env::var_os("CODEAGENT_SIDECAR_EXTENSIONS") {
        return paths_from_list(value.to_string_lossy().as_ref());
    }
    if let Some(directory) = std::env::var_os("CODEAGENT_SIDECAR_EXTENSIONS_DIR") {
        return scan_extensions(PathBuf::from(directory)).unwrap_or_default();
    }
    let current = std::env::current_dir().ok();
    let user_dir =
        codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths::from_env()
            .ok()
            .map(|paths| paths.user_dir);
    tracing::debug!(
        target: LOG_TARGET,
        data_dir = %data_dir.display(),
        user_dir = ?user_dir,
        "scanning CodeAgent extension directories"
    );
    let directories = [
        user_dir.map(|user_dir| user_dir.join("extensions")),
        Some(data_dir.join("extensions")),
        Some(data_dir.join(".cac/extensions")),
        current.map(|current| current.join(".cac/extensions")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    scan_extension_directories(directories)
}

fn paths_from_list(value: &str) -> Vec<PathBuf> {
    value
        .split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .filter(|entry| entry.exists())
        .collect()
}

fn scan_extension_directories(directories: Vec<PathBuf>) -> Vec<PathBuf> {
    directories
        .into_iter()
        .filter_map(scan_extensions)
        .flatten()
        .collect()
}

fn scan_extensions(directory: PathBuf) -> Option<Vec<PathBuf>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(directory).ok()?.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|extension| {
            matches!(
                extension.to_string_lossy().as_ref(),
                "ts" | "mjs" | "js" | "cjs"
            )
        }) {
            entries.push(path);
        }
    }
    entries.sort();
    Some(entries)
}

fn plugin_ids(entries: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut used = std::collections::HashSet::new();
    entries
        .iter()
        .map(|entry| {
            let base = entry
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "extension".to_owned());
            let mut plugin_id = base.clone();
            let mut sequence = 2_u32;
            while !used.insert(plugin_id.clone()) {
                plugin_id = format!("{base}-{sequence}");
                sequence = sequence.saturating_add(1);
            }
            (plugin_id, entry.clone())
        })
        .collect()
}

fn load_request(entry: &Path, workspace: &str, plugin_id: String) -> PluginLoadRequest {
    let directory = entry
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(workspace));
    PluginLoadRequest {
        plugin_id,
        ecosystem: "codeagent".to_owned(),
        entry: entry.to_path_buf(),
        directory: directory.clone(),
        worktree: directory,
        scope: "user".to_owned(),
        source_digest: None,
        init: json!({}),
        grants: vec![HookGrant {
            grant_id: "local-sidecar-sdk".to_owned(),
            kind: GrantKind::Sdk,
            session_ids: vec!["*".to_owned()],
            capabilities: SDK_METHODS
                .iter()
                .map(|method| (*method).to_owned())
                .collect(),
        }],
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/service/runtime_plugins/extension_sidecar/tests.rs"]
mod tests;
