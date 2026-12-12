//! Workspace 根目录的规范化。

use crate::workspace::WorkspaceError;
use std::path::{Path, PathBuf};

/// 规范化 Workspace 根目录：路径必须是现存目录，解析符号链接后去掉 Windows 的
/// verbatim 前缀，得到可持久化、可比较的绝对路径。
pub(crate) fn canonical_root(path: &Path) -> Result<PathBuf, WorkspaceError> {
    if !path.is_dir() {
        return Err(WorkspaceError::NotDirectory);
    }
    let resolved = std::fs::canonicalize(path).map_err(|_| WorkspaceError::UnresolvablePath)?;
    Ok(without_verbatim_prefix(resolved))
}

/// 去掉 Windows 规范路径的 `\\?\` 与 `\\?\UNC\` 前缀；其他平台原样返回。
pub(crate) fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    text.strip_prefix(r"\\?\").map_or(path, PathBuf::from)
}

#[cfg(test)]
#[path = "../tests/unit/path/mod.rs"]
mod tests;
