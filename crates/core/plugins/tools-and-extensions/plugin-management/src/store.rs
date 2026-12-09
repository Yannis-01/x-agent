//! 安装记录和市场注册表两个记录文件。
//!
//! 两个文件都按“先写临时文件，再改名覆盖”的方式保存，读取时逐条恢复：文件里
//! 有不合法的条目时跳过那一条并给出说明，不让整个文件失效。

use plugin_management_contracts::{MarketplaceSource, PluginError, PluginScope, split_plugin_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// 安装记录文件的格式版本。
const INSTALLED_VERSION: u32 = 2;

/// 一次读取记录文件的结果，以及读取时发现的问题。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Loaded<T> {
    /// 读到的内容。文件不存在或者无法读取时是默认值。
    pub value: T,
    /// 被跳过的内容及其原因。
    pub issues: Vec<String>,
}

/// 一个插件在一个范围里的一次安装。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InstallEntry {
    /// 安装的范围。
    pub scope: PluginScope,
    /// 插件源码的目录，各个范围共用缓存里的同一个位置。
    #[serde(rename = "installPath")]
    pub install_path: PathBuf,
    /// 安装的版本。
    pub version: String,
    /// 首次安装的时间，RFC 3339 格式。
    #[serde(rename = "installedAt")]
    pub installed_at: String,
    /// 最近一次更新的时间，RFC 3339 格式。
    #[serde(rename = "lastUpdated")]
    pub last_updated: String,
    /// 来源是 Git 时的提交；本地来源没有。
    #[serde(
        rename = "gitCommitSha",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub git_commit_sha: Option<String>,
    /// 项目级和项目本地的安装所绑定的项目目录；用户级的安装没有。
    #[serde(
        rename = "projectPath",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub project_path: Option<PathBuf>,
}

/// `installed_plugins.json`：每个插件的标识对应它在各个范围里的安装。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct InstalledRecords {
    #[serde(default = "installed_version")]
    version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    plugins: BTreeMap<String, Vec<InstallEntry>>,
}

impl Default for InstalledRecords {
    fn default() -> Self {
        Self {
            version: INSTALLED_VERSION,
            plugins: BTreeMap::new(),
        }
    }
}

fn installed_version() -> u32 {
    INSTALLED_VERSION
}

impl InstalledRecords {
    /// 读取安装记录。文件不存在时得到空的记录。
    pub fn load(path: &Path) -> Loaded<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Loaded {
                    value: Self::default(),
                    issues: Vec::new(),
                };
            }
            Err(error) => {
                return Loaded {
                    value: Self::default(),
                    issues: vec![format!(
                        "{} cannot be read and is treated as empty: {}",
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("the record file"),
                        error.kind()
                    )],
                };
            }
        };
        Self::parse(&text)
    }

    /// 解析安装记录的内容。标识不是 `名称@市场` 的条目和字段不完整的安装被跳过。
    pub fn parse(text: &str) -> Loaded<Self> {
        let mut records = Self::default();
        let mut issues = Vec::new();
        let value: serde_json::Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(_) => {
                return Loaded {
                    value: records,
                    issues: vec!["the file is not valid JSON and is treated as empty".to_owned()],
                };
            }
        };
        let Some(entries) = value.get("plugins").and_then(serde_json::Value::as_object) else {
            return Loaded {
                value: records,
                issues: vec!["the file has no plugins object and is treated as empty".to_owned()],
            };
        };
        for (id, raw) in entries {
            if split_plugin_id(id).is_none() {
                issues.push(format!(
                    "entry \"{id}\" is skipped: the id is not name@marketplace"
                ));
                continue;
            }
            let listed: Vec<&serde_json::Value> = match raw {
                serde_json::Value::Array(items) => items.iter().collect(),
                other => vec![other],
            };
            for item in listed {
                match serde_json::from_value::<InstallEntry>(item.clone()) {
                    Ok(entry) => records.upsert(id, entry),
                    Err(error) => issues.push(format!("an install of {id} is skipped: {error}")),
                }
            }
        }
        Loaded {
            value: records,
            issues,
        }
    }

    /// 全部安装，按插件的标识排列。
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Vec<InstallEntry>)> {
        self.plugins.iter()
    }

    /// 一个插件在各个范围里的安装。
    pub fn entries(&self, id: &str) -> &[InstallEntry] {
        self.plugins.get(id).map_or(&[], Vec::as_slice)
    }

    /// 记录一次安装。同一个范围里已有的安装被替换。
    pub fn upsert(&mut self, id: &str, entry: InstallEntry) {
        let entries = self.plugins.entry(id.to_owned()).or_default();
        entries
            .retain(|known| known.scope != entry.scope || known.project_path != entry.project_path);
        entries.push(entry);
    }

    /// 删除一个插件在一个范围里的安装，返回被删除的记录。`project` 用来区分
    /// 同一个范围里绑定到不同项目的安装；用户级的安装不比较它。
    pub fn remove(
        &mut self,
        id: &str,
        scope: PluginScope,
        project: Option<&Path>,
    ) -> Option<InstallEntry> {
        let entries = self.plugins.get_mut(id)?;
        let position = entries.iter().position(|entry| {
            entry.scope == scope
                && (!scope.belongs_to_project()
                    || entry.project_path.as_deref() == Some(project.unwrap_or(Path::new(""))))
        })?;
        let removed = entries.remove(position);
        if entries.is_empty() {
            self.plugins.remove(id);
        }
        Some(removed)
    }

    /// 删除不符合条件的安装，返回是否有删除。标识没有剩余的安装时一并移除。
    pub fn retain(&mut self, mut keep: impl FnMut(&str, &InstallEntry) -> bool) -> bool {
        let before: usize = self.plugins.values().map(Vec::len).sum();
        for (id, entries) in &mut self.plugins {
            entries.retain(|entry| keep(id, entry));
        }
        self.plugins.retain(|_, entries| !entries.is_empty());
        self.plugins.values().map(Vec::len).sum::<usize>() != before
    }

    /// 保存到文件。
    pub fn save(&self, path: &Path) -> Result<(), PluginError> {
        write_atomically(path, &self)
    }
}

/// `known_marketplaces.json`：以市场名称为键的注册表。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MarketplaceRegistry {
    /// 已登记的市场。
    #[serde(flatten)]
    pub marketplaces: BTreeMap<String, MarketplaceRecord>,
}

/// 一个已登记的市场。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MarketplaceRecord {
    /// 是否自动更新市场的元数据。这里只保存这个开关。
    #[serde(rename = "autoUpdate", default)]
    pub auto_update: bool,
    /// 最近一次更新的时间，RFC 3339 格式。
    #[serde(
        rename = "lastUpdated",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub last_updated: Option<String>,
    /// 市场元数据在缓存里的目录。
    #[serde(rename = "installLocation")]
    pub install_location: PathBuf,
    /// 市场的来源。
    pub source: MarketplaceSource,
}

impl MarketplaceRegistry {
    /// 读取市场注册表。文件不存在时得到空的注册表。
    pub fn load(path: &Path) -> Loaded<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Loaded {
                    value: Self::default(),
                    issues: Vec::new(),
                };
            }
            Err(error) => {
                return Loaded {
                    value: Self::default(),
                    issues: vec![format!(
                        "{} cannot be read and is treated as empty: {}",
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("the registry"),
                        error.kind()
                    )],
                };
            }
        };
        Self::parse(&text)
    }

    /// 解析注册表的内容。字段不完整的条目被跳过。
    pub fn parse(text: &str) -> Loaded<Self> {
        let mut registry = Self::default();
        let mut issues = Vec::new();
        let value: serde_json::Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(_) => {
                return Loaded {
                    value: registry,
                    issues: vec!["the file is not valid JSON and is treated as empty".to_owned()],
                };
            }
        };
        let Some(entries) = value.as_object() else {
            return Loaded {
                value: registry,
                issues: vec!["the file is not an object and is treated as empty".to_owned()],
            };
        };
        for (name, raw) in entries {
            match serde_json::from_value::<MarketplaceRecord>(raw.clone()) {
                Ok(record) => {
                    registry.marketplaces.insert(name.clone(), record);
                }
                Err(error) => issues.push(format!("marketplace \"{name}\" is skipped: {error}")),
            }
        }
        Loaded {
            value: registry,
            issues,
        }
    }

    /// 保存到文件。
    pub fn save(&self, path: &Path) -> Result<(), PluginError> {
        write_atomically(path, &self)
    }
}

/// 把内容写进同目录下的临时文件，落盘后改名覆盖目标文件。
pub fn write_atomically<T: Serialize>(path: &Path, value: &T) -> Result<(), PluginError> {
    let unavailable = |error: &io::Error| {
        PluginError::Unavailable(format!(
            "{} cannot be written: {}",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("the record file"),
            error.kind()
        ))
    };
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|error| unavailable(&error))?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| unavailable(&error))?;
    serde_json::to_writer_pretty(&mut temporary, value)
        .map_err(|error| PluginError::Unavailable(format!("records cannot be encoded: {error}")))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| unavailable(&error))?;
    temporary
        .persist(path)
        .map_err(|error| unavailable(&error.error))?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/store/tests.rs"]
mod tests;
