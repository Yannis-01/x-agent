//! MCP 配置的存取。
//!
//! 用户级的服务器条目保存在用户主目录下的全局状态文件 `~/.cac.json` 的
//! `mcpServers` 字段里，与重构前的产品放在同一个位置，原有的配置可以直接使用。
//! 项目本地的条目保存在同一个文件的 `projects["工作目录"].mcpServers` 下。这两个
//! 位置和各个启停、策略列表都由配置插件负责读取、校验和原子写入；项目级的条目
//! 保存在工作目录的 `.mcp.json`；运行时登记的条目只在内存里。

use crate::config::SourceServers;
use crate::decision::Policy;
use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, FieldDiagnostic, FieldSpec, LayerHash, LayerStatus,
    Registration, SettingsEdit, SettingsError, SettingsValue, WorkspaceBinding, WritableSource,
    WriteFields,
};
use mcp_contracts::{McpConfigOrigin, McpError, McpFuture, McpScope};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// 区分同一进程内并发写入的临时文件。
static TEMPORARY_FILES: AtomicU64 = AtomicU64::new(1);

/// MCP 的字段在配置注册表里的所有者。
pub(crate) const SETTINGS_OWNER: &str = "mcp";
/// 服务器条目所在的键，在用户级和项目本地两种位置下同名。
const SERVERS_KEY: &str = "mcpServers";
/// 全局状态文件里按目录保存项目本地状态的键。它由配置模块登记为共享键，
/// 各个模块都可以在它下面写入自己的内容。
const PROJECTS_KEY: &str = "projects";
/// 全局状态文件在用户主目录下的名称。
const GLOBAL_STORE_FILE: &str = ".cac.json";
/// 项目本地设置文件相对于工作目录的路径；各个启停和策略列表写在这里。
const LOCAL_SETTINGS_FILE: &str = ".cac/settings.local.json";

/// 登记在内存里的服务器，不写配置文件。
#[derive(Clone, Debug)]
pub(crate) struct DynamicEntry {
    /// 原始配置对象。
    pub raw: Option<Value>,
}

/// 一次读取得到的全部配置。
#[derive(Clone, Debug)]
pub(crate) struct LoadedConfig {
    /// 各个来源，从低优先级到高优先级排列。
    pub sources: Vec<SourceServers>,
    /// OpenCode sources in high-to-low precedence order. They only fill names
    /// that are absent from every native source.
    pub compat_sources: Vec<SourceServers>,
    /// 启停与策略列表。
    pub policy: Policy,
}

/// 可以增删服务器的三个位置。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WritableScope {
    /// 用户级：全局状态文件里的 `mcpServers`。
    User,
    /// 项目本地：全局状态文件里 `projects["工作目录"].mcpServers`。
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
    /// 把项目级配置的来源目录换成 `directory`：此后读取 `.mcp.json` 和项目本地的设置、
    /// 写入项目级的配置，都以这个目录为准。会话切换工作目录时由登记表调用。
    /// 只提供固定配置的实现可以不改变来源目录。
    fn set_directory(&self, _directory: PathBuf) {}
    /// 登记一台只在内存里的服务器。
    fn add_dynamic(&self, name: &str, raw: Value);
    /// 移除一台只在内存里的服务器。
    fn remove_dynamic(&self, name: &str);
    fn remove_plugin_registration(&self, name: &str) -> bool;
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

/// 一次读取设置得到的结果。
#[derive(Clone, Debug)]
pub(crate) struct SettingsRead {
    /// 各个来源的设置字段，按优先级从低到高排列。
    pub layers: Vec<SettingsLayer>,
    /// 项目本地的服务器，保存在全局状态文件里当前工作目录的条目下。
    pub local_servers: BTreeMap<String, Value>,
    /// Whether OpenCode compatibility discovery is enabled for this workspace.
    pub opencode_compat: bool,
}

/// 经配置插件读写设置文件和全局状态文件。
pub(crate) struct ProviderSettings {
    provider: SettingsProvider,
    writer: SettingsWriter,
    /// 项目级设置的来源目录，也是项目本地的服务器所对应的目录。与使用这份设置的
    /// 配置存储共用，会话切换工作目录时一起更换。
    directory: Directory,
    /// 全局状态文件的位置。只用于向接口报告配置文件的位置，读写由配置插件完成。
    global_store: PathBuf,
}

/// 项目级配置的来源目录。会话切换工作目录时由登记表更换，每次读写都取当时的值。
pub(crate) type Directory = Arc<RwLock<PathBuf>>;

/// 读取来源目录的当前值；锁被破坏时沿用里面的值。
fn current(directory: &Directory) -> PathBuf {
    directory
        .read()
        .map(|directory| directory.clone())
        .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
}

/// 更换来源目录；锁被破坏时也写入里面。
fn replace(directory: &Directory, value: PathBuf) {
    match directory.write() {
        Ok(mut directory) => *directory = value,
        Err(mut poisoned) => **poisoned.get_mut() = value,
    }
}

impl ProviderSettings {
    /// 用配置插件发布的读写服务创建。`directory` 是服务的工作目录；
    /// `global_store` 是全局状态文件的展示路径，为空时是用户主目录下的 `.cac.json`。
    pub fn new(
        provider: SettingsProvider,
        writer: SettingsWriter,
        directory: impl AsRef<Path>,
        global_store: Option<PathBuf>,
    ) -> Self {
        Self {
            provider,
            writer,
            directory: Arc::new(RwLock::new(directory.as_ref().to_path_buf())),
            global_store: global_store.unwrap_or_else(|| home_dir().join(GLOBAL_STORE_FILE)),
        }
    }

    /// 项目级设置的来源目录，供配置存储共用。
    pub fn directory(&self) -> Directory {
        Arc::clone(&self.directory)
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
                // 服务器条目保存在全局状态文件里，只认用户级的那一份；项目目录里的
                // `.cac.json` 即使写了同名条目也不生效。项目本地的条目在同一个文件
                // 的 `projects` 下，那是配置模块登记的共享键，不用在这里登记。
                FieldSpec::object(SERVERS_KEY)
                    .open()
                    .in_cac_json()
                    .only_in([WritableSource::User]),
                FieldSpec::array(ListKey::Disabled.name()).writable_in(writable),
                FieldSpec::array(ListKey::Enabled.name()).writable_in(writable),
                FieldSpec::array("enabledMcpjsonServers").writable_in(writable),
                FieldSpec::array("disabledMcpjsonServers").writable_in(writable),
                FieldSpec::array("allowedMcpServers"),
                FieldSpec::array("deniedMcpServers"),
                FieldSpec::boolean("enableAllProjectMcpServers").default_value(true),
            ],
        ))?;
        registry.register_fields(compatibility_field_registration())?;
        Ok(())
    }

    /// 全局状态文件的展示路径：分隔符统一成正斜杠。
    pub fn global_store_path(&self) -> String {
        display_path(&self.global_store)
    }

    /// 项目本地的服务器在全局状态文件里的目录键：工作目录，分隔符统一成正斜杠。
    fn project_key(&self) -> String {
        display_path(&current(&self.directory))
    }

    /// 项目本地设置文件的位置。
    fn local_settings_file(&self) -> PathBuf {
        current(&self.directory).join(LOCAL_SETTINGS_FILE)
    }

    async fn bind(&self) -> Result<BoundWorkspace, McpError> {
        let directory = current(&self.directory);
        self.provider
            .bind_workspace(WorkspaceBinding {
                root: directory.clone(),
                directory,
                enabled_sources: None,
                flag_document: None,
            })
            .await
            .map_err(settings_error)
    }

    /// 读取用户级、额外目录和本地级三个来源里的设置字段，按优先级从低到高排列，
    /// 同时取出项目本地的服务器。
    ///
    /// # Errors
    ///
    /// 配置插件无法读取设置，用户级的设置文件不是合法的 JSON，或者全局状态文件里的
    /// `mcpServers` 不是对象时返回错误。
    pub async fn read(&self) -> Result<SettingsRead, McpError> {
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
        let mut local_servers = BTreeMap::new();
        let effective = serde_json::to_value(&view.effective)
            .map_err(|error| McpError::Unavailable(format!("settings cannot be read: {error}")))?;
        let opencode_compat = effective
            .get("opencodeCompat")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        for source in [
            ConfigSource::User,
            ConfigSource::Additional,
            ConfigSource::Local,
        ] {
            let Some(layer) = view.layers.iter().find(|layer| layer.source == source) else {
                continue;
            };
            if source == ConfigSource::User {
                self.check_user_layer(layer, &view.diagnostics)?;
            }
            if !matches!(layer.status, LayerStatus::Included) {
                continue;
            }
            let Some(values) = &layer.values else {
                continue;
            };
            let document = serde_json::to_value(values).map_err(|error| {
                McpError::Unavailable(format!("settings cannot be read: {error}"))
            })?;
            if source == ConfigSource::User {
                local_servers =
                    servers_under(&document, &[PROJECTS_KEY, &self.project_key(), SERVERS_KEY]);
            }
            let servers = servers_under(&document, &[SERVERS_KEY]);
            layers.push(SettingsLayer {
                scope: match source {
                    ConfigSource::User => McpScope::User,
                    ConfigSource::Additional => McpScope::Additional,
                    _ => McpScope::Local,
                },
                config_path: if source == ConfigSource::User {
                    Some(self.global_store_path())
                } else {
                    Some(display_path(&self.local_settings_file()))
                },
                servers,
                document,
            });
        }
        Ok(SettingsRead {
            layers,
            local_servers,
            opencode_compat,
        })
    }

    /// 用户级的两个文件读不出来，或者全局状态文件里的服务器条目不是对象时，
    /// 带着文件的位置报告原因，不让错误配置被悄悄忽略。
    fn check_user_layer(
        &self,
        layer: &ConfigLayer,
        diagnostics: &[FieldDiagnostic],
    ) -> Result<(), McpError> {
        let prefix = format!("{SERVERS_KEY}.");
        if let Some(issue) = diagnostics.iter().find(|issue| {
            issue.source == Some(ConfigSource::User)
                && (issue.path == SERVERS_KEY || issue.path.starts_with(&prefix))
        }) {
            return Err(McpError::Invalid(format!(
                "{}: {}",
                self.global_store_path(),
                issue.message
            )));
        }
        if layer.status == LayerStatus::Invalid {
            let reason = diagnostics
                .iter()
                .find(|issue| issue.source == Some(ConfigSource::User) && issue.path.is_empty())
                .map(|issue| issue.message.as_str())
                .unwrap_or("it is not valid JSON");
            return Err(McpError::Invalid(format!(
                "the user-level settings cannot be read ({reason}); check the user settings.json and {}",
                self.global_store_path()
            )));
        }
        Ok(())
    }

    async fn layer_hash(
        &self,
        workspace: &BoundWorkspace,
        source: WritableSource,
    ) -> Result<LayerHash, McpError> {
        let read = self
            .provider
            .read_config(workspace, Some(source.into()))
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

    /// 在 `source` 对应的层里提交一组修改。
    async fn commit(
        &self,
        workspace: &BoundWorkspace,
        source: WritableSource,
        hash: LayerHash,
        edits: Vec<SettingsEdit>,
    ) -> Result<(), McpError> {
        self.writer
            .for_owner(SETTINGS_OWNER)
            .write_fields(workspace, WriteFields::edits(source, hash, edits))
            .await
            .map(|_| ())
            .map_err(settings_error)
    }

    async fn commit_edit(
        &self,
        source: WritableSource,
        edit: SettingsEdit,
    ) -> Result<(), McpError> {
        let workspace = self.bind().await?;
        let hash = self.layer_hash(&workspace, source).await?;
        self.commit(&workspace, source, hash, vec![edit]).await
    }

    /// 新增、覆盖或移除用户级或项目本地的一台服务器。`raw` 为空时移除。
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
        let mut segments = match scope {
            WritableScope::User => vec![SERVERS_KEY.to_owned()],
            WritableScope::Local => vec![
                PROJECTS_KEY.to_owned(),
                self.project_key(),
                SERVERS_KEY.to_owned(),
            ],
            WritableScope::Project => {
                return Err(McpError::Unsupported(
                    "the project file is not managed by the settings service".to_owned(),
                ));
            }
        };
        segments.push(name.to_owned());
        let edit = match raw {
            Some(raw) => SettingsEdit::SetPath {
                segments,
                value: SettingsValue::from(raw.clone()),
            },
            None => SettingsEdit::RemovePath { segments },
        };
        // 两个位置都在用户级的全局状态文件里。
        self.commit_edit(WritableSource::User, edit).await
    }

    /// 早期版本把项目本地的服务器写在设置文件里。把它们迁到全局状态文件，成功后
    /// 从旧文件里移除，返回迁移的条目数。旧文件不存在或者其中没有服务器时不做
    /// 任何事；新位置里已有同名服务器时保留新位置的那一个。
    ///
    /// # Errors
    ///
    /// 新的位置无法写入时返回错误，此时旧文件保持不变。
    pub async fn migrate_local_servers(&self) -> Result<usize, McpError> {
        let path = self.local_settings_file();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0_usize),
            Err(error) => return Err(McpError::Io(error)),
        };
        let mut document: Value = match serde_json::from_str(&text) {
            Ok(document) => document,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "earlier local MCP servers could not be read from the settings file",
                );
                tracing::warn!(
                    %error,
                    "earlier local MCP servers could not be read from the settings file"
                );
                return Ok(0_usize);
            }
        };
        let Some(servers) = document.get(SERVERS_KEY).and_then(Value::as_object) else {
            return Ok(0_usize);
        };
        let earlier: Vec<(String, Value)> = servers
            .iter()
            .map(|(name, raw)| (name.clone(), raw.clone()))
            .collect();
        let existing = self.read().await?.local_servers;
        let mut moved = 0_usize;
        for (name, raw) in &earlier {
            if existing.contains_key(name) {
                continue;
            }
            self.set_server(WritableScope::Local, name, Some(raw))
                .await?;
            moved += 1;
        }
        if let Some(fields) = document.as_object_mut() {
            fields.remove(SERVERS_KEY);
        }
        let mut text = serde_json::to_string_pretty(&document).map_err(|error| {
            McpError::Unavailable(format!("the settings file cannot be written: {error}"))
        })?;
        text.push('\n');
        blocking(move || write_atomically(&path, text.as_bytes())).await?;
        Ok(moved)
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
        let source = match scope {
            WritableScope::User => WritableSource::User,
            _ => WritableSource::Local,
        };
        let edit = SettingsEdit::Set {
            path: key.name().to_owned(),
            value: SettingsValue::from(Value::Array(
                values
                    .iter()
                    .map(|value| Value::String(value.clone()))
                    .collect(),
            )),
        };
        self.commit_edit(source, edit).await
    }
}

fn compatibility_field_registration() -> Registration {
    Registration::new(
        "compatibility_assets",
        [
            FieldSpec::boolean("opencodeCompat").only_in([WritableSource::User]),
            FieldSpec::boolean("claudeCompat").only_in([WritableSource::User]),
            FieldSpec::boolean("agentsCompat").only_in([WritableSource::User]),
        ],
    )
}

/// 使用配置插件、项目文件和内存登记的存取实现。
pub(crate) struct LocalConfigStore {
    pub(super) locked_servers: std::collections::BTreeSet<String>,
    pub(super) managed_mcp_file: Option<PathBuf>,
    pub(super) additional_mcp_file: Option<PathBuf>,
    pub(super) strict: bool,
    project_root: PathBuf,
    pub(super) startup_dynamic: Option<Result<BTreeMap<String, Value>, String>>,
    /// 项目级配置的来源目录；有配置插件时与项目级设置共用同一个值。
    directory: Directory,
    /// 配置插件的读写入口。为空时没有用户级和项目本地的服务器，启停列表也保存不了。
    settings: Option<ProviderSettings>,
    dynamic: Mutex<BTreeMap<String, DynamicEntry>>,
}

impl LocalConfigStore {
    /// `directory` 是服务工作目录。
    pub fn new(directory: impl AsRef<Path>, settings: Option<ProviderSettings>) -> Self {
        let project_root = directory.as_ref().to_path_buf();
        let directory = settings
            .as_ref()
            .map(ProviderSettings::directory)
            .unwrap_or_else(|| Arc::new(RwLock::new(directory.as_ref().to_path_buf())));
        Self {
            locked_servers: Default::default(),
            managed_mcp_file: None,
            additional_mcp_file: None,
            strict: false,
            project_root,
            startup_dynamic: None,
            directory,
            settings,
            dynamic: Mutex::new(BTreeMap::new()),
        }
    }
}

/// 取出 `path` 指向的对象里的各个条目；路径上任何一级不是对象时得到空集合。
fn servers_under(document: &Value, path: &[&str]) -> BTreeMap<String, Value> {
    let mut value = document;
    for key in path {
        value = match value.get(key) {
            Some(next) => next,
            None => return BTreeMap::new(),
        };
    }
    value
        .as_object()
        .map(|servers| {
            servers
                .iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(name, value)| {
                    let mut server = value.clone();
                    omit_masked_fields(&mut server);
                    (name.clone(), server)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 配置层用 null 遮罩对象字段。仅在交给 MCP 解析的副本里省略这些字段，
/// 保留 args 等数组的顺序和重复项。独立的 .mcp.json 不经过此转换。
fn omit_masked_fields(value: &mut Value) {
    if let Value::Object(fields) = value {
        fields.retain(|_, child| {
            omit_masked_fields(child);
            !child.is_null()
        });
    }
}

/// 用户主目录，与配置模块定位全局状态文件的方式一致。
pub(super) fn home_dir() -> PathBuf {
    std::env::home_dir()
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from("."))
}

fn read_project_file(directory: PathBuf) -> Result<SourceServers, McpError> {
    let path = codeagent_extension_assets::canonical_git_root_or_self(&directory).join(".mcp.json");
    Ok(
        read_server_file(&path, McpScope::Project)?.unwrap_or_else(|| SourceServers {
            origin: None,
            scope: McpScope::Project,
            config_path: Some(display_path(&path)),
            servers: BTreeMap::new(),
        }),
    )
}

fn read_server_file(path: &Path, scope: McpScope) -> Result<Option<SourceServers>, McpError> {
    let text = match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => std::fs::read_to_string(path)?,
        Ok(_) => {
            return Err(McpError::Invalid(
                "the MCP configuration is not a regular file".to_owned(),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let servers = crate::config::parse_project_file(&text).map_err(|reason| {
        McpError::Invalid(format!("{} MCP configuration: {reason}", scope.as_str()))
    })?;
    Ok(Some(SourceServers {
        origin: None,
        scope,
        config_path: Some(display_path(path)),
        servers,
    }))
}

fn opencode_scope(user: bool) -> McpScope {
    if user {
        McpScope::User
    } else {
        McpScope::Project
    }
}

fn read_opencode_sources(
    directory: &Path,
    project_root: &Path,
) -> Result<Vec<SourceServers>, McpError> {
    let opencode_config_dir = crate::env_access::ENVIRONMENT
        .var_os("OPENCODE_CONFIG_DIR")
        .map(PathBuf::from);
    let sources = codeagent_extension_assets::discover_opencode_config_files(
        directory,
        Some(project_root),
        opencode_config_dir.as_deref(),
    )
    .into_iter()
    .filter_map(|(path, user)| {
        let source = (|| {
            let text = codeagent_extension_assets::read_text_file(
                &path,
                codeagent_extension_assets::DEFAULT_MAX_FILE_BYTES,
            )
            .ok()?;
            let root = codeagent_extension_assets::parse_jsonc(&text).ok()?;
            if !root.is_object() {
                return None;
            }
            let servers = codeagent_extension_assets::object_record(&root, "mcp")
                .into_iter()
                .filter(|(_, value)| value.get("enabled").and_then(Value::as_bool) != Some(false))
                .collect();
            Some(SourceServers {
                origin: None,
                scope: opencode_scope(user),
                config_path: Some(display_path(&path)),
                servers,
            })
        })();
        if source.is_none() {
            agent_telemetry::event!(Warn, "OpenCode MCP configuration skipped");
            tracing::warn!(
                entry = ?path.file_name().and_then(|name| name.to_str()),
                "OpenCode MCP configuration skipped"
            );
        }
        source
    })
    .collect();
    Ok(sources)
}

fn write_project_file(
    directory: PathBuf,
    name: String,
    raw: Option<Value>,
) -> Result<(), McpError> {
    let path = codeagent_extension_assets::canonical_git_root_or_self(&directory).join(".mcp.json");
    // Serialize read/modify/rename under a stable sibling lock. An unchanged
    // write needs no replacement and cannot race a concurrent reader.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_file_name(".mcp.json.lock"))?;
    lock.lock()?;
    let original = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(McpError::Io(error)),
    };
    let text = crate::config::write_project_file(original.as_deref(), &name, raw.as_ref())
        .map_err(|reason| McpError::Invalid(format!("{}: {reason}", display_path(&path))))?;
    if original.as_deref() == Some(text.as_str()) {
        return Ok(());
    }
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

/// Plugin Management owns the existing `plugin:<plugin>:<server>` namespace.
pub(crate) fn plugin_registration(name: &str) -> bool {
    name.strip_prefix("plugin:")
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(plugin, server)| !plugin.is_empty() && !server.is_empty())
}

impl ConfigStore for LocalConfigStore {
    fn set_directory(&self, directory: PathBuf) {
        replace(&self.directory, directory);
    }

    fn load(&self) -> McpFuture<'_, LoadedConfig> {
        Box::pin(async move {
            let mut policy = Policy {
                locked: self.locked_servers.clone(),
                ..Default::default()
            };
            let (layers, local_servers, opencode_compat) = match &self.settings {
                Some(settings) => {
                    let read = settings.read().await?;
                    (read.layers, read.local_servers, read.opencode_compat)
                }
                None => (Vec::new(), BTreeMap::new(), false),
            };
            for layer in &layers {
                policy.apply(&layer.document);
            }
            if let Some(path) = self.managed_mcp_file.clone()
                && let Some(managed) =
                    blocking(move || read_server_file(&path, McpScope::Enterprise)).await?
            {
                return Ok(LoadedConfig {
                    sources: vec![managed],
                    compat_sources: Vec::new(),
                    policy,
                });
            }
            let mut dynamic = match &self.startup_dynamic {
                Some(Ok(servers)) => servers.clone(),
                Some(Err(message)) => return Err(McpError::Invalid(message.clone())),
                None => BTreeMap::new(),
            };
            let mut plugins = BTreeMap::new();
            {
                let entries = self
                    .dynamic
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (name, entry) in entries.iter() {
                    if let Some(value) = &entry.raw {
                        let group = if plugin_registration(name) {
                            &mut plugins
                        } else {
                            &mut dynamic
                        };
                        group.insert(name.clone(), value.clone());
                    } else {
                        dynamic.remove(name);
                    }
                }
            }
            let dynamic = SourceServers {
                origin: None,
                scope: McpScope::Dynamic,
                config_path: None,
                servers: dynamic,
            };
            if self.strict {
                return Ok(LoadedConfig {
                    sources: vec![dynamic],
                    compat_sources: Vec::new(),
                    policy,
                });
            }
            let directory = current(&self.directory);
            let project_directory = directory.clone();
            let project = blocking(move || read_project_file(project_directory)).await?;
            let compat_sources = if opencode_compat {
                let project_root = self.project_root.clone();
                blocking(move || read_opencode_sources(&directory, &project_root)).await?
            } else {
                Vec::new()
            };
            let by_scope = |scope: McpScope| -> Vec<SourceServers> {
                layers
                    .iter()
                    .filter(|layer| layer.scope == scope)
                    .map(|layer| SourceServers {
                        origin: None,
                        scope: layer.scope,
                        config_path: layer.config_path.clone(),
                        servers: layer.servers.clone(),
                    })
                    .collect()
            };
            let mut sources = Vec::new();
            if !plugins.is_empty() {
                // Keep the legacy wire scope, but precedence uses its own source tier.
                sources.push(SourceServers {
                    origin: Some(McpConfigOrigin::Plugin),
                    scope: McpScope::Dynamic,
                    config_path: None,
                    servers: plugins,
                });
            }
            sources.extend(by_scope(McpScope::User));
            sources.extend(by_scope(McpScope::Additional));
            if let Some(path) = self.additional_mcp_file.clone()
                && let Some(additional) =
                    blocking(move || read_server_file(&path, McpScope::Additional)).await?
            {
                sources.push(additional);
            }
            sources.push(project);
            // 项目本地的服务器由配置插件保存在全局状态文件里，优先级高于用户级
            // 和项目级的条目。
            if let Some(settings) = &self.settings {
                sources.push(SourceServers {
                    origin: None,
                    scope: McpScope::Local,
                    config_path: Some(settings.global_store_path()),
                    servers: local_servers,
                });
            }
            sources.push(dynamic);
            Ok(LoadedConfig {
                sources,
                compat_sources,
                policy,
            })
        })
    }

    fn set_server(
        &self,
        scope: WritableScope,
        name: &str,
        raw: Option<&Value>,
    ) -> McpFuture<'_, ()> {
        // 借用的参数先转成拥有所有权的值，返回的将来只借用存取实现本身。
        let directory = current(&self.directory);
        let name = name.to_owned();
        let raw = raw.cloned();
        Box::pin(async move {
            if self.strict
                || self
                    .managed_mcp_file
                    .as_ref()
                    .map(|path| path.try_exists())
                    .transpose()?
                    .unwrap_or(false)
            {
                return Err(McpError::Unsupported(
                    "the selected MCP configuration mode does not allow persistent server edits"
                        .to_owned(),
                ));
            }
            match scope {
                WritableScope::Project => {
                    blocking(move || write_project_file(directory, name, raw)).await
                }
                // 用户级和项目本地的服务器都由配置插件保存在全局状态文件里。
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
        let entry = DynamicEntry { raw: Some(raw) };
        match self.dynamic.lock() {
            Ok(mut entries) => {
                entries.insert(name.to_owned(), entry);
            }
            Err(poisoned) => {
                agent_telemetry::event!(
                    Warn,
                    "the in-memory MCP registry is unavailable; the entry was not stored",
                );
                tracing::warn!(
                    "the in-memory MCP registry is unavailable; the entry was not stored"
                );
                drop(poisoned);
            }
        }
    }

    fn remove_plugin_registration(&self, name: &str) -> bool {
        if !plugin_registration(name) {
            return false;
        }
        let mut entries = self
            .dynamic
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries.get(name).is_some_and(|entry| entry.raw.is_some()) {
            entries.remove(name);
            true
        } else {
            false
        }
    }

    fn remove_dynamic(&self, name: &str) {
        match self.dynamic.lock() {
            Ok(mut entries) => {
                if matches!(&self.startup_dynamic, Some(Ok(servers)) if servers.contains_key(name))
                {
                    entries.insert(name.to_owned(), DynamicEntry { raw: None });
                } else {
                    entries.remove(name);
                }
            }
            Err(poisoned) => {
                agent_telemetry::event!(
                    Warn,
                    "the in-memory MCP registry is unavailable; the entry was not removed",
                );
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

/// 路径的展示形式：分隔符统一成正斜杠。
pub(crate) fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 先写入同目录下的临时文件，再替换目标文件，读取方不会看到写了一半的内容。
/// 临时文件名由时间和序号组成，不同进程同时写入时也不会互相覆盖。
fn replace_file(temporary: &Path, path: &Path) -> std::io::Result<()> {
    // std::fs::rename replaces the destination on Windows through MoveFileEx.
    // A concurrent reader can still make replacement fail; the caller reports
    // that error and the next serialized write can safely retry.
    std::fs::rename(temporary, path)
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), McpError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    use std::io::{ErrorKind, Write as _};
    let moment = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let (temporary, mut file) = loop {
        let unique = TEMPORARY_FILES.fetch_add(1, Ordering::Relaxed);
        let candidate = path.with_extension(format!("json.tmp-{moment}-{unique}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };
    let written = file.write_all(bytes);
    drop(file);
    // Never leave a completed temporary file behind when replacement fails.
    let replaced = written.and_then(|()| replace_file(&temporary, path));
    if let Err(error) = replaced {
        if let Err(cleanup) = std::fs::remove_file(&temporary) {
            agent_telemetry::event!(Warn, "the temporary configuration file cannot be removed");
            tracing::warn!(kind = ?cleanup.kind(), "the temporary configuration file cannot be removed");
        }
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/store/tests.rs"]
mod tests;
