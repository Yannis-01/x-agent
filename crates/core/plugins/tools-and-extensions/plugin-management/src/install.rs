//! 缓存目录里的文件操作：复制插件源码、删除目录和孤儿标记。
//!
//! 卸载或者更新插件时不直接删除旧版本的目录：可能有请求还在读取它。目录先被
//! 做上孤儿标记，过了保留期之后才删除；如果这期间又被安装，去掉标记即可。

use plugin_management_contracts::PluginError;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 孤儿标记的文件名，内容是做标记的时间（Unix 秒数）。
pub const ORPHAN_MARKER: &str = ".orphaned";
/// 孤儿目录的保留期，与设计中的清理周期一致。
pub const ORPHAN_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// 复制时跳过的目录：版本库的元数据与插件的内容无关，而且可能很大。
const SKIPPED_DIRECTORIES: &[&str] = &[".git"];
/// 复制时允许的最大层数、文件数和总字节数，超出时拒绝，避免失控的复制。
const MAX_DEPTH: usize = 32;
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

fn unavailable(what: &str, error: &io::Error) -> PluginError {
    PluginError::Unavailable(format!("{what} failed: {}", error.kind()))
}

fn copy_tree_inner(
    from: &Path,
    to: &Path,
    depth: usize,
    budget: &mut (usize, u64),
) -> Result<(), PluginError> {
    if depth > MAX_DEPTH {
        return Err(PluginError::Invalid(
            "source".to_owned(),
            "the plugin source is nested too deeply".to_owned(),
        ));
    }
    fs::create_dir_all(to).map_err(|error| unavailable("copying the plugin source", &error))?;
    let entries =
        fs::read_dir(from).map_err(|error| unavailable("copying the plugin source", &error))?;
    for entry in entries {
        let entry = entry.map_err(|error| unavailable("copying the plugin source", &error))?;
        let kind = entry
            .file_type()
            .map_err(|error| unavailable("copying the plugin source", &error))?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        // 不跟随符号链接：它可能指向插件目录之外。
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            if SKIPPED_DIRECTORIES
                .iter()
                .any(|name| entry.file_name() == *name)
            {
                continue;
            }
            copy_tree_inner(&source, &target, depth + 1, budget)?;
        } else if kind.is_file() {
            budget.0 += 1;
            let size = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            budget.1 += size;
            if budget.0 > MAX_FILES || budget.1 > MAX_BYTES {
                return Err(PluginError::Invalid(
                    "source".to_owned(),
                    "the plugin source is too large".to_owned(),
                ));
            }
            fs::copy(&source, &target)
                .map_err(|error| unavailable("copying the plugin source", &error))?;
        }
    }
    Ok(())
}

/// 把一个目录完整地复制到另一个位置。目标目录应当事先不存在。
pub fn copy_tree(from: &Path, to: &Path) -> Result<(), PluginError> {
    copy_tree_inner(from, to, 0, &mut (0, 0))
}

/// 递归删除一个目录。目录不存在时视为成功。
pub fn remove_tree(path: &Path) -> Result<(), PluginError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(unavailable("removing a cached directory", &error)),
    }
}

/// 把 `from` 复制到 `destination`。先复制到同一上级目录下的临时目录，全部成功
/// 后再替换 `destination`：原来的目录先挪开，新目录改名到位之后再删除旧目录，
/// 中途失败不会留下只复制了一半的目录，也不会丢失原来的目录。
pub fn stage_tree(from: &Path, destination: &Path) -> Result<(), PluginError> {
    let parent = destination.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|error| unavailable("preparing the cache", &error))?;
    let staging = tempfile::TempDir::new_in(parent)
        .map_err(|error| unavailable("preparing the cache", &error))?;
    let staged = staging.path().join("content");
    copy_tree(from, &staged)?;
    let previous = if destination.exists() {
        let previous = tempfile::TempDir::new_in(parent)
            .map_err(|error| unavailable("preparing the cache", &error))?;
        let moved = previous.path().join("previous");
        fs::rename(destination, &moved)
            .map_err(|error| unavailable("replacing a cached plugin", &error))?;
        Some((previous, moved))
    } else {
        None
    };
    // 新目录改名失败时把原来的目录放回去。成功时 `previous` 在本函数结束时
    // 被删除，连同其中的旧目录。
    if let Err(error) = fs::rename(&staged, destination) {
        if let Some((_, moved)) = &previous {
            let _ = fs::rename(moved, destination);
        }
        return Err(unavailable("publishing the cached plugin", &error));
    }
    Ok(())
}

/// 给一个不再被任何安装使用的版本目录做孤儿标记。已经有标记时保持原标记。
pub fn mark_orphan(version_dir: &Path) -> Result<(), PluginError> {
    let marker = version_dir.join(ORPHAN_MARKER);
    if marker.exists() {
        return Ok(());
    }
    let seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    fs::write(&marker, seconds.to_string())
        .map_err(|error| unavailable("marking a cached version", &error))
}

/// 去掉版本目录上的孤儿标记，表示它重新被使用。
pub fn clear_orphan_marker(version_dir: &Path) -> Result<(), PluginError> {
    let marker = version_dir.join(ORPHAN_MARKER);
    match fs::remove_file(marker) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(unavailable("updating a cached version", &error)),
    }
}

/// 一个版本目录是否带着超过保留期的孤儿标记。
pub fn is_expired_orphan(version_dir: &Path, now: SystemTime) -> bool {
    let Ok(text) = fs::read_to_string(version_dir.join(ORPHAN_MARKER)) else {
        return false;
    };
    let Ok(seconds) = text.trim().parse::<u64>() else {
        // 标记的内容无法识别时按最早的保留期起点处理，下次整理时删除。
        return true;
    };
    let marked = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    now.duration_since(marked)
        .is_ok_and(|age| age >= ORPHAN_RETENTION)
}

/// 整理插件缓存：给没有安装记录的版本目录做孤儿标记，删除标记已经超过保留
/// 期的目录。`in_use` 判断一个版本目录是否仍被使用。
pub fn sweep_orphans(cache_dir: &Path, in_use: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let now = SystemTime::now();
    let Ok(marketplaces) = fs::read_dir(cache_dir) else {
        return removed;
    };
    for marketplace in marketplaces.flatten() {
        let Ok(plugins) = fs::read_dir(marketplace.path()) else {
            continue;
        };
        for plugin in plugins.flatten() {
            let Ok(versions) = fs::read_dir(plugin.path()) else {
                continue;
            };
            for version in versions.flatten() {
                let path = version.path();
                if !path.is_dir() || in_use(&path) {
                    let _ = clear_orphan_marker(&path);
                    continue;
                }
                if is_expired_orphan(&path, now) {
                    if remove_tree(&path).is_ok() {
                        removed.push(path);
                    }
                } else if mark_orphan(&path).is_err() {
                    agent_telemetry::event!(Warn, "a cached plugin version could not be marked");
                    tracing::warn!(
                        { "error.type" = "orphan_marker" },
                        "a cached plugin version could not be marked"
                    );
                }
            }
        }
    }
    removed
}

#[cfg(test)]
#[path = "../tests/unit/install/tests.rs"]
mod tests;
