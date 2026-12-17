//! Bridge CodeAgent extension scripts into the native runtime.

use crate::service::runtime_plugins::extension_sidecar_sdk::CoreSidecarServiceRouter;
use codeagent_compatibility_plugin_host_manager::{
    DEFAULT_IDLE_EXIT_SECS, GrantKind, HookGrant, IDLE_EXIT_RANGE_SECS, PluginLoadRequest,
    SDK_METHODS, SidecarBridge, SidecarPolicy, UnitProcessTransport,
};
use codeagent_plugin_ecosystem_compatibility::{
    COMPONENT_ID, ExtensionSidecarConfig, ExtensionSidecarPlugin, LOG_TARGET,
};
use core_contracts::PluginId;
use std::{
    io,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// 单元空闲退出的秒数，取值 10～600，缺省 60。
const IDLE_EXIT_ENV: &str = "CODEAGENT_EXTENSION_UNIT_IDLE_EXIT_S";

pub(crate) async fn mount_extension_sidecar(
    runtime: &mut crate::service::builtin_runtime::BuiltinRuntime,
    state: &crate::ServerState,
    data_dir: &Path,
) -> io::Result<()> {
    let requirements = state
        .host
        .execution_recovery
        .as_ref()
        .map(|journal| journal.requirements());
    if let Some(registry) = requirements {
        registry.publish(Default::default())?;
    }
    let entries = discover_extensions(data_dir);
    let security_plugin_ids: std::collections::HashSet<_> =
        std::env::var("CODEAGENT_SECURITY_PLUGIN_IDS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
    if entries.is_empty() && security_plugin_ids.is_empty() {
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
    let (node, entry) = sidecar_runtime()?;
    let mut policy = SidecarPolicy::new(&node, &entry, &workspace);
    policy.security_plugin_ids = security_plugin_ids;
    policy.allowed_entries = entries
        .iter()
        .map(|entry| Arc::from(entry.to_string_lossy().as_ref()))
        .collect();
    let filter = scopes.clone().map(|grants| {
        Arc::new(move |plugin: &str, session: &str| grants.allows(plugin, session))
            as Arc<codeagent_compatibility_plugin_host_manager::SessionFilter>
    });
    policy.idle_exit = Some(idle_exit());
    // 启动时不拉起单元：只登记要装载的插件，会话创建或第一轮对话时由插件按需拉起。
    let bridge = SidecarBridge::new_scoped(
        policy,
        Arc::new(UnitProcessTransport::new(&node, &entry)),
        filter,
    );
    bridge
        .set_service_router(Arc::new(CoreSidecarServiceRouter {
            context: runtime.context(),
        }))
        .await;
    let mut registered = std::collections::HashSet::new();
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
        if let Err(error) = bridge.register_plugin(request).await {
            tracing::warn!(
                target: LOG_TARGET,
                entry = %entry.display(),
                error = ?error,
                "CodeAgent extension registration failed"
            );
        } else {
            registered.insert(plugin_id);
        }
    }
    tracing::info!(target: LOG_TARGET, extensions = registered.len(), "CodeAgent extensions registered for on-demand loading");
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
        // Explicit workspace dependencies gate admission and recovery before
        // the first loop phase. Optional extensions still start on demand.
        if registry.needs_preflight(&registered) {
            match bridge.ensure_ready().await {
                Ok(_) => {
                    let loaded = bridge.snapshot().await.plugins;
                    registered.retain(|id| loaded.contains(id));
                }
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, error = ?error, "required extensions unavailable");
                    registered.clear();
                }
            }
        }
        registry.publish(registered)?;
    }
    tracing::info!(target: LOG_TARGET, "CodeAgent extension sidecar mounted");
    Ok(())
}

fn sidecar_runtime() -> io::Result<(String, String)> {
    let node = env_value("CODEAGENT_SIDECAR_NODE", "node")?;
    let entry = match std::env::var_os("CODEAGENT_SIDECAR_RUNTIME") {
        Some(value) => value
            .into_string()
            .map_err(|_| io::Error::new(ErrorKind::InvalidData, "sidecar runtime is not UTF-8"))?,
        None => runtime_entry(),
    };
    Ok((node, entry))
}

fn idle_exit() -> Duration {
    if let Some(value) = std::env::var_os(IDLE_EXIT_ENV) {
        if let Some(seconds) = value
            .to_str()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|seconds| IDLE_EXIT_RANGE_SECS.contains(seconds))
        {
            return Duration::from_secs(seconds);
        }
        tracing::warn!(
            target: LOG_TARGET,
            value = ?value,
            default_secs = DEFAULT_IDLE_EXIT_SECS,
            "invalid idle exit configuration; using the default"
        );
    }
    Duration::from_secs(DEFAULT_IDLE_EXIT_SECS)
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

/// 单元入口是 CodeAgentPluginHost 运行时核心的 `core/src/main.ts`，由内核直接拉起。
fn runtime_entry() -> String {
    // 发布包把运行时放在 `resources/sidecar/<包名>/`，保持包之间的相对路径。
    let packaged = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .and_then(|bin| bin.parent().map(Path::to_path_buf))
        .map(|root| root.join("resources/sidecar/core/src/main.ts"))
        .filter(|path| path.exists());
    if let Some(path) = packaged {
        return path.to_string_lossy().into_owned();
    }
    // 开发时用 CODEAGENT_AGENT_PLUGIN_HOST 指向 CodeAgentPluginHost 的检出。
    if let Some(root) = std::env::var_os("CODEAGENT_AGENT_PLUGIN_HOST") {
        let entry = PathBuf::from(root).join("ts-runtime/packages/core/src/main.ts");
        if entry.is_file() {
            return entry.to_string_lossy().into_owned();
        }
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../../AgentPluginHost/ts-runtime/packages/core/src/main.ts")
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
        .unwrap_or_else(|| PathBuf::from(workspace))
        .to_string_lossy()
        .into_owned();
    PluginLoadRequest {
        plugin_id,
        ecosystem: "codeagent".to_owned(),
        entry: entry.to_string_lossy().into_owned(),
        directory: directory.clone(),
        worktree: directory,
        scope: "user".to_owned(),
        source_digest: None,
        init: serde_json::Map::new(),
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
