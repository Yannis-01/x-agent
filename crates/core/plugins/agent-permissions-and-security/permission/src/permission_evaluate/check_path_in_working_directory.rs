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
    // Windows 下 canonicalize 会带上 `\\?\` 前缀，而无法解析的路径没有这个前缀，比较时会不相等，
    // 所以统一去掉前缀（UNC 路径还原成 `\\host\share`）。
    let resolved = strip_verbatim_prefix(std::fs::canonicalize(&absolute).unwrap_or(absolute));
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
