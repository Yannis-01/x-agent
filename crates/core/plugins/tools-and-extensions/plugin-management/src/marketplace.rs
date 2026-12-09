//! `.cac-plugin/marketplace.json` 的解析，以及市场来源的解析。
//!
//! 目前只支持本地的来源：一个含有 `.cac-plugin/marketplace.json` 的目录，或者
//! 直接指向这个文件的路径。Git、GitHub、URL 和 npm 来源属于后续的交付。

use plugin_management_contracts::{
    DIRECTORY_SOURCE, FILE_SOURCE, MarketplaceManifest, MarketplacePluginEntry, PluginError,
    PluginSource,
};
use std::path::{Path, PathBuf};

/// 市场清单的文件名。
pub const MARKETPLACE_MANIFEST: &str = "marketplace.json";
/// 市场条目没有声明来源时，插件所在的位置。
const DEFAULT_PLUGIN_DIR: &str = "plugins";
/// 清单文件允许的最大字节数。
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

/// 解析并校验一份 `marketplace.json`。`text` 是文件的内容。
pub fn parse_marketplace_manifest(text: &str) -> Result<MarketplaceManifest, PluginError> {
    let invalid = |reason: String| PluginError::Invalid(MARKETPLACE_MANIFEST.to_owned(), reason);
    let mut manifest: MarketplaceManifest =
        serde_json::from_str(text).map_err(|error| invalid(format!("is not valid: {error}")))?;

    super::manifest::validate_name(&manifest.name).map_err(invalid)?;
    if let Some(version) = &manifest.version {
        manifest.version = Some(super::manifest::normalize_version(version).map_err(invalid)?);
    }
    let mut seen = std::collections::BTreeSet::new();
    for entry in &mut manifest.plugins {
        super::manifest::validate_name(&entry.name).map_err(invalid)?;
        if !seen.insert(entry.name.as_str()) {
            return Err(invalid(format!(
                "plugin \"{}\" is listed more than once",
                entry.name
            )));
        }
        if let Some(version) = &entry.version {
            entry.version = Some(super::manifest::normalize_version(version).map_err(invalid)?);
        }
        let declared = match &entry.source {
            Some(PluginSource::Described {
                path: Some(path), ..
            })
            | Some(PluginSource::Relative(path)) => Some(path.as_str()),
            _ => None,
        };
        let escapes = declared.is_some_and(|path| {
            Path::new(path).is_absolute()
                || Path::new(path).components().any(|part| {
                    matches!(
                        part,
                        std::path::Component::ParentDir
                            | std::path::Component::RootDir
                            | std::path::Component::Prefix(_)
                    )
                })
        });
        if escapes {
            return Err(invalid(format!(
                "the source of plugin \"{}\" must stay inside the marketplace",
                entry.name
            )));
        }
    }
    for marketplace in &manifest.allow_cross_marketplace_dependencies_on {
        super::manifest::validate_name(marketplace).map_err(invalid)?;
    }
    Ok(manifest)
}

/// 市场清单在一个目录里的位置。
pub fn marketplace_file(root: &Path) -> PathBuf {
    root.join(super::config::MANIFEST_DIR)
        .join(MARKETPLACE_MANIFEST)
}

/// 读取并解析一个目录里的市场清单。
pub fn read_marketplace(root: &Path) -> Result<MarketplaceManifest, PluginError> {
    let missing = || {
        PluginError::Invalid(
            MARKETPLACE_MANIFEST.to_owned(),
            format!(
                "there is no {}/{} in the marketplace directory",
                super::config::MANIFEST_DIR,
                MARKETPLACE_MANIFEST
            ),
        )
    };
    if !marketplace_file(root).is_file() {
        return Err(missing());
    }
    read_marketplace_file(&marketplace_file(root))
}

/// 读取并解析一个 `marketplace.json` 文件。
fn read_marketplace_file(path: &Path) -> Result<MarketplaceManifest, PluginError> {
    let metadata = std::fs::metadata(path).map_err(|_| {
        PluginError::Invalid(
            MARKETPLACE_MANIFEST.to_owned(),
            "the marketplace manifest cannot be read".to_owned(),
        )
    })?;
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err(PluginError::Invalid(
            MARKETPLACE_MANIFEST.to_owned(),
            "the marketplace manifest is too large".to_owned(),
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|error| {
        PluginError::Invalid(
            MARKETPLACE_MANIFEST.to_owned(),
            format!("the marketplace manifest cannot be read: {}", error.kind()),
        )
    })?;
    parse_marketplace_manifest(&text)
}

/// 添加市场时给出的一个本地来源。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalSource {
    /// 一个目录，其中含有 `.cac-plugin/marketplace.json`。
    Directory {
        /// 市场的根目录。插件条目里的相对路径以它为基准。
        root: PathBuf,
    },
    /// 一个 `marketplace.json` 文件。
    File {
        /// 清单所在目录的上一级（清单位于 `.cac-plugin` 里时），否则是清单
        /// 所在的目录。插件条目里的相对路径以它为基准。
        root: PathBuf,
        /// 清单文件本身。
        file: PathBuf,
    },
}

impl LocalSource {
    /// 市场的根目录。
    pub fn root(&self) -> &Path {
        match self {
            Self::Directory { root } | Self::File { root, .. } => root,
        }
    }

    /// 读取市场的清单。
    pub fn read(&self) -> Result<MarketplaceManifest, PluginError> {
        match self {
            Self::Directory { root } => read_marketplace(root),
            Self::File { file, .. } => read_marketplace_file(file),
        }
    }
}

/// 解析添加市场时给出的来源。本地的路径可以是绝对路径，也可以是相对于 `base`
/// 的路径。远程的来源在这里被拒绝为暂不支持。
pub fn resolve_marketplace_source(
    source: &str,
    base: Option<&Path>,
) -> Result<LocalSource, PluginError> {
    let invalid = |reason: &str| PluginError::Invalid("source".to_owned(), reason.to_owned());
    let source = source.trim();
    if source.is_empty() {
        return Err(invalid("the marketplace source is empty"));
    }
    let is_shorthand = !["./", "../", ".\\", "..\\"]
        .iter()
        .any(|prefix| source.starts_with(prefix))
        && !source.contains(['\\', ':'])
        && source.split('/').count() == 2
        && !source.ends_with('/')
        && base.is_none_or(|base| !base.join(source).exists());
    if is_shorthand {
        return Err(PluginError::Unsupported(format!(
            "\"{source}\" looks like a GitHub repository; remote marketplace sources are not supported yet"
        )));
    }
    if ["http://", "https://", "git@", "ssh://", "npm:", "pip:"]
        .iter()
        .any(|prefix| source.starts_with(prefix))
        || source.contains("://")
    {
        return Err(PluginError::Unsupported(
            "remote marketplace sources are not supported yet".to_owned(),
        ));
    }

    let path = Path::new(source);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.unwrap_or(Path::new(".")).join(path)
    };
    let path = super::config::normalize_path(&path);
    if path.is_dir() {
        if !marketplace_file(&path).is_file() {
            return Err(invalid(
                "the directory does not contain .cac-plugin/marketplace.json",
            ));
        }
        return Ok(LocalSource::Directory { root: path });
    }
    if path.is_file() {
        if path.extension().is_none_or(|extension| extension != "json") {
            return Err(invalid(
                "the marketplace source must be a directory or a JSON file",
            ));
        }
        let parent = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let is_manifest = path
            .file_name()
            .is_some_and(|name| name == MARKETPLACE_MANIFEST)
            && parent
                .file_name()
                .is_some_and(|name| name == super::config::MANIFEST_DIR);
        let root = if is_manifest {
            parent.parent().unwrap_or(Path::new(".")).to_path_buf()
        } else {
            parent
        };
        return Ok(LocalSource::File { root, file: path });
    }
    Err(PluginError::NotFound(format!(
        "marketplace source \"{source}\""
    )))
}

/// 市场条目的源码在市场目录里的位置。条目没有声明来源时是 `plugins/<名称>`。
pub fn local_plugin_path(entry: &MarketplacePluginEntry) -> Result<PathBuf, PluginError> {
    let unsupported = || {
        PluginError::Unsupported(format!(
            "the source of plugin \"{}\" is not a local path; remote plugin sources are not supported yet",
            entry.name
        ))
    };
    match &entry.source {
        None => Ok(PathBuf::from(DEFAULT_PLUGIN_DIR).join(&entry.name)),
        Some(PluginSource::Relative(path)) => Ok(super::config::lexical_path(Path::new(path))),
        Some(PluginSource::Described {
            source,
            path: Some(path),
            ..
        }) if source == DIRECTORY_SOURCE || source == FILE_SOURCE => {
            Ok(super::config::lexical_path(Path::new(path)))
        }
        Some(PluginSource::Described { .. }) => Err(unsupported()),
    }
}

#[cfg(test)]
#[path = "../tests/unit/marketplace/tests.rs"]
mod tests;
