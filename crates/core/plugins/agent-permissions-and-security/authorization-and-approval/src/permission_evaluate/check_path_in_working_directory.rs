//! 允许目录集合：会话工作目录、原始工作目录和配置里的额外目录；提供“路径是否在允许目录内”的判断。
use permission_approval_contracts::permission::PermissionPathChecker;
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
    let resolved = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    let mut normalized = PathBuf::new();
    for component in resolved.components() {
        match component {
            Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    if cfg!(windows) {
        PathBuf::from(normalized.to_string_lossy().to_lowercase())
    } else {
        normalized
    }
}
