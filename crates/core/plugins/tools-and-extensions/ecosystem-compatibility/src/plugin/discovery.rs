//! 旧 CodeAgent 扩展脚本的发现：配置声明、npm 安装、目录扫描与登记请求。
//!
//! 发现由启动时的 sidecar 挂载与 `server.reload` 的扩展重载共用；环境变量
//! 覆盖（`CODEAGENT_SIDECAR_EXTENSIONS`、`CODEAGENT_SIDECAR_EXTENSIONS_DIR`）
//! 在两条路径上保持一致。

use crate::{LOG_TARGET, env_access};
use codeagent_compatibility_plugin_host_manager::{
    GrantKind, HookGrant, PluginLoadRequest, SDK_METHODS,
};
use core_contracts::CancellationToken;
use std::{
    io,
    path::{Path, PathBuf},
};
use subprocess_contracts::{
    SubprocessEnvironment, SubprocessExecutor, SubprocessExecutorService, SubprocessOutputMode,
    SubprocessSpec, SubprocessStdin,
};

/// 旧扩展的发现来源：数据目录与用户级配置目录。
///
/// 用户级目录由宿主解析（它依赖配置模块的路径规则）；重载时与挂载时
/// 使用同一份值，避免两处各算一套。
#[derive(Clone)]
pub struct DiscoverySources {
    pub data_dir: PathBuf,
    pub user_dir: Option<PathBuf>,
    /// npm 扩展的安装走子进程服务；宿主没有挂载它时无法安装 npm 扩展。
    pub subprocess: Option<SubprocessExecutorService>,
}

impl std::fmt::Debug for DiscoverySources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscoverySources")
            .field("data_dir", &self.data_dir)
            .field("user_dir", &self.user_dir)
            .field("subprocess", &self.subprocess.is_some())
            .finish()
    }
}

impl DiscoverySources {
    pub fn new(data_dir: impl Into<PathBuf>, user_dir: Option<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            user_dir,
            subprocess: None,
        }
    }

    pub fn with_subprocess(mut self, subprocess: SubprocessExecutorService) -> Self {
        self.subprocess = Some(subprocess);
        self
    }
}

/// 发现全部旧扩展入口，按声明、npm 安装、目录扫描的顺序去重合并。
pub async fn discover_extensions(sources: &DiscoverySources) -> Vec<PathBuf> {
    if let Some(value) = env_access::ENVIRONMENT.var_os("CODEAGENT_SIDECAR_EXTENSIONS") {
        return paths_from_list(value.to_string_lossy().as_ref());
    }
    if let Some(directory) = env_access::ENVIRONMENT.var_os("CODEAGENT_SIDECAR_EXTENSIONS_DIR") {
        return scan_extensions(PathBuf::from(directory)).unwrap_or_default();
    }
    let current = std::env::current_dir().ok();
    let user_dir = sources.user_dir.clone();
    agent_telemetry::event!(Debug, "scanning CodeAgent extension directories");
    tracing::debug!(
        target: LOG_TARGET,
        data_dir = %sources.data_dir.display(),
        user_dir = ?user_dir,
        "scanning CodeAgent extension directories"
    );
    let directories = [
        user_dir.clone().map(|user_dir| user_dir.join("extensions")),
        Some(sources.data_dir.join("extensions")),
        Some(sources.data_dir.join(".cac/extensions")),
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
        Some((
            sources.data_dir.join(".cac/extensions.json"),
            sources.data_dir.join(".cac"),
        )),
        Some((
            sources.data_dir.join("extensions.json"),
            sources.data_dir.to_path_buf(),
        )),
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
        .unwrap_or_else(|| sources.data_dir.to_path_buf())
        .join("extensions/packages");
    let installed =
        install_npm_extensions(sources.subprocess.as_ref(), &npm_entries, &package_root).await;
    let scanned = scan_extension_directories(directories);
    deduplicate_extension_paths([declared, installed, scanned].concat())
}

pub fn configured_extensions(config_paths: Vec<(PathBuf, PathBuf)>) -> Vec<PathBuf> {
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
            agent_telemetry::event!(Warn, "extension config has no extensions array");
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
pub struct NpmExtension {
    pub spec: String,
    pub options: serde_json::Map<String, serde_json::Value>,
}

pub fn npm_extensions(config_paths: Vec<(PathBuf, PathBuf)>) -> Vec<NpmExtension> {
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

pub async fn install_npm_extensions(
    subprocess: Option<&SubprocessExecutorService>,
    entries: &[NpmExtension],
    package_root: &Path,
) -> Vec<PathBuf> {
    let mut installed = Vec::new();
    for entry in entries {
        let Some(subprocess) = subprocess else {
            agent_telemetry::event!(
                Warn,
                "CodeAgent npm extension is skipped because no subprocess service is mounted",
            );
            tracing::warn!(
                target: LOG_TARGET,
                spec = %entry.spec,
                "CodeAgent npm extension is skipped because no subprocess service is mounted"
            );
            continue;
        };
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
                install_npm_extension(subprocess, &install_dir, &entry.spec, &entry.options).await
        {
            agent_telemetry::event!(Warn, "CodeAgent npm extension install failed");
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
            agent_telemetry::event!(Warn, "CodeAgent npm extension has no entrypoint");
            tracing::warn!(
                target: LOG_TARGET,
                "CodeAgent npm extension has no entrypoint"
            );
        }
    }
    installed
}

async fn install_npm_extension(
    subprocess: &SubprocessExecutorService,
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
    let mut args = vec![
        std::ffi::OsString::from("install"),
        std::ffi::OsString::from(&install_spec),
        std::ffi::OsString::from("--ignore-scripts"),
    ];
    if let Some(registry) = options.get("registry").and_then(serde_json::Value::as_str) {
        args.push(std::ffi::OsString::from("--registry"));
        args.push(std::ffi::OsString::from(registry));
    }
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let env = npm_environment();
    let program = subprocess
        .resolve_executable(std::ffi::OsStr::new(npm), &env)
        .await
        .map_err(|error| io::Error::other(format!("npm is unavailable: {error}")))?;
    let handle = subprocess
        .spawn(SubprocessSpec {
            program,
            args,
            cwd: install_dir.to_path_buf(),
            env,
            stdin: SubprocessStdin::Ignore,
            stdout: SubprocessOutputMode::Capture {
                max_bytes: 64 * 1024,
            },
            stderr: SubprocessOutputMode::Capture {
                max_bytes: 64 * 1024,
            },
            merge_output: true,
            termination_grace: std::time::Duration::from_secs(5),
            cancellation: CancellationToken::new(),
            on_output: None,
        })
        .map_err(|error| io::Error::other(format!("npm install {install_spec} failed: {error}")))?;
    let outcome = handle
        .wait()
        .await
        .map_err(|error| io::Error::other(format!("npm install {install_spec} failed: {error}")))?;
    if outcome.exit_code != Some(0) {
        return Err(io::Error::other(format!(
            "npm install {} failed: {}",
            install_spec,
            String::from_utf8_lossy(&outcome.stderr.bytes)
        )));
    }
    Ok(())
}

/// 传给 npm 的进程环境。子进程执行器默认只保留 allowlist 里的变量，代理、
/// 私有 registry 与证书设置要显式声明后逐个透传；未设置的变量不写入。
fn npm_environment() -> SubprocessEnvironment {
    const KEYS: [&str; 13] = [
        "npm_config_registry",
        "npm_config_cache",
        "npm_config_prefix",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "NODE_EXTRA_CA_CERTS",
        "NODE_TLS_REJECT_UNAUTHORIZED",
        "NPM_TOKEN",
        "NODE_AUTH_TOKEN",
    ];
    let mut env = SubprocessEnvironment::new();
    for key in KEYS {
        if let Some(value) = env_access::ENVIRONMENT.var_os(key) {
            env.insert(std::ffi::OsString::from(key), Some(value));
        }
    }
    env
}

pub fn npm_package_name(spec: &str) -> String {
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

pub fn bare_package_name(spec: &str) -> String {
    if let Some(index) = spec.rfind('@')
        && index > 0
        && !spec[..index].ends_with('/')
    {
        return spec[..index].to_owned();
    }
    spec.to_owned()
}

pub fn requested_version(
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

pub fn package_version(package_path: &Path) -> Option<String> {
    let manifest = std::fs::read_to_string(package_path.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&manifest).ok()?;
    value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

pub fn npm_entrypoint(package_path: &Path) -> Option<PathBuf> {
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

pub fn deduplicate_extension_paths(entries: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    entries
        .into_iter()
        .filter(|entry| {
            let identity = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
            seen.insert(identity)
        })
        .collect()
}

pub fn paths_from_list(value: &str) -> Vec<PathBuf> {
    value
        .split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .filter(|entry| entry.exists())
        .collect()
}

pub fn scan_extension_directories(directories: Vec<PathBuf>) -> Vec<PathBuf> {
    directories
        .into_iter()
        .filter_map(scan_extensions)
        .flatten()
        .collect()
}

pub fn scan_extensions(directory: PathBuf) -> Option<Vec<PathBuf>> {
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

/// 旧扩展的 ID 来自文件名；与插件扩展前缀冲突时跳过，避免覆盖插件扩展。
pub fn plugin_ids(entries: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut used = std::collections::HashSet::new();
    entries
        .iter()
        .filter_map(|entry| {
            let base = extension_id(entry);
            if base.starts_with(crate::EXTENSION_PREFIX) {
                agent_telemetry::event!(
                    Warn,
                    "legacy extension is skipped because its id collides with the plugin extension prefix",
                );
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

/// 旧 CodeAgent 的扩展 ID：npm 用 `<包名>@npm`，本地用 `<包名>@local`。
pub fn extension_id(entry: &Path) -> String {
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

/// 旧扩展的装载请求：用户级范围，SDK 授权覆盖全部会话。
pub fn load_request(entry: &Path, workspace: &str, plugin_id: String) -> PluginLoadRequest {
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
