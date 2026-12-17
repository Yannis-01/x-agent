//! 允许目录集合：会话工作目录、原始工作目录和配置里的额外目录；提供“路径是否在允许目录内”的判断。
use crate::contracts::permission::PermissionPathChecker;
use std::path::{Component, Path, PathBuf};

/// 当前会话允许操作的目录集合。
#[derive(Clone, Debug, Default)]
pub struct WorkingDirectories {
    directories: Vec<PathBuf>,
}

impl WorkingDirectories {
    /// 用一组目录创建集合；每个目录先规范化再加入。
    pub fn new<I: IntoIterator<Item = PathBuf>>(directories: I) -> Self {
        Self {
            directories: directories
                .into_iter()
                .map(|d| normalize_path(&d))
                .collect(),
        }
    }

    /// 集合里的全部目录，已经规范化。
    pub fn directories(&self) -> &[PathBuf] {
        &self.directories
    }

    /// 路径相对其所在允许目录的部分；路径不在任何允许目录内时返回 None。
    /// 只有工作目录以下的路径段参与点文件检查，目录本身或其上级目录带点不算。
    pub fn relative_to_working_directory(&self, path: &Path) -> Option<PathBuf> {
        let path = normalize_path(path);
        self.directories
            .iter()
            .filter(|directory| path.starts_with(directory))
            .map(|directory| path.strip_prefix(directory).ok().map(Path::to_path_buf))
            .collect::<Option<Vec<_>>>()
            .and_then(|mut prefixes| {
                prefixes.sort_by_key(|relative| std::cmp::Reverse(relative.components().count()));
                prefixes.into_iter().next()
            })
    }

    /// 判断路径是否在任一允许目录内，按路径段逐段比较，不使用字符串前缀。
    pub fn is_path_in_working_directory(&self, path: &Path) -> bool {
        let path = normalize_path(path);
        self.directories
            .iter()
            .any(|directory| path == *directory || path.starts_with(directory))
    }
}

impl PermissionPathChecker for WorkingDirectories {
    fn is_path_in_working_directory(&self, path: &Path) -> bool {
        WorkingDirectories::is_path_in_working_directory(self, path)
    }
}

/// 规范化路径：能解析符号链接时使用解析结果，否则按路径段去掉 `.` 和 `..`；
/// Windows 下不区分大小写。
// TODO(路径规范化)：目标文件尚不存在时无法解析符号链接，这里只做路径段归一。
pub fn normalize_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let (resolved, suffix) = nearest_existing_ancestor(&absolute);
    let mut resolved = resolved;
    for segment in &suffix {
        resolved.push(segment);
    }
    let mut normalized = PathBuf::new();
    for component in resolved.components() {
        match component {
            Component::CurDir => {}
            // 目标不存在时无法解析真实路径，这里按路径段去掉 ..：回到上一段，没有上一段时保留。
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if cfg!(windows) {
        PathBuf::from(normalized.to_string_lossy().to_lowercase())
    } else {
        normalized
    }
}

/// Resolve the closest existing ancestor, then keep the still-missing tail.
///
/// Windows may hand out an 8.3 short name for an existing directory while the
/// target file does not exist yet. Canonicalizing only the full path would
/// leave that alias in the file path while the configured directory has already
/// been canonicalized, making equal paths compare unequal.
fn nearest_existing_ancestor(path: &Path) -> (PathBuf, Vec<std::ffi::OsString>) {
    let components: Vec<Component> = path.components().collect();
    for index in (0..components.len()).rev() {
        let mut prefix = PathBuf::new();
        for component in &components[..=index] {
            prefix.push(component.as_os_str());
        }
        if let Ok(resolved) = std::fs::canonicalize(&prefix) {
            // Windows canonicalize returns a verbatim path; strip it so it can
            // compare with a path that could not be resolved at all.
            let suffix = components[index + 1..]
                .iter()
                .map(|component| std::ffi::OsString::from(component.as_os_str()))
                .collect();
            return (strip_verbatim_prefix(resolved), suffix);
        }
    }
    (path.to_path_buf(), Vec::new())
}

/// 去掉 Windows 路径的 `\\?\` 前缀；其他平台的路径原样返回。
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        match path.components().next() {
            Some(std::path::Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::VerbatimDisk(disk) | Prefix::Disk(disk) => {
                    let mut rest = PathBuf::from(format!("{}:", disk as char));
                    for component in path.components().skip(1) {
                        rest.push(component.as_os_str());
                    }
                    rest
                }
                Prefix::VerbatimUNC(host, share) | Prefix::UNC(host, share) => {
                    let mut rest = PathBuf::from(r"\\".to_owned());
                    rest.push(host);
                    rest.push(share);
                    for component in path.components().skip(1) {
                        rest.push(component.as_os_str());
                    }
                    rest
                }
                _ => path,
            },
            _ => path,
        }
    }
    #[cfg(not(windows))]
    path
}
