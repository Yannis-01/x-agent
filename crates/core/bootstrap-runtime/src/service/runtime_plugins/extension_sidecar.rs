//! Bridge CodeAgent extension scripts into the native runtime.

use crate::service::runtime_plugins::extension_sidecar_sdk::CoreSidecarServiceRouter;
use codeagent_compatibility_plugin_host_manager::{
    DEFAULT_IDLE_EXIT_SECS, IDLE_EXIT_RANGE_SECS, SidecarBridge, SidecarErrorKind, SidecarPolicy,
    UnitProcessTransport,
};
use codeagent_plugin_ecosystem_compatibility::{
    COMPONENT_ID, DiscoverySources, ExtensionSidecarConfig, ExtensionSidecarPlugin, LOG_TARGET,
    discovery,
};
use context_management_contracts::session::service::ActiveSessionService;
use core_contracts::PluginId;
use serde::{Deserialize, Serialize};
use std::{
    io,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

/// 单元空闲退出的秒数，取值 10～600，缺省 60。
const IDLE_EXIT_ENV: &str = "CODEAGENT_EXTENSION_UNIT_IDLE_EXIT_S";

fn sidecar_error_type(kind: SidecarErrorKind) -> &'static str {
    match kind {
        SidecarErrorKind::NodeUnavailable => "node_unavailable",
        SidecarErrorKind::TransportUnavailable => "transport_unavailable",
        SidecarErrorKind::HandshakeTimeout => "handshake_timeout",
        SidecarErrorKind::RequestTimeout => "request_timeout",
        SidecarErrorKind::ProtocolMismatch => "protocol_mismatch",
        SidecarErrorKind::MethodMissing => "method_missing",
        SidecarErrorKind::AdapterUnsupported => "adapter_unsupported",
        SidecarErrorKind::InvalidRequest => "invalid_request",
        SidecarErrorKind::WorkerGone => "worker_gone",
        SidecarErrorKind::Internal => "internal",
    }
}

pub(crate) async fn mount_extension_sidecar(
    runtime: &mut crate::service::builtin_runtime::BuiltinRuntime,
    state: &crate::ServerState,
    data_dir: &Path,
) -> io::Result<()> {
    mount_extension_sidecar_with_bridge(runtime, state, data_dir)
        .await
        .map(|_| ())
}

/// [`mount_extension_sidecar`] 的可观测变体：挂载成功时返回桥接层，供测试断言
/// 旧扩展与插件扩展的登记情况。未挂载时返回 `None`。
pub(crate) async fn mount_extension_sidecar_with_bridge(
    runtime: &mut crate::service::builtin_runtime::BuiltinRuntime,
    state: &crate::ServerState,
    data_dir: &Path,
) -> io::Result<Option<SidecarBridge>> {
    let requirements = state
        .host
        .execution_recovery
        .as_ref()
        .map(|journal| journal.requirements());
    if let Some(registry) = requirements {
        registry.publish(Default::default())?;
    }
    let user_dir =
        codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths::from_env()
            .ok()
            .map(|paths| paths.user_dir);
    let mut sources = DiscoverySources::new(data_dir, user_dir);
    if let Some(subprocess) = runtime
        .context()
        .get::<subprocess_contracts::SubprocessExecutorService>()
        .ok()
        .and_then(|service| service.call(|service, _| service.clone()).ok())
    {
        sources = sources.with_subprocess(subprocess);
    }
    let entries = discovery::discover_extensions(&sources).await;
    let security_plugin_ids: std::collections::HashSet<_> =
        std::env::var("CODEAGENT_SECURITY_PLUGIN_IDS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
    let runtime_available = runtime_entry_available();
    if !sidecar_required(
        !entries.is_empty(),
        !security_plugin_ids.is_empty(),
        runtime_available,
    ) {
        tracing::info!(
            target: LOG_TARGET,
            "no CodeAgent extension scripts and no plugin extension runtime; sidecar disabled"
        );
        return Ok(None);
    }
    let scopes = requirements
        .and_then(|registry| registry.session_extensions())
        .cloned();
    let entries_by_id = discovery::plugin_ids(&entries);
    let meta_dir = sources
        .user_dir
        .clone()
        .unwrap_or_else(|| data_dir.to_path_buf())
        .join("extensions");
    let states = touch_extension_meta(&entries_by_id, &meta_dir);
    let first = states.iter().filter(|state| **state == "first").count();
    let updated = states.iter().filter(|state| **state == "updated").count();
    let same = states.iter().filter(|state| **state == "same").count();
    if !states.is_empty() {
        tracing::info!(
            target: LOG_TARGET,
            first,
            updated,
            same,
            "CodeAgent extension metadata updated"
        );
    }
    if let Some(scopes) = &scopes {
        // session profile 存在但没有绑定任何旧扩展文件：插件扩展开启时仍要挂载，
        // 否则插件扩展会静默失效。
        let no_legacy_target = entries_by_id
            .iter()
            .all(|(id, _)| scopes.sessions_for(id).is_empty());
        if profile_skips_mount(no_legacy_target) {
            return Ok(None);
        }
    }
    let workspace: Arc<str> = Arc::from(std::env::current_dir()?.to_string_lossy().as_ref());
    let current = runtime
        .context()
        .get::<ActiveSessionService>()
        .ok()
        .and_then(|service| service.call(|service, _| service.current()).ok())
        .flatten();
    let active = current
        .clone()
        .filter(|active| path_contains(Path::new(workspace.as_ref()), &active.cwd));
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
        .set_service_router(Arc::new(CoreSidecarServiceRouter::new(runtime.context())))
        .await;
    // 挂载前创建的会话没有恢复事件：用当前活跃会话补种 cwd，插件扩展据此判断可见性。
    if let Some(active) = &current {
        bridge.record_session_cwd(active.session_id.as_str(), &active.cwd);
    }
    let mut registered = std::collections::HashSet::new();
    let mut registration_failures = 0usize;
    let mut first_error = None;
    for (plugin_id, entry) in entries_by_id {
        let mut request = discovery::load_request(&entry, &workspace, plugin_id.clone());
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
            registration_failures += 1;
            first_error.get_or_insert(error.kind);
        } else {
            registered.insert(plugin_id);
        }
    }
    if let Some(kind) = first_error {
        tracing::warn!(
            target: LOG_TARGET,
            registration_failures,
            "error.type" = sidecar_error_type(kind),
            "CodeAgent extension registration failed"
        );
    }
    if let Err(error) = bridge
        .set_active(active.map(|active| {
            codeagent_compatibility_plugin_host_manager::ActiveSession {
                session_id: active.session_id.to_string(),
                cwd: active.cwd.to_string_lossy().into_owned(),
            }
        }))
        .await
    {
        tracing::warn!(
            target: LOG_TARGET,
            {"error.type" = sidecar_error_type(error.kind)},
            "active session initial sync failed"
        );
    }
    if let Err(error) = bridge
        .set_extension_active(current.map(|active| {
            codeagent_compatibility_plugin_host_manager::ActiveSession {
                session_id: active.session_id.to_string(),
                cwd: active.cwd.to_string_lossy().into_owned(),
            }
        }))
        .await
    {
        tracing::warn!(
            target: LOG_TARGET,
            {"error.type" = sidecar_error_type(error.kind)},
            "plugin extension active session sync failed"
        );
    }
    tracing::info!(target: LOG_TARGET, extensions = registered.len(), "CodeAgent extensions registered for on-demand loading");
    let Some(scope) = state
        .tool_runtime
        .as_ref()
        .map(|handle| handle.authority.root_scope().clone())
    else {
        if missing_tool_runtime_is_fatal() {
            if let Err(error) = bridge.shutdown().await {
                tracing::warn!(
                    target: LOG_TARGET,
                    {"error.type" = sidecar_error_type(error.kind)},
                    "sidecar shutdown failed"
                );
            }
            return Err(io::Error::other(
                "extension sidecar requires the tool runtime to publish plugin extensions",
            ));
        }
        if let Err(error) = bridge.shutdown().await {
            tracing::warn!(
                target: LOG_TARGET,
                {"error.type" = sidecar_error_type(error.kind)},
                "sidecar shutdown failed"
            );
        }
        return Ok(None);
    };
    let result_bridge = bridge.clone();
    let legacy_grants = scopes.map(|grants| {
        Arc::new(move |plugin_id: &str| grants.sessions_for(plugin_id))
            as codeagent_plugin_ecosystem_compatibility::LegacySessionGrants
    });
    let config = ExtensionSidecarConfig {
        bridge: bridge.clone(),
        scope,
        workspace: Arc::clone(&workspace),
        discovery: sources,
        legacy_grants,
    };
    let mounted = runtime
        .mount(PluginId::from(COMPONENT_ID), ExtensionSidecarPlugin, config)
        .await;
    match mounted {
        Ok(state) if state == cordis_rs::FiberState::Active => {}
        Ok(state) => return Err(io::Error::other(format!("{COMPONENT_ID} state: {state:?}"))),
        Err(error) => {
            if let Err(shutdown) = bridge.shutdown().await {
                tracing::warn!(
                    target: LOG_TARGET,
                    {"error.type" = sidecar_error_type(shutdown.kind)},
                    "sidecar stop after mount failure failed"
                );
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
                    tracing::warn!(
                        target: LOG_TARGET,
                        {"error.type" = sidecar_error_type(error.kind)},
                        "required extensions unavailable"
                    );
                    registered.clear();
                }
            }
        }
        registry.publish(registered)?;
    }
    tracing::info!(target: LOG_TARGET, "CodeAgent extension sidecar mounted");
    Ok(Some(result_bridge))
}

/// session profile 不再让挂载提前返回：profile 只约束旧扩展的会话授权，
/// 插件扩展按自己的安装范围与项目目录判断可见性。
fn profile_skips_mount(no_legacy_target: bool) -> bool {
    no_legacy_target && !runtime_entry_available()
}

/// 是否需要挂载 sidecar：存在旧扩展、安全插件或可用的运行时入口时挂载。
fn sidecar_required(
    legacy_extensions: bool,
    security_plugins: bool,
    runtime_available: bool,
) -> bool {
    legacy_extensions || security_plugins || runtime_available
}

/// 缺少 `ToolRuntimeService` 时算错误：sidecar 插件需要它安装 hook。
fn missing_tool_runtime_is_fatal() -> bool {
    true
}

fn path_contains(root: &Path, candidate: &Path) -> bool {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let candidate = std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    candidate == root || candidate.starts_with(&root)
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
    idle_exit_from(std::env::var_os(IDLE_EXIT_ENV).as_deref())
}

fn idle_exit_from(value: Option<&std::ffi::OsStr>) -> Duration {
    if let Some(value) = value {
        if let Some(seconds) = value
            .to_str()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|seconds| IDLE_EXIT_RANGE_SECS.contains(seconds))
        {
            return Duration::from_secs(seconds);
        }
        tracing::warn!(
            target: LOG_TARGET,
            default_secs = DEFAULT_IDLE_EXIT_SECS,
            "error.type" = "invalid_idle_exit",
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
struct ExtensionMetaEntry {
    id: String,
    source: String,
    spec: String,
    target: String,
    requested: Option<String>,
    version: Option<String>,
    modified: Option<u64>,
    first_time: u64,
    last_time: u64,
    time_changed: u64,
    load_count: u64,
    fingerprint: String,
}

fn touch_extension_meta(
    entries_by_id: &[(String, PathBuf)],
    directory: &Path,
) -> Vec<&'static str> {
    if entries_by_id.is_empty() {
        return Vec::new();
    }
    let path = directory.join("extension-meta.json");
    let mut store = read_extension_meta(&path);
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut states = Vec::new();
    for (id, entry) in entries_by_id {
        let target = entry.to_string_lossy().into_owned();
        let modified = std::fs::metadata(entry)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as u64);
        let fingerprint = format!("{target}|{}", modified.unwrap_or_default());
        let previous = store.get(id).cloned();
        let previous = previous
            .as_ref()
            .and_then(|value| serde_json::from_value::<ExtensionMetaEntry>(value.clone()).ok());
        let state = match &previous {
            None => "first",
            Some(previous) if previous.fingerprint == fingerprint => "same",
            Some(_) => "updated",
        };
        let load_count = previous.as_ref().map_or(0, |previous| previous.load_count) + 1;
        let next = ExtensionMetaEntry {
            id: id.clone(),
            source: "file".to_owned(),
            spec: target.clone(),
            target,
            requested: None,
            version: None,
            modified,
            first_time: previous
                .as_ref()
                .map_or(now, |previous| previous.first_time),
            last_time: now,
            time_changed: if state == "updated" {
                now
            } else {
                previous
                    .as_ref()
                    .map_or(now, |previous| previous.time_changed)
            },
            load_count,
            fingerprint,
        };
        store.insert(
            id.clone(),
            serde_json::to_value(&next).unwrap_or(serde_json::Value::Null),
        );
        states.push(state);
    }
    if let Err(error) = std::fs::create_dir_all(directory)
        .and_then(|_| serde_json::to_string_pretty(&store).map_err(io::Error::other))
        .and_then(|content| std::fs::write(&path, content))
    {
        tracing::warn!(
            target: LOG_TARGET,
            {"error.type" = crate::service::io_error_type(&error)},
            "extension metadata write failed"
        );
    }
    states
}

fn read_extension_meta(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default()
}

/// 运行时入口是否存在。插件扩展开启时只有入口存在才挂载 sidecar。
fn runtime_entry_available() -> bool {
    std::env::var_os("CODEAGENT_SIDECAR_RUNTIME")
        .map(PathBuf::from)
        .is_some_and(|path| path.is_file())
        || Path::new(&runtime_entry()).is_file()
}
#[cfg(test)]
#[path = "../../../tests/unit/service/runtime_plugins/extension_sidecar/tests.rs"]
mod tests;
