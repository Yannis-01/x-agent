//! 插件管理插件使用的路径。

use plugin_management_contracts::PluginError;
use std::path::{Path, PathBuf};

/// 环境变量：覆盖插件的根目录。未设置时使用 `~/.cac/plugins`。
pub const CACHE_DIR_ENV: &str = "CODEAGENT3_PLUGIN_CACHE_DIR";
/// 安装记录的文件名。
pub const INSTALLED_FILE: &str = "installed_plugins.json";
/// 市场注册表的文件名。
pub const MARKETPLACES_FILE: &str = "known_marketplaces.json";
/// 市场元数据缓存目录的名称。
pub const MARKETPLACES_DIR: &str = "marketplaces";
/// 插件源码缓存目录的名称。
pub const CACHE_DIR: &str = "cache";
/// 插件数据目录的名称。更新插件时保留，只在卸载时按 `keepData` 决定是否删除。
pub const DATA_DIR: &str = "data";
/// 插件和市场清单所在的目录。
pub const MANIFEST_DIR: &str = ".cac-plugin";

/// 组合根交给插件的配置。
#[derive(Clone, Debug)]
pub struct PluginConfig {
    /// 插件的根目录。安装记录、市场注册表和缓存都在它下面。
    pub root: PathBuf,
    /// 服务的工作目录。请求没有给出项目目录时，项目级和项目本地的范围按它确定。
    pub working_dir: PathBuf,
}

impl PluginConfig {
    /// 本地服务的默认配置：根目录取自环境变量 [`CACHE_DIR_ENV`]，未设置时是
    /// `~/.cac/plugins`；工作目录是进程的当前目录。
    pub fn from_env() -> Result<Self, PluginError> {
        let working_dir = std::env::current_dir().map_err(|error| {
            PluginError::Unavailable(format!(
                "the working directory is unknown: {}",
                error.kind()
            ))
        })?;
        Ok(Self::new(plugin_root(), working_dir))
    }

    /// 用给定的根目录和工作目录创建配置。
    pub fn new(root: impl Into<PathBuf>, working_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            working_dir: working_dir.into(),
        }
    }

    /// 安装记录的文件。
    pub fn installed_file(&self) -> PathBuf {
        self.root.join(INSTALLED_FILE)
    }

    /// 市场注册表的文件。
    pub fn marketplaces_file(&self) -> PathBuf {
        self.root.join(MARKETPLACES_FILE)
    }

    /// 一个市场的元数据在缓存里的目录。
    pub fn marketplace_dir(&self, name: &str) -> PathBuf {
        self.root.join(MARKETPLACES_DIR).join(name)
    }

    /// 插件源码缓存的根目录。
    pub fn plugin_cache_dir(&self) -> PathBuf {
        self.root.join(CACHE_DIR)
    }

    /// 一个插件的一个版本在缓存里的目录。
    pub fn version_dir(&self, marketplace: &str, plugin: &str, version: &str) -> PathBuf {
        self.plugin_cache_dir()
            .join(marketplace)
            .join(plugin)
            .join(version)
    }

    /// 一个插件的数据目录，各个版本共用。
    pub fn data_dir(&self, marketplace: &str, plugin: &str) -> PathBuf {
        self.root.join(DATA_DIR).join(marketplace).join(plugin)
    }
}

/// 插件的根目录：环境变量 [`CACHE_DIR_ENV`] 优先，其次是用户主目录下的 `.cac/plugins`。
fn plugin_root() -> PathBuf {
    if let Some(directory) = crate::env_access::ENVIRONMENT
        .var_os(CACHE_DIR_ENV)
        .filter(|value| !value.is_empty())
    {
        return PathBuf::from(directory);
    }
    home_dir().join(".cac").join("plugins")
}

fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| {
        crate::env_access::ENVIRONMENT
            .var_os("USERPROFILE")
            .or_else(|| crate::env_access::ENVIRONMENT.var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    })
}

/// 只做字面上的整理：去掉 `.` 和多余的分隔符，不访问文件系统。
pub fn lexical_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => (),
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component);
                }
            }
            other => normalized.push(other),
        }
    }
    normalized
}

/// 把路径整理成可以互相比较的形式：目录存在时取它的真实路径，否则只做字面
/// 上的整理。Windows 上真实路径带有的 `\\?\` 前缀被去掉，这样的路径才能原样
/// 写进记录文件和接口的响应。
pub fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return strip_verbatim_prefix(real);
    }
    lexical_path(path)
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

/// 两个路径是否指向同一个位置。
pub fn same_path(left: &Path, right: &Path) -> bool {
    normalize_path(left) == normalize_path(right)
}

/// 当前时间，RFC 3339 格式，精确到秒。
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
#[path = "../tests/unit/config/tests.rs"]
mod tests;
