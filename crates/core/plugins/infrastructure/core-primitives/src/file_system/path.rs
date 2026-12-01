use super::io_error;
use core_contracts::fs::{
    FsEntryType, FsError, FsErrorCode, FsStat, FsTarget, FsTargetKey, FsVersion,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) fn resolve(path: &Path, cwd: &Path) -> Result<FsTarget, FsError> {
    if path.as_os_str().is_empty() || path.to_str().is_some_and(|path| path.trim().is_empty()) {
        return Err(FsError::new(
            FsErrorCode::NotFound,
            "file path must be nonempty",
        ));
    }
    let display = cwd.join(path);
    if !display.is_absolute() {
        return Err(FsError::new(
            FsErrorCode::NotFound,
            "file path requires an absolute working directory",
        ));
    }
    let physical =
        resolve_physical(&display).map_err(|error| io_error("resolve", &display, error))?;
    Ok(FsTarget::new(FsTargetKey::new(physical), display))
}

/// Resolve through existing directories before appending a missing suffix.
fn resolve_physical(path: &Path) -> io::Result<PathBuf> {
    let mut ancestor = path;
    let mut missing = Vec::new();
    loop {
        match fs::canonicalize(ancestor) {
            Ok(mut resolved) => {
                if !missing.is_empty() && !fs::metadata(&resolved)?.is_dir() {
                    return Err(io::Error::from(io::ErrorKind::NotADirectory));
                }
                resolved.extend(missing.into_iter().rev());
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A dangling link or a missing parent traversal has no stable target.
                match fs::symlink_metadata(ancestor) {
                    Ok(_) => return Err(error),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                let name = ancestor.file_name().ok_or(error)?;
                missing.push(name);
                ancestor = ancestor.parent().expect("a file name has a parent");
            }
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn stat(target: &FsTarget) -> Result<Option<FsStat>, FsError> {
    match stat_path(target.key().as_path()) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error("stat", target.display_path(), error)),
    }
}

pub(super) fn check_identity(target: &FsTarget) -> Result<(), FsError> {
    let fresh = resolve(target.display_path(), Path::new(""))?;
    if fresh.key() != target.key() {
        return Err(FsError::new(
            FsErrorCode::StaleVersion,
            "file path has changed, resolve it again",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn stat_path(path: &Path) -> io::Result<FsStat> {
    Ok(stat_unix(&fs::metadata(path)?))
}

#[cfg(windows)]
fn stat_path(path: &Path) -> io::Result<FsStat> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    stat_file(&file)
}

#[cfg(unix)]
pub(super) fn stat_file(file: &fs::File) -> io::Result<FsStat> {
    Ok(stat_unix(&file.metadata()?))
}

#[cfg(unix)]
fn stat_unix(metadata: &fs::Metadata) -> FsStat {
    use std::os::unix::fs::MetadataExt;
    let version = FsVersion::new(format!(
        "{}:{}:{}:{}.{:09}:{}.{:09}",
        metadata.dev(),
        metadata.ino(),
        metadata.size(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec()
    ));
    stat_with_version(metadata, version)
}

#[cfg(windows)]
pub(super) fn stat_file(file: &fs::File) -> io::Result<FsStat> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let metadata = file.metadata()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The live file handle and the fixed-size result buffer are owned by this call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let version = FsVersion::new(format!(
        "{}:{}:{}:{}:{}:{}",
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
        metadata.len(),
        info.ftLastWriteTime.dwHighDateTime,
        info.ftLastWriteTime.dwLowDateTime
    ));
    Ok(stat_with_version(&metadata, version))
}

fn stat_with_version(metadata: &fs::Metadata, version: FsVersion) -> FsStat {
    let kind = if metadata.is_file() {
        FsEntryType::File
    } else if metadata.is_dir() {
        FsEntryType::Directory
    } else {
        FsEntryType::Other
    };
    FsStat {
        version,
        kind,
        size: metadata.len(),
    }
}
