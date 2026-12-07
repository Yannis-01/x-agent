//! MCP 配置的存取。
//!
//! 用户级和本地级的条目保存在设置文件里，由配置插件负责读取、校验和原子写入；
//! 项目级的条目保存在工作目录的 `.mcp.json`；运行时登记的条目只在内存里。
//! 决策使用的启停列表和策略列表与服务器条目来自同一份设置。

use crate::config::SourceServers;
use crate::decision::Policy;
use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, FieldSpec, LayerHash, LayerStatus, Registration, SettingsEdit,
    SettingsError, SettingsValue, WorkspaceBinding, WritableSource, WriteFields,
};
use mcp_contracts::{McpError, McpFuture, McpScope};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// 区分同一进程内并发写入的临时文件。
static TEMPORARY_FILES: AtomicU64 = AtomicU64::new(1);

/// MCP 的字段在配置注册表里的所有者。
pub(crate) const SETTINGS_OWNER: &str = "mcp";
/// 设置文件里服务器条目所在的键。
const SERVERS_KEY: &str = "mcpServers";

/// 登记在内存里的服务器，不写配置文件。
#[derive(Clone, Debug)]
pub(crate) struct DynamicEntry {
    /// 原始配置对象。
    pub raw: Value,
}

/// 一次读取得到的全部配置。
#[derive(Clone, Debug)]
pub(crate) struct LoadedConfig {
    /// 各个来源，从低优先级到高优先级排列。
    pub sources: Vec<SourceServers>,
    /// 启停与策略列表。
    pub policy: Policy,
}

/// 可以增删服务器的三个位置。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WritableScope {
    /// 用户级设置。
    User,
    /// 本地设置。
    Local,
    /// 项目根目录的 `.mcp.json`。
    Project,
}

impl TryFrom<McpScope> for WritableScope {
    type Error = McpError;

    fn try_from(scope: McpScope) -> Result<Self, Self::Error> {
        match scope {
            McpScope::User => Ok(Self::User),
            McpScope::Local => Ok(Self::Local),
            McpScope::Project => Ok(Self::Project),
            other => Err(McpError::Unsupported(format!(
                "scope \"{}\" cannot be written; use \"user\", \"local\" or \"project\"",
                other.as_str()
            ))),
        }
    }
}

/// 可以整体改写的启停列表。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ListKey {
    /// 默认停用的服务器。
    Disabled,
    /// 显式启用的服务器，用于配置里声明 `enabled: false` 的条目。
    Enabled,
    /// 已批准在本项目使用的项目级服务器。
    ApprovedProject,
    /// 已拒绝在本项目使用的项目级服务器。
    RejectedProject,
}

impl ListKey {
    /// 设置文件里的键名。
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Disabled => "disabledMcpServers",
            Self::Enabled => "enabledMcpServers",
            Self::ApprovedProject => "enabledMcpjsonServers",
            Self::RejectedProject => "disabledMcpjsonServers",
        }
    }
}

/// 配置的读取与写入。实现负责并发和原子性；调用方只描述要改什么。
pub(crate) trait ConfigStore: Send + Sync + 'static {
    /// 读取全部来源。
    fn load(&self) -> McpFuture<'_, LoadedConfig>;
    /// 在指定位置新增、覆盖或移除一台服务器。`raw` 为空时移除。
    fn set_server(
        &self,
        scope: WritableScope,
        name: &str,
        raw: Option<&Value>,
    ) -> McpFuture<'_, ()>;
    /// 把一个启停列表整体写入指定位置。
    fn set_list(&self, scope: WritableScope, key: ListKey, values: &[String]) -> McpFuture<'_, ()>;
    /// 登记一台只在内存里的服务器。
    fn add_dynamic(&self, name: &str, raw: Value);
    /// 移除一台只在内存里的服务器。
    fn remove_dynamic(&self, name: &str);
}

/// 某个设置来源里的 MCP 字段。
#[derive(Clone, Debug)]
pub(crate) struct SettingsLayer {
    /// 这个来源对应的作用域。
    pub scope: McpScope,
    /// 配置文件的展示路径。
    pub config_path: Option<String>,
    /// 服务器条目。
    pub servers: BTreeMap<String, Value>,
    /// 设置文件里与决策有关的全部字段，按原样保留。
    pub document: Value,
}

/// 经配置插件读写设置文件。
pub(crate) struct ProviderSettings {
    provider: SettingsProvider,
    writer: SettingsWriter,
    directory: PathBuf,
}

impl ProviderSettings {
    /// 用配置插件发布的读写服务创建。`directory` 是服务的工作目录。
    pub fn new(
        provider: SettingsProvider,
        writer: SettingsWriter,
        directory: impl AsRef<Path>,
    ) -> Self {
        Self {
            provider,
            writer,
            directory: directory.as_ref().to_path_buf(),
        }
    }

    /// 向配置注册表登记 MCP 的字段。登记是幂等的，插件重新激活时可以再次调用。
    ///
    /// # Errors
    ///
    /// 字段路径与其他所有者冲突，或者注册表不可用时返回错误。
    pub fn register(registry: &ConfigSchemaRegistry) -> Result<(), SettingsError> {
        let writable = [WritableSource::User, WritableSource::Local];
        registry.register_fields(Registration::new(
            SETTINGS_OWNER,
            [
                FieldSpec::object(SERVERS_KEY).open().writable_in(writable),
                FieldSpec::array(ListKey::Disabled.name()).writable_in(writable),
                FieldSpec::array(ListKey::Enabled.name()).writable_in(writable),
                FieldSpec::array("enabledMcpjsonServers").writable_in(writable),
                FieldSpec::array("disabledMcpjsonServers").writable_in(writable),
                FieldSpec::array("allowedMcpServers"),
                FieldSpec::array("deniedMcpServers"),
                FieldSpec::boolean("enableAllProjectMcpServers").default_value(true),
            ],
        ))
    }

    async fn bind(&self) -> Result<BoundWorkspace, McpError> {
        self.provider
            .bind_workspace(WorkspaceBinding {
                root: self.directory.clone(),
                directory: self.directory.clone(),
                enabled_sources: None,
                flag_document: None,
            })
            .await
            .map_err(settings_error)
    }

    /// 读取用户级、额外目录和本地级三个来源里的 MCP 字段，按优先级从低到高排列。
    ///
    /// # Errors
    ///
    /// 配置插件无法读取设置时返回错误。
    pub async fn layers(&self) -> Result<Vec<SettingsLayer>, McpError> {
        let workspace = self.bind().await?;
        let read = self
            .provider
            .read_config(&workspace, None)
            .await
            .map_err(settings_error)?;
        let ConfigRead::Workspace(view) = read else {
            return Err(McpError::Unavailable(
                "the configuration service did not return a workspace view".to_owned(),
            ));
        };
        let mut layers = Vec::new();
        for source in [
            ConfigSource::User,
            ConfigSource::Additional,
            ConfigSource::Local,
        ] {
            let Some(layer) = view.layers.iter().find(|layer| layer.source == source) else {
                continue;
            };
            if !matches!(layer.status, LayerStatus::Included) {
                continue;
            }
            let Some(values) = &layer.values else {
                continue;
            };
            let document = serde_json::to_value(values).map_err(|error| {
                McpError::Unavailable(format!("settings cannot be read: {error}"))
            })?;
            let servers = document
                .get(SERVERS_KEY)
                .and_then(Value::as_object)
                .map(|servers| {
                    servers
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect()
                })
                .unwrap_or_default();
            layers.push(SettingsLayer {
                scope: match source {
                    ConfigSource::User => McpScope::User,
                    ConfigSource::Additional => McpScope::Additional,
                    _ => McpScope::Local,
                },
                config_path: Some(match source {
                    ConfigSource::User => display_path(&user_settings_dir().join("settings.json")),
                    _ => display_path(&self.local_settings_file()),
                }),
                servers,
                document,
            });
        }
        Ok(layers)
    }

    async fn layer_hash(
        &self,
        workspace: &BoundWorkspace,
        scope: WritableScope,
    ) -> Result<LayerHash, McpError> {
        let source = match scope {
            WritableScope::User => ConfigSource::User,
            WritableScope::Local => ConfigSource::Local,
            WritableScope::Project => {
                return Err(McpError::Unsupported(
                    "the project file is not managed by the settings service".to_owned(),
                ));
            }
        };
        let read = self
            .provider
            .read_config(workspace, Some(source))
            .await
            .map_err(settings_error)?;
        match read {
            ConfigRead::Layer(view) => view
                .layer
                .hash
                .ok_or_else(|| McpError::Unavailable("the settings layer has no hash".to_owned())),
            ConfigRead::Workspace(_) => Err(McpError::Unavailable(
                "the settings layer is not readable".to_owned(),
            )),
        }
    }

    async fn commit(
        &self,
        workspace: &BoundWorkspace,
        scope: WritableScope,
        hash: LayerHash,
        edits: Vec<SettingsEdit>,
    ) -> Result<(), McpError> {
        let writable = match scope {
            WritableScope::User => WritableSource::User,
            _ => WritableSource::Local,
        };
        self.writer
            .for_owner(SETTINGS_OWNER)
            .write_fields(workspace, WriteFields::edits(writable, hash, edits))
            .await
            .map(|_| ())
            .map_err(settings_error)
    }

    /// 新增、覆盖或移除用户级或本地级设置里的一台服务器。`raw` 为空时移除。
    ///
    /// # Errors
    ///
    /// 配置插件无法写入，或者文件在读取之后被改动时返回错误。
    pub async fn set_server(
        &self,
        scope: WritableScope,
        name: &str,
        raw: Option<&Value>,
    ) -> Result<(), McpError> {
        let path = format!("{SERVERS_KEY}.{name}");
        let edit = match raw {
            Some(raw) => SettingsEdit::Set {
                path,
                value: SettingsValue::from(raw.clone()),
            },
            None => SettingsEdit::Remove { path },
        };
        self.commit_edit(scope, edit).await
    }

    /// 把一个启停列表整体写入用户级或本地级设置。
    ///
    /// # Errors
    ///
    /// 配置插件无法写入，或者文件在读取之后被改动时返回错误。
    pub async fn set_list(
        &self,
        scope: WritableScope,
        key: ListKey,
        values: &[String],
    ) -> Result<(), McpError> {
        let edit = SettingsEdit::Set {
            path: key.name().to_owned(),
            value: SettingsValue::from(Value::Array(
                values
                    .iter()
                    .map(|value| Value::String(value.clone()))
                    .collect(),
            )),
        };
        self.commit_edit(scope, edit).await
    }

    async fn commit_edit(&self, scope: WritableScope, edit: SettingsEdit) -> Result<(), McpError> {
        let workspace = self.bind().await?;
        let hash = self.layer_hash(&workspace, scope).await?;
        self.commit(&workspace, scope, hash, vec![edit]).await
    }

    fn local_settings_file(&self) -> PathBuf {
        self.directory
            .ancestors()
            .find(|directory| directory.join(".cac").is_dir())
            .unwrap_or(&self.directory)
            .join(".cac")
            .join("settings.local.json")
    }
}

/// 使用配置插件、项目文件和内存登记的存取实现。
pub(crate) struct LocalConfigStore {
    directory: PathBuf,
    settings: Option<ProviderSettings>,
    dynamic: Mutex<BTreeMap<String, DynamicEntry>>,
}

impl LocalConfigStore {
    /// `directory` 是服务工作目录；`settings` 为空时只读取项目文件和运行时登记。
    pub fn new(directory: impl AsRef<Path>, settings: Option<ProviderSettings>) -> Self {
        Self {
            directory: directory.as_ref().to_path_buf(),
            settings,
            dynamic: Mutex::new(BTreeMap::new()),
        }
    }
}

fn read_project_file(directory: PathBuf) -> Result<SourceServers, McpError> {
    let path = directory.join(".mcp.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(McpError::Io(error)),
    };
    let servers = match &text {
        Some(text) => crate::config::parse_project_file(text)
            .map_err(|reason| McpError::Invalid(format!("{}: {reason}", display_path(&path))))?,
        None => BTreeMap::new(),
    };
    Ok(SourceServers {
        scope: McpScope::Project,
        config_path: Some(display_path(&path)),
        servers,
    })
}

fn write_project_file(
    directory: PathBuf,
    name: String,
    raw: Option<Value>,
) -> Result<(), McpError> {
    let path = directory.join(".mcp.json");
    let original = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(McpError::Io(error)),
    };
    let text = crate::config::write_project_file(original.as_deref(), &name, raw.as_ref())
        .map_err(|reason| McpError::Invalid(format!("{}: {reason}", display_path(&path))))?;
    write_atomically(&path, text.as_bytes())
}

fn blocking<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, McpError> + Send + 'static,
) -> McpFuture<'static, T> {
    Box::pin(async move {
        tokio::task::spawn_blocking(task)
            .await
            .map_err(|error| McpError::Unavailable(format!("configuration task failed: {error}")))?
    })
}

impl ConfigStore for LocalConfigStore {
    fn load(&self) -> McpFuture<'_, LoadedConfig> {
        Box::pin(async move {
            let layers = match &self.settings {
                Some(settings) => settings.layers().await?,
                None => Vec::new(),
            };
            let directory = self.directory.clone();
            let project = blocking(move || read_project_file(directory)).await?;
            let mut policy = Policy::default();
            for layer in &layers {
                policy.apply(&layer.document);
            }
            let dynamic: Vec<(String, Value)> = match self.dynamic.lock() {
                Ok(entries) => entries
                    .iter()
                    .map(|(name, entry)| (name.clone(), entry.raw.clone()))
                    .collect(),
                Err(poisoned) => poisoned
                    .into_inner()
                    .iter()
                    .map(|(name, entry)| (name.clone(), entry.raw.clone()))
                    .collect(),
            };
            let by_scope = |scope: McpScope| -> Vec<SourceServers> {
                layers
                    .iter()
                    .filter(|layer| layer.scope == scope)
                    .map(|layer| SourceServers {
                        scope: layer.scope,
                        config_path: layer.config_path.clone(),
                        servers: layer.servers.clone(),
                    })
                    .collect()
            };
            let mut sources = Vec::new();
            sources.extend(by_scope(McpScope::User));
            sources.extend(by_scope(McpScope::Additional));
            sources.push(project);
            sources.extend(by_scope(McpScope::Local));
            sources.push(SourceServers {
                scope: McpScope::Dynamic,
                config_path: None,
                servers: dynamic.into_iter().collect(),
            });
            Ok(LoadedConfig { sources, policy })
        })
    }

    fn set_server(
        &self,
        scope: WritableScope,
        name: &str,
        raw: Option<&Value>,
    ) -> McpFuture<'_, ()> {
        // 借用的参数先转成拥有所有权的值，返回的将来只借用存取实现本身。
        let directory = self.directory.clone();
        let name = name.to_owned();
        let raw = raw.cloned();
        Box::pin(async move {
            match scope {
                WritableScope::Project => {
                    blocking(move || write_project_file(directory, name, raw)).await
                }
                WritableScope::User | WritableScope::Local => {
                    self.settings
                        .as_ref()
                        .ok_or_else(|| {
                            McpError::Unsupported("settings storage is not available".to_owned())
                        })?
                        .set_server(scope, &name, raw.as_ref())
                        .await
                }
            }
        })
    }

    fn set_list(&self, scope: WritableScope, key: ListKey, values: &[String]) -> McpFuture<'_, ()> {
        let values = values.to_vec();
        Box::pin(async move {
            match scope {
                WritableScope::Project => Err(McpError::Unsupported(format!(
                    "\"{}\" is kept in settings; use \"user\" or \"local\"",
                    key.name()
                ))),
                WritableScope::User | WritableScope::Local => {
                    self.settings
                        .as_ref()
                        .ok_or_else(|| {
                            McpError::Unsupported("settings storage is not available".to_owned())
                        })?
                        .set_list(scope, key, &values)
                        .await
                }
            }
        })
    }

    fn add_dynamic(&self, name: &str, raw: Value) {
        let entry = DynamicEntry { raw };
        match self.dynamic.lock() {
            Ok(mut entries) => {
                entries.insert(name.to_owned(), entry);
            }
            Err(poisoned) => {
                tracing::warn!(
                    "the in-memory MCP registry is unavailable; the entry was not stored"
                );
                drop(poisoned);
            }
        }
    }

    fn remove_dynamic(&self, name: &str) {
        match self.dynamic.lock() {
            Ok(mut entries) => {
                entries.remove(name);
            }
            Err(poisoned) => {
                tracing::warn!(
                    "the in-memory MCP registry is unavailable; the entry was not removed"
                );
                drop(poisoned);
            }
        }
    }
}

fn settings_error(error: SettingsError) -> McpError {
    match error {
        SettingsError::LayerHashConflict { .. } => {
            McpError::Conflict("the settings file changed while it was being updated".to_owned())
        }
        SettingsError::Validation(diagnostics) => McpError::Invalid(format!(
            "the settings change is not valid: {} issue(s) reported",
            diagnostics.len()
        )),
        SettingsError::InvalidRequest(message) | SettingsError::InvalidTarget(message) => {
            McpError::Invalid(message)
        }
        other => McpError::Unavailable(other.to_string()),
    }
}

/// 用户级设置目录：`CODEAGENT3_CONFIG_DIR`，否则是主目录下的 `.cac`。
fn user_settings_dir() -> PathBuf {
    if let Some(directory) = std::env::var_os("CODEAGENT3_CONFIG_DIR") {
        return PathBuf::from(directory);
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(".cac")
}

/// 路径的展示形式：分隔符统一成正斜杠。
pub(crate) fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 先写入同目录下的临时文件，再替换目标文件，读取方不会看到写了一半的内容。
/// 临时文件名由时间和序号组成，不同进程同时写入时也不会互相覆盖。
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), McpError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let unique = TEMPORARY_FILES.fetch_add(1, Ordering::Relaxed);
    let moment = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let temporary = path.with_extension(format!("json.tmp-{moment}-{unique}"));
    std::fs::write(&temporary, bytes)?;
    match std::fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            if let Err(cleanup) = std::fs::remove_file(&temporary) {
                tracing::warn!(error = %cleanup, "the temporary configuration file cannot be removed");
            }
            Err(McpError::Io(error))
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/store/tests.rs"]
mod tests;
