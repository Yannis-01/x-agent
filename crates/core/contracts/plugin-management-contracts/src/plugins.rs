//! 目录型插件的领域类型。
//!
//! 清单（`plugin.json`、`marketplace.json`）的类型只描述文件里允许的写法。名称
//! 是否合法、版本是否符合语义化版本、路径是否越出插件目录，这些规则由插件在
//! 解析之后检查。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// 内置插件所在的市场名。内置插件的标识是 `名称@builtin`。
pub const BUILTIN_MARKETPLACE: &str = "builtin";

/// 插件标识里分隔名称与市场的字符。
const ID_SEPARATOR: char = '@';

/// 插件安装在哪一层范围。同一个插件可以在多个范围里各有一份安装。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginScope {
    /// 用户级：对这台机器上的所有项目可用。
    User,
    /// 项目级：写在项目的 `.cac/settings.json` 里，可以提交到版本库与团队共享。
    Project,
    /// 项目本地：写在项目的 `.cac/settings.local.json` 里，只在本机生效。
    Local,
    /// 随程序发布的内置插件。它不是可以安装的范围，只出现在列表里。
    Managed,
}

impl PluginScope {
    /// 与接口里 `scope` 字段的写法一致。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
            Self::Managed => "managed",
        }
    }

    /// 按接口里 `scope` 字段的写法解析，不区分大小写。
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "user" => Some(Self::User),
            "project" => Some(Self::Project),
            "local" => Some(Self::Local),
            "managed" => Some(Self::Managed),
            _ => None,
        }
    }

    /// 加载时的优先级，数值大的优先：项目本地高于项目级，项目级高于用户级。
    /// 内置插件不参与比较。
    pub fn priority(self) -> u8 {
        match self {
            Self::User => 0,
            Self::Project => 1,
            Self::Local => 2,
            Self::Managed => 0,
        }
    }

    /// 是否是可以通过接口安装、卸载或者启用、禁用的范围。
    pub fn is_installable(self) -> bool {
        !matches!(self, Self::Managed)
    }

    /// 这个范围的设置文件是否属于某个项目。只有用户级的设置与项目无关。
    pub fn belongs_to_project(self) -> bool {
        matches!(self, Self::Project | Self::Local)
    }
}

/// 插件的加载状态。接口不返回这个字段，由客户端按 `enabled` 和 `errors` 推导；
/// 它只用于按状态过滤列表。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginStatus {
    /// 已启用，并且没有加载错误。
    Enabled,
    /// 已禁用。
    Disabled,
    /// 有加载错误。
    Failed,
}

/// 列表接口的过滤条件。没有给出的条件不过滤。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginListFilter {
    /// 对插件的标识和显示名称做不区分大小写的子串匹配。
    pub search: Option<String>,
    /// 只列出安装在这个范围里的插件。
    pub scope: Option<PluginScope>,
    /// 只列出处于这个状态的插件。
    pub status: Option<PluginStatus>,
    /// `Some(true)` 只列出内置插件，`Some(false)` 只列出安装的插件。
    pub builtin: Option<bool>,
}

/// 插件携带的组件，各项是组件的名称。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginComponents {
    /// `skills/` 目录里的技能。
    pub skills: Vec<String>,
    /// 清单或 `hooks/` 目录里声明的钩子文件。
    pub hooks: Vec<String>,
    /// MCP 服务器的名称。
    pub mcp_servers: Vec<String>,
    /// `commands/` 目录或清单里声明的命令。
    pub commands: Vec<String>,
    /// `agents/` 目录里的子代理。
    pub agents: Vec<String>,
    /// 输出样式的名称。
    pub output_styles: Vec<String>,
    /// `workflows/` 目录里的工作流。
    pub workflows: Vec<String>,
}

/// 一个已安装的插件在一个范围里的情况。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledPlugin {
    /// 插件的标识，形式是 `名称@市场`。
    pub id: String,
    /// 清单里的名称。
    pub name: String,
    /// 插件所属的市场。内置插件的市场名是 [`BUILTIN_MARKETPLACE`]。
    pub marketplace: String,
    /// 已安装的版本。清单没有给出版本时是 `0.0.0`。
    pub version: String,
    /// 安装的范围。
    pub scope: PluginScope,
    /// 是否启用。
    pub enabled: bool,
    /// 是否为内置插件。内置插件没有安装目录，也不能卸载。
    pub is_builtin: bool,
    /// 安装目录。
    pub install_path: PathBuf,
    /// 首次安装的时间，RFC 3339 格式。
    pub installed_at: Option<String>,
    /// 最近一次更新的时间，RFC 3339 格式。
    pub last_updated: Option<String>,
    /// 项目级和项目本地的安装所绑定的项目目录；用户级的安装没有。
    pub project_path: Option<PathBuf>,
    /// MCP 服务器的名称。
    pub mcp_servers: Vec<String>,
    /// 加载时遇到的错误。为空表示加载正常。
    pub errors: Vec<String>,
    /// 插件的加载状态。
    pub status: PluginStatus,
}

/// 插件的详情：在列表项之外增加清单里的说明信息和组件清单。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginDetail {
    /// 列表接口返回的那一部分。
    pub installed: InstalledPlugin,
    /// 清单里的描述。
    pub description: Option<String>,
    /// 清单里的作者。
    pub author: Option<PluginAuthor>,
    /// 安装来源对应的 Git 提交；本地来源没有。
    pub git_commit_sha: Option<String>,
    /// 插件携带的组件。内置插件没有组件。
    pub components: PluginComponents,
}

/// 把 `名称@市场` 形式的标识拆开。以最后一个 `@` 为分隔，名称本身可以带有
/// `@` 之前的部分；没有 `@` 时返回 `None`。
pub fn split_plugin_id(id: &str) -> Option<(&str, &str)> {
    let (name, marketplace) = id.trim().rsplit_once(ID_SEPARATOR)?;
    if name.is_empty() || marketplace.is_empty() {
        return None;
    }
    Some((name, marketplace))
}

/// 由名称和市场组成插件的标识。
pub fn plugin_id(name: &str, marketplace: &str) -> String {
    format!("{name}{ID_SEPARATOR}{marketplace}")
}

/// 插件的作者。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PluginAuthor {
    /// 姓名和联系方式。
    Person {
        /// 作者的姓名或组织的名称。
        name: String,
        /// 联系邮箱。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        email: Option<String>,
        /// 主页。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    /// 只有一个名字。
    Name(String),
}

impl PluginAuthor {
    /// 作者的姓名或组织的名称。
    pub fn name(&self) -> &str {
        match self {
            Self::Person { name, .. } => name,
            Self::Name(name) => name,
        }
    }
}

/// 既可能是一段文字，也可能是一个结构化对象的字段。
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum TextOrStructure {
    /// 一段文字。
    Text(String),
    /// 一个对象，本模块不解释它的内容。
    Structure(BTreeMap<String, serde_json::Value>),
}

/// 对另一个插件的依赖。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PluginDependency {
    /// 写成 `名称` 或 `名称@市场`。没有写市场时，表示与声明依赖的插件在同一个
    /// 市场。
    Text(String),
    /// 分别写明名称和市场。
    Qualified {
        /// 被依赖插件的名称。
        name: String,
        /// 被依赖插件所在的市场；没有写时与声明依赖的插件相同。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        marketplace: Option<String>,
    },
}

impl PluginDependency {
    /// 被依赖插件的名称。
    pub fn name(&self) -> &str {
        match self {
            Self::Text(text) => split_plugin_id(text).map_or(text.trim(), |(name, _)| name),
            Self::Qualified { name, .. } => name,
        }
    }

    /// 依赖里写明的市场；没有写时是 `None`。
    pub fn marketplace(&self) -> Option<&str> {
        match self {
            Self::Text(text) => split_plugin_id(text).map(|(_, marketplace)| marketplace),
            Self::Qualified { marketplace, .. } => marketplace.as_deref(),
        }
    }
}

/// 清单里声明一组位置（文件或目录）的写法。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PathList {
    /// 一个相对插件根目录的路径。
    One(String),
    /// 一组相对插件根目录的路径。
    Many(Vec<String>),
}

impl PathList {
    /// 声明的全部路径。
    pub fn paths(&self) -> &[String] {
        match self {
            Self::One(path) => std::slice::from_ref(path),
            Self::Many(paths) => paths,
        }
    }
}

/// 清单里 MCP 服务器的声明。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum McpServersDeclaration {
    /// 一个 `.mcp.json` 文件的路径。文件是以服务器名称为键的对象。
    File(String),
    /// 一组 `.mcp.json` 文件的路径。
    Files(Vec<String>),
    /// 直接写在清单里的服务器，以服务器名称为键。
    Inline(BTreeMap<String, serde_json::Value>),
}

/// 清单里直接声明的一条命令。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum CommandEntry {
    /// 指向一个命令文件的路径。
    Path(String),
    /// 带有说明的声明。
    Declared {
        /// 命令文件的路径。与 [`CommandEntry::Declared::content`] 至少给出一个。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        /// 直接写在清单里的命令正文。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        /// 命令的说明。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// 其余字段，本模块不解释。
        #[serde(flatten)]
        extra: BTreeMap<String, serde_json::Value>,
    },
}

/// 清单里命令的声明。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum CommandsDeclaration {
    /// 一个命令文件或目录的路径。
    Path(String),
    /// 一组命令文件或目录的路径。
    Paths(Vec<String>),
    /// 以命令名称为键的映射。
    Entries(BTreeMap<String, CommandEntry>),
}

/// `.cac-plugin/plugin.json` 清单。
///
/// 这里只列出本模块使用的字段，其余字段原样保留在 [`PluginManifest::extra`]。
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    /// 插件的名称。同一个市场里靠它区分插件。
    pub name: String,
    /// 版本，应当是语义化版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 插件的说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 作者。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<PluginAuthor>,
    /// 主页。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// 代码仓库。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<TextOrStructure>,
    /// 许可证。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// 关键词。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// 依赖的其他插件。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<PluginDependency>,
    /// MCP 服务器的声明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<McpServersDeclaration>,
    /// 命令的声明；没有给出时使用 `commands/` 目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<CommandsDeclaration>,
    /// 技能的位置；没有给出时使用 `skills/` 目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<PathList>,
    /// 子代理的位置；没有给出时使用 `agents/` 目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<PathList>,
    /// 钩子的位置；没有给出时使用 `hooks/hooks.json`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<PathList>,
    /// 工作流的位置；没有给出时使用 `workflows/` 目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflows: Option<PathList>,
    /// 输出样式的位置或名称；没有给出时使用 `output-styles/` 目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_styles: Option<PathList>,
    /// 清单里其余的字段，本模块不解释。
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// 市场的所有者。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Owner {
    /// 所有者的姓名和联系方式。
    Person {
        /// 姓名或组织的名称。
        name: String,
        /// 联系邮箱。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        email: Option<String>,
        /// 主页。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    /// 只有一个名字。
    Name(String),
}

impl Owner {
    /// 姓名或组织的名称。
    pub fn name(&self) -> &str {
        match self {
            Self::Person { name, .. } => name,
            Self::Name(name) => name,
        }
    }
}

/// 市场条目里插件的来源。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PluginSource {
    /// 相对市场根目录的本地路径。
    Relative(String),
    /// 结构化的来源说明。本模块目前只支持类型为 [`DIRECTORY_SOURCE`] 或
    /// [`FILE_SOURCE`] 的来源。
    Described {
        /// 来源的类型。
        source: String,
        /// 本地路径。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// 远程地址。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// GitHub 仓库，形式是 `所有者/仓库`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        /// Git 的提交或分支。
        #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        /// Git 的提交。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha: Option<String>,
        /// npm 或 pip 的包名。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        package: Option<String>,
        /// 包的版本。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        /// 包的仓库地址。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        registry: Option<String>,
    },
}

/// 市场来源里本地目录类型的名称。
pub const DIRECTORY_SOURCE: &str = "directory";
/// 市场来源里本地文件类型的名称。
pub const FILE_SOURCE: &str = "file";

/// 市场里的一个插件。
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct MarketplacePluginEntry {
    /// 插件的名称。
    pub name: String,
    /// 插件的说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 插件的版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 从哪里取得插件的源码；没有给出时使用市场目录下的 `plugins/<名称>/`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PluginSource>,
    /// 作者。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<PluginAuthor>,
    /// 分类。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// 标签。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<serde_json::Value>,
    /// 关键词。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// 主页。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// 代码仓库。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<TextOrStructure>,
    /// 许可证。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// 是否严格要求清单里声明的版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// 依赖的其他插件。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<PluginDependency>,
    /// 清单里直接声明的命令。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<CommandsDeclaration>,
    /// 条目里其余的字段，本模块不解释。
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// `.cac-plugin/marketplace.json`，说明一个市场里可以安装哪些插件。
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct MarketplaceManifest {
    /// 市场的名称。插件的标识是 `名称@市场`，这里就是其中的市场名。
    pub name: String,
    /// 市场的所有者。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner>,
    /// 市场里的插件。
    pub plugins: Vec<MarketplacePluginEntry>,
    /// 插件从市场里删除之后，是否强制卸载已经安装的副本。
    #[serde(
        rename = "forceRemoveDeletedPlugins",
        default,
        skip_serializing_if = "is_false"
    )]
    pub force_remove_deleted_plugins: bool,
    /// 允许本市场的插件依赖的其他市场。
    #[serde(
        rename = "allowCrossMarketplaceDependenciesOn",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub allow_cross_marketplace_dependencies_on: Vec<String>,
    /// 市场的说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 市场清单的版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 市场的自定义信息，本模块不解释。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, serde_json::Value>,
}

/// 市场的来源，也是注册表和列表接口里 `source` 字段的写法。
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct MarketplaceSource {
    /// 来源的类型：[`DIRECTORY_SOURCE`] 或 [`FILE_SOURCE`]。
    pub source: String,
    /// 本地来源的路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 远程来源的地址。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// GitHub 来源的仓库。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// 已登记的市场在列表里的情况。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarketplaceSummary {
    /// 市场的名称。
    pub name: String,
    /// 市场的来源。
    pub source: MarketplaceSource,
    /// 市场元数据在本机的目录。
    pub install_location: PathBuf,
    /// 最近一次更新的时间，RFC 3339 格式。
    pub last_updated: Option<String>,
    /// 是否自动更新市场的元数据。
    pub auto_update: bool,
}

/// 一个市场的详情。
#[derive(Clone, Debug, PartialEq)]
pub struct MarketplaceDetail {
    /// 市场的名称。
    pub name: String,
    /// 所有者。
    pub owner: Option<Owner>,
    /// 说明。
    pub description: Option<String>,
    /// 市场清单的版本。
    pub version: Option<String>,
    /// 是否自动更新市场的元数据。
    pub auto_update: bool,
    /// 最近一次更新的时间，RFC 3339 格式。
    pub last_updated: Option<String>,
    /// 市场里的插件。
    pub plugins: Vec<MarketplacePluginEntry>,
}

/// 市场里的一个插件，连同它所在的市场。
#[derive(Clone, Debug, PartialEq)]
pub struct MarketplacePlugin {
    /// 所在市场的名称。
    pub marketplace: String,
    /// 市场里的条目。
    pub entry: MarketplacePluginEntry,
}

/// 安装插件的请求。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallRequest {
    /// 插件的名称。写成 `名称@市场` 时以这里的市场为准。
    pub plugin_id: String,
    /// 到哪个市场里找这个插件。没有给出时在全部已知的市场里查找，只有唯一
    /// 匹配时才安装。
    pub marketplace: Option<String>,
    /// 要安装的版本；没有给出时安装市场条目声明的版本。
    pub version: Option<String>,
    /// 安装的范围。
    pub scope: PluginScope,
    /// 请求所属的项目目录，用来确定项目级和项目本地的范围。
    pub directory: Option<PathBuf>,
}

/// 卸载插件的请求。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoveRequest {
    /// 插件的标识。
    pub plugin_id: String,
    /// 从哪个范围里卸载。没有给出时卸载优先级最高的那一份安装。
    pub scope: Option<PluginScope>,
    /// 是否保留插件的数据目录。
    pub keep_data: bool,
    /// 请求所属的项目目录。
    pub directory: Option<PathBuf>,
}

/// 启用或者禁用插件的请求。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetEnabledRequest {
    /// 插件的标识。
    pub plugin_id: String,
    /// 启用还是禁用。
    pub enabled: bool,
    /// 请求所属的项目目录。
    pub directory: Option<PathBuf>,
}

/// 登记市场的请求。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddMarketplaceRequest {
    /// 市场的来源。目前支持指向一个目录（其中含有 `.cac-plugin/marketplace.json`）
    /// 或直接指向 `marketplace.json` 文件的本地路径。
    pub source: String,
    /// 请求所属的项目目录。市场登记在用户级，这个目录只用来解析相对路径。
    pub directory: Option<PathBuf>,
}

/// 一次安装的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallReport {
    /// 安装的插件的标识。
    pub id: String,
    /// 实际安装的版本。
    pub version: String,
    /// 安装的范围。
    pub scope: PluginScope,
    /// 安装目录。
    pub install_path: PathBuf,
    /// 这次安装替换了同一个范围里原有的版本时，是原来的版本号。
    pub previous_version: Option<String>,
}

/// 一次卸载的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoveReport {
    /// 卸载的插件的标识。
    pub id: String,
    /// 卸载的范围。
    pub scope: PluginScope,
    /// 被删除的安装目录；被其他范围共用而没有删除时是 `None`。
    pub removed_path: Option<PathBuf>,
    /// 是否保留了插件的数据目录。
    pub kept_data: bool,
}

/// 一次启用或者禁用的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnabledReport {
    /// 插件的标识。
    pub id: String,
    /// 状态被修改的范围。
    pub scope: PluginScope,
    /// 修改之后是否启用。
    pub enabled: bool,
    /// 依赖这个插件、并且处于启用状态的插件。
    pub reverse_dependents: Vec<String>,
}

/// 一次市场登记的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddedMarketplace {
    /// 市场的名称，取自 `marketplace.json`。
    pub name: String,
    /// 这个市场之前已经登记过，这次没有改动它的内容。
    pub already_materialized: bool,
}

/// 一次市场移除的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemovedMarketplace {
    /// 被移除的市场。
    pub name: String,
    /// 随市场一起卸载的插件。
    pub removed_plugins: Vec<String>,
}

/// 插件管理没有完成一次操作的原因。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PluginError {
    /// 插件或者市场不存在。
    #[error("plugin {0} is not installed")]
    NotFound(String),
    /// 请求或者清单的内容不合法。第一项是不合法的字段，第二项是原因。
    #[error("{0} is invalid: {1}")]
    Invalid(String, String),
    /// 操作与现有的状态冲突，例如在同一个范围里重复安装，或者出现循环依赖。
    #[error("{0}")]
    Conflict(String),
    /// 安全策略拒绝了这次操作。
    #[error("{0}")]
    PermissionDenied(String),
    /// 这项能力目前没有提供。
    #[error("{0}")]
    Unsupported(String),
    /// 插件管理暂时不可用，例如记录文件无法读写。
    #[error("plugin management is unavailable: {0}")]
    Unavailable(String),
}

/// 供 `skip_serializing_if` 使用：值为 `false` 时不写入。
fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
#[path = "../tests/unit/plugins/tests.rs"]
mod tests;
