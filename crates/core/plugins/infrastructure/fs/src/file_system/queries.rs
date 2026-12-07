use super::{check_cancelled, io_error, path, text};
use core_contracts::CancellationToken;
use fs_contracts::{
    FsDirEntry, FsEntryType, FsError, FsErrorCode, FsPathStat, FsPathType, FsStat, FsTarget,
    FsTargetKey,
};
use std::{
    fs, io,
    io::{Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
};

pub(crate) fn host_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            other => result.push(other.as_os_str()),
        }
    }
    Some(result)
}

pub(crate) fn lstat(path: &Path, cwd: &Path) -> Result<Option<FsPathStat>, FsError> {
    let display = path::display_path(path, cwd)?;
    let (metadata, info) = match nofollow_stat(&display) {
        Ok(pair) => pair,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(io_error("lstat", &display, error)),
    };
    let kind = if metadata.file_type().is_symlink() {
        FsPathType::Symlink
    } else {
        match info.kind {
            FsEntryType::File => FsPathType::File,
            FsEntryType::Directory => FsPathType::Directory,
            FsEntryType::Other => FsPathType::Other,
        }
    };
    Ok(Some(FsPathStat {
        kind,
        version: info.version,
        size: Some(info.size),
    }))
}

#[cfg(unix)]
fn nofollow_stat(path: &Path) -> io::Result<(fs::Metadata, FsStat)> {
    let metadata = fs::symlink_metadata(path)?;
    let info = path::stat_unix(&metadata);
    Ok((metadata, info))
}

#[cfg(windows)]
fn nofollow_stat(path: &Path) -> io::Result<(fs::Metadata, FsStat)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    Ok((file.metadata()?, path::stat_file(&file)?))
}

pub(crate) fn list_dir(
    target: &FsTarget,
    signal: &CancellationToken,
) -> Result<Vec<FsDirEntry>, FsError> {
    let display = target.display_path();
    let items = fs::read_dir(target.key().as_path()).map_err(|error| {
        if error.kind() == io::ErrorKind::NotADirectory {
            FsError::with_cause(
                FsErrorCode::NotDirectory,
                "target is not a directory",
                error,
            )
        } else {
            io_error("list directory", display, error)
        }
    })?;
    let mut result = Vec::new();
    for item in items {
        check_cancelled(signal)?;
        let name = item
            .map_err(|error| io_error("list directory", display, error))?
            .file_name();
        let listed_path = target.key().as_path().join(&name);
        let child_display = display.join(&name);
        let (key, info) = match path::resolve_dir_entry(&listed_path) {
            Ok((key, stat)) => (key, Some(stat)),
            Err(error) if unresolved_entry(&error) => (FsTargetKey::new(listed_path), None),
            Err(error) => return Err(io_error("resolve directory entry", &child_display, error)),
        };
        result.push(FsDirEntry {
            name,
            kind: info.as_ref().map_or(FsEntryType::Other, |stat| stat.kind),
            size: info
                .as_ref()
                .filter(|stat| stat.kind == FsEntryType::File)
                .map(|stat| stat.size),
            version: info.map(|stat| stat.version),
            target: FsTarget::new(key, child_display),
        });
    }
    result.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    check_cancelled(signal)?;
    Ok(result)
}

fn unresolved_entry(error: &io::Error) -> bool {
    #[cfg(unix)]
    let loop_error = rustix::io::Errno::LOOP.raw_os_error();
    #[cfg(windows)]
    let loop_error = windows_sys::Win32::Foundation::ERROR_CANT_RESOLVE_FILENAME as i32;
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    ) || error.raw_os_error() == Some(loop_error)
}

pub(crate) fn read_byte_range(
    target: &FsTarget,
    offset: u64,
    length: u64,
    signal: &CancellationToken,
) -> Result<Vec<u8>, FsError> {
    let (mut file, info) = text::open_regular(target)?;
    if length >= isize::MAX as u64 || offset.checked_add(length).is_none() {
        return Err(FsError::new(FsErrorCode::TooLarge, "invalid byte window"));
    }
    if length == 0 || offset >= info.size {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| io_error("seek", target.display_path(), error))?;
    let mut reader = file.take(length);
    let mut result = Vec::new();
    let mut chunk = [0u8; text::CHUNK_BYTES];
    loop {
        check_cancelled(signal)?;
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(result),
            Ok(size) => {
                result.try_reserve(size).map_err(|error| {
                    FsError::with_cause(FsErrorCode::TooLarge, "cannot allocate byte window", error)
                })?;
                result.extend_from_slice(&chunk[..size]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_error("read", target.display_path(), error)),
        }
    }
}
