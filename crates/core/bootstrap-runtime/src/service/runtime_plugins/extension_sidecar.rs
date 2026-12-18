//! Bridge CodeAgent extension scripts into the native runtime.

use crate::service::runtime_plugins::extension_sidecar_sdk::CoreSidecarServiceRouter;
use codeagent_compatibility_plugin_host_manager::{
    DEFAULT_IDLE_EXIT_SECS, GrantKind, HookGrant, IDLE_EXIT_RANGE_SECS, PluginLoadRequest,
    SDK_METHODS, SidecarBridge, SidecarPolicy, UnitProcessTransport,
};
use codeagent_plugin_ecosystem_compatibility::{
    COMPONENT_ID, EXTENSION_PREFIX, ExtensionSidecarConfig, ExtensionSidecarPlugin, LOG_TARGET,
    plugin_extensions_enabled,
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
    let entries = discover_extensions(data_dir).await;
    let security_plugin_ids: std::collections::HashSet<_> =
        std::env::var("CODEAGENT_SECURITY_PLUGIN_IDS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
    let plugin_extensions = plugin_extensions_enabled();
    let runtime_available = runtime_entry_available();
    if !sidecar_required(
        plugin_extensions,
        !entries.is_empty(),
        !security_plugin_ids.is_empty(),
        runtime_available,
    ) {
        tracing::info!(
            target: LOG_TARGET,
            data_dir = %data_dir.display(),
            "no CodeAgent extension scripts and no plugin extension runtime; sidecar disabled"
        );
        return Ok(None);
    }
    let scopes = requirements
        .and_then(|registry| registry.session_extensions())
        .cloned();
    let entries_by_id = plugin_ids(&entries);
    let meta_dir =
        codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths::from_env()
            .ok()
            .map(|paths| paths.user_dir)
            .unwrap_or_else(|| data_dir.to_path_buf())
            .join("extensions");
    let states = touch_extension_meta(&entries_by_id, &meta_dir);
    let first = states.iter().filter(|state| **state == "first").count();
    let updated = states.iter().filter(|state| **state == "updated").count();
    let same = states.iter().filter(|state| **state == "same").count();
    if !states.is_empty() {
        tracing::info!(
            target = LOG_TARGET,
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
        if profile_skips_mount(no_legacy_target, plugin_extensions) {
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
    if let Err(error) = bridge
        .set_active(active.map(|active| {
            codeagent_compatibility_plugin_host_manager::ActiveSession {
                session_id: active.session_id.to_string(),
                cwd: active.cwd.to_string_lossy().into_owned(),
            }
        }))
        .await
    {
        tracing::warn!(target: LOG_TARGET, error = ?error, "active session initial sync failed");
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
        tracing::warn!(target: LOG_TARGET, error = ?error, "plugin extension active session sync failed");
    }
    tracing::info!(target: LOG_TARGET, extensions = registered.len(), "CodeAgent extensions registered for on-demand loading");
    let Some(scope) = state
        .tool_runtime
        .as_ref()
        .map(|handle| handle.authority.root_scope().clone())
    else {
        if missing_tool_runtime_is_fatal(plugin_extensions) {
            if let Err(error) = bridge.shutdown().await {
                tracing::warn!(target: LOG_TARGET, error = ?error, "sidecar shutdown failed");
            }
            return Err(io::Error::other(
                "extension sidecar requires the tool runtime to publish plugin extensions",
            ));
        }
        if let Err(error) = bridge.shutdown().await {
            tracing::warn!(target: LOG_TARGET, error = ?error, "sidecar shutdown failed");
        }
        return Ok(None);
    };
    let result_bridge = bridge.clone();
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
    Ok(Some(result_bridge))
}

/// session profile 是否让挂载直接返回。插件扩展开启时不能提前返回：profile 只约束
/// 旧扩展的会话授权，插件扩展按自己的安装范围与项目目录判断可见性。
fn profile_skips_mount(no_legacy_target: bool, plugin_extensions: bool) -> bool {
    no_legacy_target && !plugin_extensions
}

/// 是否需要挂载 sidecar：插件扩展开启时只要有运行时入口就挂载；关闭时沿用旧规则，
/// 只有存在旧扩展或安全插件时才挂载。
fn sidecar_required(
    plugin_extensions: bool,
    legacy_extensions: bool,
    security_plugins: bool,
    runtime_available: bool,
) -> bool {
    if !plugin_extensions {
        return legacy_extensions || security_plugins;
    }
    legacy_extensions || security_plugins || runtime_available
}

/// 缺少 `ToolRuntimeService` 时是否算错误：插件扩展需要它安装 hook，旧扩展保持
/// 原有行为。
fn missing_tool_runtime_is_fatal(plugin_extensions: bool) -> bool {
    plugin_extensions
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

async fn discover_extensions(data_dir: &Path) -> Vec<PathBuf> {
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
        user_dir.clone().map(|user_dir| user_dir.join("extensions")),
        Some(data_dir.join("extensions")),
        Some(data_dir.join(".cac/extensions")),
        current
            .clone()
            .map(|current| current.join(".cac/extensions")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let config_paths = [
        user_dir
            .clone()
            .map(|dir| (dir.join("extensions.json"), dir)),
        Some((data_dir.join(".cac/extensions.json"), data_dir.join(".cac"))),
        Some((data_dir.join("extensions.json"), data_dir.to_path_buf())),
        current
            .clone()
            .map(|dir| (dir.join(".cac/extensions.json"), dir.join(".cac"))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let declared = configured_extensions(config_paths.clone());
    let npm_entries = npm_extensions(config_paths);
    let package_root = user_dir
        .clone()
        .unwrap_or_else(|| data_dir.to_path_buf())
        .join("extensions/packages");
    let installed = install_npm_extensions(&npm_entries, &package_root).await;
    let scanned = scan_extension_directories(directories);
    deduplicate_extension_paths([declared, installed, scanned].concat())
}

fn configured_extensions(config_paths: Vec<(PathBuf, PathBuf)>) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    for (config_path, base_dir) in config_paths {
        let Ok(value) = std::fs::read_to_string(&config_path).and_then(|content| {
            serde_json::from_str::<serde_json::Value>(&content)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        }) else {
            continue;
        };
        let Some(list) = value
            .get("extensions")
            .and_then(serde_json::Value::as_array)
        else {
            tracing::warn!(
                target = LOG_TARGET,
                config = %config_path.display(),
                "extension config has no extensions array"
            );
            continue;
        };
        for entry in list {
            if let Some(path) = local_extension_path(entry, &base_dir)
                && path.is_file()
            {
                entries.push(path);
            }
        }
    }
    entries
}

fn local_extension_path(entry: &serde_json::Value, base_dir: &Path) -> Option<PathBuf> {
    let spec = match entry {
        serde_json::Value::String(spec) => Some(spec.as_str()),
        serde_json::Value::Array(items) => items.first().and_then(serde_json::Value::as_str),
        serde_json::Value::Object(map) => map.get("path").and_then(serde_json::Value::as_str),
        _ => None,
    }?;
    let path = PathBuf::from(spec);
    if path.is_absolute() {
        return Some(path);
    }
    let script = path.extension().is_some_and(|extension| {
        matches!(
            extension.to_string_lossy().as_ref(),
            "ts" | "mjs" | "js" | "cjs"
        )
    });
    (spec.starts_with("./") || spec.starts_with("../") || script).then(|| base_dir.join(path))
}

#[derive(Debug)]
struct NpmExtension {
    spec: String,
    options: serde_json::Map<String, serde_json::Value>,
}

fn npm_extensions(config_paths: Vec<(PathBuf, PathBuf)>) -> Vec<NpmExtension> {
    let mut entries = Vec::new();
    for (config_path, _) in config_paths {
        let Ok(value) = std::fs::read_to_string(&config_path).and_then(|content| {
            serde_json::from_str::<serde_json::Value>(&content)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        }) else {
            continue;
        };
        let Some(list) = value
            .get("extensions")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for entry in list {
            let Some((spec, options)) = npm_extension(entry) else {
                continue;
            };
            entries.push(NpmExtension { spec, options });
        }
    }
    entries
}

fn npm_extension(
    entry: &serde_json::Value,
) -> Option<(String, serde_json::Map<String, serde_json::Value>)> {
    let result = match entry {
        serde_json::Value::String(spec) => (spec.clone(), serde_json::Map::new()),
        serde_json::Value::Array(items) => {
            let spec = items.first()?.as_str()?.to_owned();
            let options = items
                .get(1)
                .and_then(|value| value.as_object())
                .cloned()
                .unwrap_or_default();
            (spec, options)
        }
        serde_json::Value::Object(map) => {
            let spec = map.get("path")?.as_str()?.to_owned();
            let options = map
                .get("options")
                .and_then(|value| value.as_object())
                .cloned()
                .unwrap_or_default();
            (spec, options)
        }
        _ => return None,
    };
    local_extension_path(entry, Path::new("."))
        .is_none()
        .then_some(result)
}

async fn install_npm_extensions(entries: &[NpmExtension], package_root: &Path) -> Vec<PathBuf> {
    let mut installed = Vec::new();
    for entry in entries {
        let install_name = npm_package_name(&entry.spec);
        let bare_name = bare_package_name(&entry.spec);
        let install_dir = package_root.join(&install_name);
        let package_path = install_dir.join("node_modules").join(&bare_name);
        let requested = requested_version(&entry.spec, &entry.options);
        let cached_version = package_version(&package_path);
        let usable = cached_version.is_some_and(|cached| {
            requested
                .as_deref()
                .is_none_or(|requested| requested == "latest" || requested == cached)
        });
        if !usable
            && let Err(error) =
                install_npm_extension(&install_dir, &entry.spec, &entry.options).await
        {
            tracing::warn!(
                target = LOG_TARGET,
                error = %error,
                "CodeAgent npm extension install failed"
            );
            continue;
        }
        if let Some(entrypoint) = npm_entrypoint(&package_path) {
            installed.push(entrypoint);
        } else {
            tracing::warn!(
                target = LOG_TARGET,
                "CodeAgent npm extension has no entrypoint"
            );
        }
    }
    installed
}

async fn install_npm_extension(
    install_dir: &Path,
    spec: &str,
    options: &serde_json::Map<String, serde_json::Value>,
) -> io::Result<()> {
    std::fs::create_dir_all(install_dir)?;
    let manifest = install_dir.join("package.json");
    if !manifest.is_file() {
        std::fs::write(
            &manifest,
            serde_json::json!({
                "name": "codeagent-extension-isolated",
                "private": true
            })
            .to_string(),
        )?;
    }
    let requested = requested_version(spec, options);
    let package_name = bare_package_name(spec);
    let install_spec = requested
        .as_deref()
        .map(|version| format!("{package_name}@{version}"))
        .unwrap_or_else(|| spec.to_owned());
    let mut command = if cfg!(windows) {
        tokio::process::Command::new("npm.cmd")
    } else {
        tokio::process::Command::new("npm")
    };
    command
        .arg("install")
        .arg(&install_spec)
        .arg("--ignore-scripts")
        .current_dir(install_dir);
    if let Some(registry) = options.get("registry").and_then(serde_json::Value::as_str) {
        command.arg("--registry").arg(registry);
    }
    let output = command.output().await?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "npm install {} failed: {}",
            install_spec,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}

fn npm_package_name(spec: &str) -> String {
    spec.replace(['/', ':', '@'], "_")
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn bare_package_name(spec: &str) -> String {
    if let Some(index) = spec.rfind('@')
        && index > 0
        && !spec[..index].ends_with('/')
    {
        return spec[..index].to_owned();
    }
    spec.to_owned()
}

fn requested_version(
    spec: &str,
    options: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    if let Some(version) = options.get("version").and_then(serde_json::Value::as_str) {
        return Some(version.to_owned());
    }
    if let Some(index) = spec.rfind('@')
        && index > 0
        && !spec[..index].ends_with('/')
    {
        return Some(spec[index + 1..].to_owned());
    }
    None
}

fn package_version(package_path: &Path) -> Option<String> {
    let manifest = std::fs::read_to_string(package_path.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&manifest).ok()?;
    value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

fn npm_entrypoint(package_path: &Path) -> Option<PathBuf> {
    let manifest = std::fs::read_to_string(package_path.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&manifest).ok()?;
    for field in ["main", "module"] {
        if let Some(relative) = value.get(field).and_then(serde_json::Value::as_str) {
            let candidate = package_path.join(relative);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    // 现代包可能只有 exports 没有 main；按 Node 的条件导出顺序取第一个可用入口。
    if let Some(exports) = value.get("exports") {
        let targets: Vec<&serde_json::Value> = match exports {
            serde_json::Value::String(_) => vec![exports],
            serde_json::Value::Object(map) => {
                let mut targets = Vec::new();
                if let Some(dot) = map.get(".") {
                    targets.push(dot);
                }
                for key in ["import", "node", "default", "require"] {
                    if let Some(target) = map.get(key) {
                        targets.push(target);
                    }
                }
                targets
            }
            _ => Vec::new(),
        };
        for target in targets {
            if let Some(entry) = package_target(package_path, target) {
                return Some(entry);
            }
        }
    }
    for name in ["index.ts", "index.js", "index.mjs", "index.cjs"] {
        let candidate = package_path.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn package_target(package_path: &Path, target: &serde_json::Value) -> Option<PathBuf> {
    match target {
        serde_json::Value::String(relative) => {
            let relative = relative.strip_prefix("./").unwrap_or(relative);
            if relative.starts_with("../") || relative.is_empty() {
                return None;
            }
            let candidate = package_path.join(relative);
            candidate.is_file().then_some(candidate)
        }
        serde_json::Value::Object(map) => {
            for key in ["import", "node", "default", "require"] {
                if let Some(entry) = map
                    .get(key)
                    .and_then(|value| package_target(package_path, value))
                {
                    return Some(entry);
                }
            }
            None
        }
        _ => None,
    }
}

fn deduplicate_extension_paths(entries: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    entries
        .into_iter()
        .filter(|entry| {
            let identity = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
            seen.insert(identity)
        })
        .collect()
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
        tracing::warn!(target = LOG_TARGET, error = %error, "extension metadata write failed");
    }
    states
}

fn read_extension_meta(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default()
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
        .filter_map(|entry| {
            let base = extension_id(entry);
            // 旧扩展的 ID 来自文件名；与插件扩展前缀冲突时跳过，避免覆盖插件扩展。
            if base.starts_with(EXTENSION_PREFIX) {
                tracing::warn!(
                    target: LOG_TARGET,
                    entry = %entry.display(),
                    "legacy extension is skipped because its id collides with the plugin extension prefix"
                );
                return None;
            }
            let mut plugin_id = base.clone();
            let mut sequence = 2_u32;
            while !used.insert(plugin_id.clone()) {
                plugin_id = format!("{base}-{sequence}");
                sequence = sequence.saturating_add(1);
            }
            Some((plugin_id, entry.clone()))
        })
        .collect()
}

/// 运行时入口是否存在。插件扩展开启时只有入口存在才挂载 sidecar。
fn runtime_entry_available() -> bool {
    std::env::var_os("CODEAGENT_SIDECAR_RUNTIME")
        .map(PathBuf::from)
        .is_some_and(|path| path.is_file())
        || Path::new(&runtime_entry()).is_file()
}

/// 旧 CodeAgent 的扩展 ID：npm 用 `<包名>@npm`，本地用 `<包名>@local`。
fn extension_id(entry: &Path) -> String {
    if let Some(name) = npm_package_name_from_path(entry) {
        return format!("{}@npm", unscoped_package_name(&name));
    }
    if let Some(name) = entry.parent().and_then(package_name_in) {
        return format!("{}@local", unscoped_package_name(&name));
    }
    let stem = entry
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "extension".to_owned());
    // index/main 等通用文件名用所在目录名，避免多个扩展都叫 index。
    if matches!(stem.as_str(), "index" | "main" | "mod" | "src")
        && let Some(parent) = entry.parent().and_then(Path::file_name)
    {
        return format!("{}@local", parent.to_string_lossy());
    }
    format!("{stem}@local")
}

fn npm_package_name_from_path(entry: &Path) -> Option<String> {
    let components: Vec<_> = entry.components().collect();
    let index = components
        .iter()
        .position(|component| component.as_os_str() == "node_modules")?;
    let name = components
        .get(index + 1)?
        .as_os_str()
        .to_string_lossy()
        .into_owned();
    if name.starts_with('@') {
        let scope = components
            .get(index + 2)?
            .as_os_str()
            .to_string_lossy()
            .into_owned();
        return Some(format!("{name}/{scope}"));
    }
    Some(name)
}

fn package_name_in(directory: &Path) -> Option<String> {
    let manifest = std::fs::read_to_string(directory.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&manifest).ok()?;
    value
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

fn unscoped_package_name(name: &str) -> String {
    name.strip_prefix('@')
        .and_then(|rest| rest.split_once('/'))
        .map(|(_, name)| name.to_owned())
        .unwrap_or_else(|| name.to_owned())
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
