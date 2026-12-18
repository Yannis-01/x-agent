//! 插件扩展脚本：发现、索引、diff 与 sidecar 登记。
//!
//! 每个已启用的插件实例是一个来源，扫描它安装目录下的 `extensions/`。索引以
//! （插件名、规范化版本、市场、范围、项目目录、安装根目录、文件相对路径）为键，
//! 插件 ID 由同一个元组推导，跨进程重启稳定。

use super::activation::UnitActivation;
use codeagent_compatibility_plugin_host_manager::{
    ExtensionPolicy, GrantKind, HookGrant, PluginLoadRequest, SDK_METHODS, SidecarBridge,
    SidecarError,
};
use codeagent_extension_assets::DEFAULT_MAX_FILE_BYTES;
use plugin_management_contracts::{
    PluginExtensionBackend, PluginExtensionFailure, PluginExtensionFuture, PluginExtensionReport,
    PluginExtensionSource, PluginExtensionStage,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// 插件扩展 ID 的前缀。旧扩展的 ID 来自文件名，发现同名前缀时跳过。
pub const EXTENSION_PREFIX: &str = "plugin-extension:";
/// 扩展脚本所在的目录。
const EXTENSION_DIR: &str = "extensions";
/// 递归的最大深度（`extensions/` 之下的目录层数）。
const MAX_DEPTH: usize = 8;
/// 单个插件最多登记的脚本数。
const MAX_SCRIPTS: usize = 256;
/// 插件扩展 SDK 授权的标识。
const SDK_GRANT_ID: &str = "plugin-extension-sdk";

/// 插件扩展开关：默认启用，取值 `0` / `false` / `off` / `no` 时关闭。
pub fn enabled() -> bool {
    !std::env::var_os("CODEAGENT_PLUGIN_EXTENSIONS").is_some_and(|value| {
        matches!(
            value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// 失败原因：优先用协议里的说明，没有时退回错误种类。
fn error_reason(error: &SidecarError) -> String {
    error
        .detail
        .clone()
        .unwrap_or_else(|| format!("{:?}", error.kind))
}

/// 一个插件扩展在索引里的键。
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct ExtensionKey {
    plugin_name: String,
    version: String,
    marketplace: String,
    scope: &'static str,
    project: Option<PathBuf>,
    root: PathBuf,
    file: String,
}

impl ExtensionKey {
    fn new(source: &PluginExtensionSource, file: &str) -> Self {
        Self {
            plugin_name: source.plugin.clone(),
            version: normalize_version(&source.version),
            marketplace: source.marketplace.clone(),
            scope: source.scope.as_str(),
            project: source.project.as_deref().map(normalize),
            root: normalize(&source.root),
            file: file.to_owned(),
        }
    }

    /// 插件 ID：`plugin-extension:<name>@<marketplace>:<version>:<scope>:<install-hash>:<file>`。
    fn plugin_id(&self) -> String {
        format!(
            "{EXTENSION_PREFIX}{}@{}:{}:{}:{}:{}",
            self.plugin_name,
            self.marketplace,
            self.version,
            self.scope,
            install_hash(&self.root, self.project.as_deref()),
            self.file
        )
    }

    /// 这个条目是否属于 `source` 这份安装。
    fn belongs_to(&self, source: &PluginExtensionSource) -> bool {
        self.plugin_name == source.plugin
            && self.version == normalize_version(&source.version)
            && self.marketplace == source.marketplace
            && self.scope == source.scope.as_str()
            && self.project == source.project.as_deref().map(normalize)
            && self.root == normalize(&source.root)
    }
}

/// 规范化版本：`1.0` 与 `1` 都写成 `1.0.0`，非法版本回退 `0.0.0`。
fn normalize_version(version: &str) -> String {
    let parts: Vec<&str> = version.trim().split('.').collect();
    if !parts.is_empty()
        && parts.len() <= 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return format!(
            "{}.{}.{}",
            parts.first().copied().unwrap_or("0"),
            parts.get(1).copied().unwrap_or("0"),
            parts.get(2).copied().unwrap_or("0")
        );
    }
    "0.0.0".to_owned()
}

/// 安装根目录与项目目录的 SHA-256 摘要，取前 32 位十六进制。
fn install_hash(root: &Path, project: Option<&Path>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(root.to_string_lossy().as_bytes());
    hasher.update(b"\0");
    if let Some(project) = project {
        hasher.update(project.to_string_lossy().as_bytes());
    }
    let digest = hasher.finalize();
    let mut hash = String::with_capacity(32);
    for byte in &digest[..16] {
        hash.push_str(&format!("{byte:02x}"));
    }
    hash
}

/// 规范化绝对路径：解析符号链接并去掉 Windows 的 verbatim 前缀。
fn normalize(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => resolved,
    }
}

/// 索引条目的状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EntryState {
    /// 等待注册或装载成功。
    PendingRegister,
    /// 已登记并装载。
    Registered,
    /// 等待卸载成功。
    PendingRemove,
}

/// 索引里的一个条目。
#[derive(Clone, Debug)]
struct Entry {
    plugin_id: String,
    state: EntryState,
}

/// 一次扫描得到的脚本。
struct Script {
    file: String,
    entry: PathBuf,
}

/// 一次扫描的结果。
#[derive(Default)]
struct Discovered {
    scripts: Vec<Script>,
    skipped: u64,
    failures: Vec<PluginExtensionFailure>,
    /// 扫描本身失败；调用方必须保留这个来源的现有条目。
    scan_failed: bool,
}

/// 插件扩展的后端：维护索引，把 diff 应用到桥接层。
pub(crate) struct ExtensionRegistry {
    bridge: SidecarBridge,
    activation: Option<Arc<UnitActivation>>,
    entries: tokio::sync::Mutex<HashMap<ExtensionKey, Entry>>,
}

impl ExtensionRegistry {
    pub(crate) fn new(bridge: SidecarBridge, activation: Option<Arc<UnitActivation>>) -> Self {
        Self {
            bridge,
            activation,
            entries: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    /// 注册或注销后刷新进程级工具登记。
    async fn refresh_tools(&self) {
        if let Some(activation) = &self.activation {
            activation.refresh_tools().await;
        }
    }
}

impl PluginExtensionBackend for ExtensionRegistry {
    fn reconcile<'a>(
        &'a self,
        sources: &'a [PluginExtensionSource],
    ) -> PluginExtensionFuture<'a, PluginExtensionReport> {
        Box::pin(async move { self.reconcile_index(sources).await })
    }
}

impl ExtensionRegistry {
    /// 让索引与 `sources` 一致：先清理不再需要的条目，再登记新条目，重试处于
    /// pending 状态的条目。单个扩展的失败只进入报告。
    async fn reconcile_index(&self, sources: &[PluginExtensionSource]) -> PluginExtensionReport {
        let mut report = PluginExtensionReport::default();
        let mut wanted: Vec<(ExtensionKey, (PluginExtensionSource, PathBuf))> = Vec::new();
        let mut wanted_keys = std::collections::HashSet::new();
        for source in sources {
            let discovered = discover(source);
            report.skipped = report.skipped.saturating_add(discovered.skipped);
            report.failures.extend(discovered.failures);
            if discovered.scan_failed {
                // 扫描本身失败（瞬时 IO 错误、根目录是符号链接）：保留这个来源的现有
                // 条目，下一次 reconcile 再试，避免把整份安装误判为 stale。
                for key in self.entries.lock().await.keys() {
                    if key.belongs_to(source) {
                        wanted_keys.insert(key.clone());
                    }
                }
                continue;
            }
            for script in discovered.scripts {
                let key = ExtensionKey::new(source, &script.file);
                if wanted_keys.insert(key.clone()) {
                    wanted.push((key, (source.clone(), script.entry)));
                }
            }
        }
        // 按索引键排序，登记与装载顺序跨进程重启稳定。
        wanted.sort_by(|left, right| left.0.cmp(&right.0));

        let mut entries = self.entries.lock().await;
        let ready = self.unit_ready().await;
        let loaded: std::collections::HashSet<String> = if ready {
            self.bridge.snapshot().await.plugins.into_iter().collect()
        } else {
            std::collections::HashSet::new()
        };
        let stale: Vec<ExtensionKey> = entries
            .keys()
            .filter(|key| !wanted_keys.contains(*key))
            .cloned()
            .collect();
        let mut stale = stale;
        stale.sort();
        let mut tools_changed = false;
        for key in stale {
            let Some(entry) = entries.get(&key).cloned() else {
                continue;
            };
            match self
                .bridge
                .unregister_plugin_extension(&entry.plugin_id)
                .await
            {
                Ok(()) => {
                    // 只有已登记过的条目才算清理；待注册条目被删除时不虚增 removed。
                    let registered = !matches!(entry.state, EntryState::PendingRegister);
                    entries.remove(&key);
                    if registered {
                        report.removed = report.removed.saturating_add(1);
                        tools_changed = true;
                    }
                }
                Err(error) => {
                    if let Some(entry) = entries.get_mut(&key) {
                        entry.state = EntryState::PendingRemove;
                    }
                    report.failures.push(failure(
                        &key,
                        PluginExtensionStage::Unload,
                        &error_reason(&error),
                    ));
                }
            }
        }

        for (key, (source, entry_path)) in wanted {
            let plugin_id = key.plugin_id();
            let request = load_request(&key, &source, &entry_path);
            match entries.get(&key).map(|entry| entry.state) {
                Some(EntryState::Registered) => {
                    // 单元已就绪但插件不在 registry：冷启动阶段装载失败，回到待注册
                    // 并在下一次 reconcile 重试，失败进入报告。
                    if ready && !loaded.contains(&plugin_id) {
                        match self.bridge.load_plugin(request).await {
                            Ok(_) => tools_changed = true,
                            Err(error) => {
                                if let Some(entry) = entries.get_mut(&key) {
                                    entry.state = EntryState::PendingRegister;
                                }
                                report.failures.push(failure(
                                    &key,
                                    PluginExtensionStage::Load,
                                    &error_reason(&error),
                                ));
                            }
                        }
                    }
                }
                Some(EntryState::PendingRemove) => {
                    // 来源重新启用：取消移除。已装载的只回到 Registered，未装载的才
                    // 重发 plugin/load，避免模块顶层重复执行。
                    if ready && !loaded.contains(&plugin_id) {
                        if let Some(entry) = entries.get_mut(&key) {
                            entry.state = EntryState::PendingRegister;
                        }
                        if let Err(error) = self.bridge.load_plugin(request).await {
                            report.failures.push(failure(
                                &key,
                                PluginExtensionStage::Load,
                                &error_reason(&error),
                            ));
                            continue;
                        }
                    }
                    if let Some(entry) = entries.get_mut(&key) {
                        entry.state = EntryState::Registered;
                    }
                    tools_changed = true;
                }
                _ => {
                    match self
                        .bridge
                        .register_plugin_extension(
                            request,
                            ExtensionPolicy {
                                project: key.project.clone(),
                                root: key.root.clone(),
                            },
                        )
                        .await
                    {
                        Ok(()) => {
                            entries.insert(
                                key.clone(),
                                Entry {
                                    plugin_id,
                                    state: EntryState::Registered,
                                },
                            );
                            report.registered = report.registered.saturating_add(1);
                            tools_changed = true;
                        }
                        Err(error) => {
                            let stage = if ready {
                                PluginExtensionStage::Load
                            } else {
                                PluginExtensionStage::Register
                            };
                            entries.insert(
                                key.clone(),
                                Entry {
                                    plugin_id,
                                    state: EntryState::PendingRegister,
                                },
                            );
                            report
                                .failures
                                .push(failure(&key, stage, &error_reason(&error)));
                        }
                    }
                }
            }
        }
        // 一次 reconcile 结束后统一刷新一次工具目录，避免逐条重装。重试装载成功、
        // 卸载成功与重新启用取消移除都会改变工具集合。
        if tools_changed {
            self.refresh_tools().await;
        }
        report
    }

    async fn unit_ready(&self) -> bool {
        matches!(
            self.bridge.snapshot().await.state,
            codeagent_compatibility_plugin_host_manager::SidecarState::Ready
        )
    }
}

/// 扫描一个插件的 `extensions/` 目录。
fn discover(source: &PluginExtensionSource) -> Discovered {
    let mut discovered = Discovered::default();
    let root = normalize(&source.root);
    let directory = root.join(EXTENSION_DIR);
    // `extensions` 自身是符号链接时不跟随：扫描根必须在插件安装目录内。
    let metadata = match directory.symlink_metadata() {
        Ok(metadata) => metadata,
        // 没有 `extensions/` 目录是正常情况：不注册、不报告失败。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return discovered,
        Err(_) => {
            discovered.failures.push(failure(
                &ExtensionKey::new(source, ""),
                PluginExtensionStage::Scan,
                "extensions directory cannot be inspected",
            ));
            discovered.scan_failed = true;
            return discovered;
        }
    };
    if metadata.file_type().is_symlink() {
        discovered.failures.push(failure(
            &ExtensionKey::new(source, ""),
            PluginExtensionStage::Scan,
            "extensions directory is a symbolic link",
        ));
        discovered.scan_failed = true;
        return discovered;
    }
    if !metadata.is_dir() {
        return discovered;
    }
    let mut files = Vec::new();
    let mut skipped = 0_u64;
    if !collect_scripts(&directory, &root, 0, &mut files, &mut skipped) {
        discovered.failures.push(failure(
            &ExtensionKey::new(source, ""),
            PluginExtensionStage::Scan,
            "extensions directory cannot be read",
        ));
        discovered.scan_failed = true;
        return discovered;
    }
    discovered.skipped = discovered.skipped.saturating_add(skipped);
    files.sort();
    for file in files {
        if discovered.scripts.len() >= MAX_SCRIPTS {
            discovered.skipped = discovered.skipped.saturating_add(1);
            continue;
        }
        let entry = match validate_entry(&root, &file) {
            Ok(entry) => entry,
            Err(reason) => {
                discovered.failures.push(failure(
                    &ExtensionKey::new(source, &file),
                    PluginExtensionStage::Scan,
                    &reason,
                ));
                continue;
            }
        };
        discovered.scripts.push(Script { file, entry });
    }
    discovered
}

/// 递归收集脚本路径（相对安装根目录，`/` 分隔）。跳过隐藏目录、依赖目录、目录
/// 符号链接与超过深度限制的目录。
fn collect_scripts(
    directory: &Path,
    root: &Path,
    depth: usize,
    out: &mut Vec<String>,
    skipped: &mut u64,
) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return false;
    };
    let mut children: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    children.sort();
    for child in children {
        let Ok(metadata) = child.symlink_metadata() else {
            continue;
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            // 目录符号链接不跟随；文件符号链接在 validate_entry 里校验目标。
            if !child.is_file() {
                continue;
            }
        } else if file_type.is_dir() {
            let Some(name) = child.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') || name == "node_modules" || name == ".git" {
                continue;
            }
            if depth + 1 > MAX_DEPTH {
                // 超过深度限制的目录里的脚本都计入 skipped。
                count_scripts(&child, skipped);
                continue;
            }
            if !collect_scripts(&child, root, depth + 1, out, skipped) {
                return false;
            }
            continue;
        } else if !file_type.is_file() {
            continue;
        }
        if !is_script(&child) {
            continue;
        }
        match relative_file(root, &child) {
            Some(file) => out.push(file),
            None => continue,
        }
    }
    true
}

/// 统计一个目录里被深度限制挡下的脚本数。
fn count_scripts(directory: &Path, count: &mut u64) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = path.symlink_metadata() else {
            continue;
        };
        if metadata.file_type().is_dir() {
            count_scripts(&path, count);
        } else if metadata.file_type().is_file() && is_script(&path) {
            *count = count.saturating_add(1);
        }
    }
}

fn is_script(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        matches!(
            extension.to_string_lossy().as_ref(),
            "ts" | "js" | "mjs" | "cjs"
        )
    })
}

/// 相对安装根目录的 `/` 分隔路径。
fn relative_file(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut text = String::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                if !text.is_empty() {
                    text.push('/');
                }
                text.push_str(&part.to_string_lossy());
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!text.is_empty()).then_some(text)
}

/// 校验入口：解析符号链接后必须位于插件根目录内，并且是一个普通文件；文件超过
/// 大小上限时跳过。
fn validate_entry(root: &Path, file: &str) -> Result<PathBuf, String> {
    let candidate = root.join(file);
    // 入口必须真实存在：解析后的目标才是包含检查的对象，字面路径里的 `..` 不算数。
    let resolved = std::fs::canonicalize(&candidate)
        .map_err(|_| "extension entry cannot be resolved".to_owned())?;
    let resolved = normalize(&resolved);
    if resolved != root && !resolved.starts_with(root) {
        return Err("extension entry escapes the plugin root".to_owned());
    }
    let metadata = std::fs::metadata(&resolved).map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("extension entry is not a regular file".to_owned());
    }
    if metadata.len() > DEFAULT_MAX_FILE_BYTES as u64 {
        return Err("extension entry exceeds the maximum file size".to_owned());
    }
    Ok(resolved)
}

/// 插件扩展的装载请求。
fn load_request(
    key: &ExtensionKey,
    source: &PluginExtensionSource,
    entry: &Path,
) -> PluginLoadRequest {
    let root = key.root.to_string_lossy().into_owned();
    let mut plugin = serde_json::Map::new();
    plugin.insert("name".to_owned(), source.plugin.clone().into());
    plugin.insert("version".to_owned(), source.version.clone().into());
    plugin.insert("marketplace".to_owned(), source.marketplace.clone().into());
    plugin.insert("scope".to_owned(), source.scope.as_str().into());
    plugin.insert("root".to_owned(), root.clone().into());
    if let Some(project) = &key.project {
        plugin.insert(
            "project".to_owned(),
            project.to_string_lossy().into_owned().into(),
        );
    }
    let mut init = serde_json::Map::new();
    init.insert("plugin".to_owned(), serde_json::Value::Object(plugin));
    PluginLoadRequest {
        plugin_id: key.plugin_id(),
        ecosystem: "codeagent".to_owned(),
        entry: entry.to_string_lossy().into_owned(),
        directory: root.clone(),
        worktree: root,
        scope: source.scope.as_str().to_owned(),
        source_digest: None,
        init,
        grants: vec![HookGrant {
            grant_id: SDK_GRANT_ID.to_owned(),
            kind: GrantKind::Sdk,
            session_ids: vec!["*".to_owned()],
            capabilities: SDK_METHODS
                .iter()
                .map(|method| (*method).to_owned())
                .collect(),
        }],
    }
}

fn failure(
    key: &ExtensionKey,
    stage: PluginExtensionStage,
    reason: &str,
) -> PluginExtensionFailure {
    PluginExtensionFailure {
        plugin_id: key.plugin_id(),
        plugin: key.plugin_name.clone(),
        version: key.version.clone(),
        marketplace: key.marketplace.clone(),
        scope: key.scope.to_owned(),
        file: key.file.clone(),
        stage,
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin_extensions.rs"]
mod tests;
