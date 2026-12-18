use super::{io_error, text};
#[cfg(unix)]
use fs_contracts::fs::FsVersion;
use fs_contracts::fs::{FsEntryType, FsError, FsErrorCode, FsStat, FsTarget, FsTargetKey};
use std::{
    ffi::OsString,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use rustix::fs::{AtFlags, Mode, OFlags};
#[cfg(unix)]
use rustix::io::Errno;
#[cfg(unix)]
use std::{
    ffi::{CString, OsStr},
    os::unix::ffi::OsStrExt,
    path::Component,
};

#[cfg(unix)]
mod unix_stage;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
use windows::{open_chain, stat_path};
#[cfg(windows)]
pub(super) use windows::{stat_file, stat_with_permissions};

pub(crate) fn resolve(path: &Path, cwd: &Path) -> Result<FsTarget, FsError> {
    let display = display_path(path, cwd)?;
    let physical =
        resolve_physical(&display).map_err(|error| io_error("resolve", &display, error))?;
    Ok(FsTarget::new(FsTargetKey::new(physical), display))
}

pub(super) fn resolve_dir_entry(path: &Path) -> io::Result<(FsTargetKey, FsStat)> {
    let physical = fs::canonicalize(path)?;
    let stat = stat_path(&physical)?;
    Ok((FsTargetKey::new(physical), stat))
}

pub(super) fn display_path(path: &Path, cwd: &Path) -> Result<PathBuf, FsError> {
    if path.as_os_str().is_empty() || path.to_str().is_some_and(|s| s.trim().is_empty()) {
        return Err(FsError::new(
            FsErrorCode::NotFound,
            "file path must be nonempty",
        ));
    }
    let display = if let Ok(rest) = path.strip_prefix("~") {
        let home = std::env::home_dir()
            .ok_or_else(|| FsError::new(FsErrorCode::NotFound, "home directory is unavailable"))?;
        home.join(rest)
    } else {
        anchor(path, cwd)?
    };
    if !display.is_absolute() {
        return Err(FsError::new(
            FsErrorCode::NotFound,
            "file path requires an absolute working directory",
        ));
    }
    Ok(display)
}

#[cfg(not(windows))]
fn anchor(path: &Path, cwd: &Path) -> Result<PathBuf, FsError> {
    Ok(cwd.join(path))
}

#[cfg(windows)]
fn anchor(path: &Path, cwd: &Path) -> Result<PathBuf, FsError> {
    use std::path::{Component, Prefix};
    // A drive-relative path uses the explicit working directory on that drive.
    let disk = |p: &Path| match p.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => Some(drive.to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    };
    let mut parts = path.components();
    let anchored = if !path.has_root() && disk(path).is_some() && disk(path) == disk(cwd) {
        parts.next();
        cwd.join(parts.as_path())
    } else {
        cwd.join(path)
    };
    std::path::absolute(&anchored).map_err(|error| io_error("resolve", &anchored, error))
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
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(io_error("stat", target.display_path(), error)),
    }
}

pub(super) fn check_identity(target: &FsTarget) -> Result<(), FsError> {
    let fresh = resolve(target.display_path(), Path::new(""))?;
    if fresh.key() != target.key() {
        return Err(path_changed());
    }
    Ok(())
}

pub(super) fn stale_if_missing(error: FsError) -> FsError {
    if error.code == FsErrorCode::NotFound {
        path_changed()
    } else {
        error
    }
}

fn path_changed() -> FsError {
    FsError::new(
        FsErrorCode::StaleVersion,
        "file path has changed, resolve it again",
    )
}

/// The directory that holds the destination, reached from the root without
/// following links. Staging and publication are relative to this directory, so a
/// later redirect of the path cannot move the write outside the verified location.
pub(crate) struct ParentDir {
    dir: File,
    name: OsString,
}

impl ParentDir {
    pub(crate) fn open(target: &FsTarget) -> Result<Self, FsError> {
        Self::open_parent(target, true)
    }

    pub(super) fn open_existing(target: &FsTarget) -> Result<Self, FsError> {
        Self::open_parent(target, false)
    }

    fn open_parent(target: &FsTarget, create: bool) -> Result<Self, FsError> {
        let key = target.key().as_path();
        let name = key
            .file_name()
            .ok_or_else(|| text::not_regular(target))?
            .to_owned();
        let path = key.parent().ok_or_else(|| text::not_regular(target))?;
        let dir = open_chain(path, target, create)?;
        Ok(Self { dir, name })
    }

    /// Serialize cooperating publishers on the existing file, never the directory.
    /// Verification after acquisition detects a rename between opening and locking.
    #[cfg(unix)]
    pub(crate) fn lock_for_publish(&self, target: &FsTarget) -> Result<File, FsError> {
        let opened: io::Result<File> = rustix::fs::openat(
            &self.dir,
            self.name.as_os_str(),
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(io::Error::from);
        let file = opened.map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                path_changed()
            } else {
                io_error("open", target.display_path(), error)
            }
        })?;
        if !file
            .metadata()
            .map_err(|e| io_error("stat", target.display_path(), e))?
            .is_file()
        {
            return Err(path_changed());
        }
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(fs::TryLockError::WouldBlock) => Err(FsError::new(
                FsErrorCode::StaleVersion,
                "another process is changing this file, reread it before retrying",
            )),
            Err(fs::TryLockError::Error(error)) => {
                Err(io_error("lock", target.display_path(), error))
            }
        }
    }

    /// Stat the destination without following a link placed at its name.
    pub(crate) fn stat(&self, target: &FsTarget) -> Result<Option<FsStat>, FsError> {
        match self.stat_child() {
            Ok(Some(info)) if info.kind != FsEntryType::File => Err(text::not_regular(target)),
            Ok(info) => Ok(info),
            Err(error) => Err(io_error("stat", target.display_path(), error)),
        }
    }
}

#[cfg(unix)]
impl ParentDir {
    fn stat_child(&self) -> io::Result<Option<FsStat>> {
        match rustix::fs::statat(
            &self.dir,
            unix_cstring(&self.name)?,
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(info) => Ok(Some(stat_raw(&info))),
            Err(Errno::NOENT) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(unix)]
const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[cfg(unix)]
fn open_chain(path: &Path, target: &FsTarget, create: bool) -> Result<File, FsError> {
    let root = rustix::fs::open("/", DIRECTORY_FLAGS, Mode::empty())
        .map_err(|error| directory_error(target, error))?;
    let mut dir = File::from(root);
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => dir = open_component(&dir, name, target, create)?,
            Component::Prefix(_) | Component::ParentDir => {
                return Err(FsError::new(
                    FsErrorCode::NotFound,
                    "file path must be canonical",
                ));
            }
        }
    }
    Ok(dir)
}

#[cfg(unix)]
fn open_component(
    dir: &File,
    name: &OsStr,
    target: &FsTarget,
    create: bool,
) -> Result<File, FsError> {
    let name =
        unix_cstring(name).map_err(|error| io_error("open", target.display_path(), error))?;
    let mut created = false;
    loop {
        match rustix::fs::openat(dir, &name, DIRECTORY_FLAGS, Mode::empty()) {
            Ok(fd) => return Ok(File::from(fd)),
            Err(Errno::NOENT) if create && !created => {
                // A missing level is created inside the verified parent only.
                created = true;
                match rustix::fs::mkdirat(
                    dir,
                    &name,
                    Mode::RWXU.union(Mode::RWXG).union(Mode::RWXO),
                ) {
                    Ok(()) => {}
                    Err(Errno::EXIST) => {}
                    Err(error) => return Err(directory_error(target, error)),
                }
            }
            Err(error) => return Err(directory_error(target, error)),
        }
    }
}

#[cfg(unix)]
fn directory_error(target: &FsTarget, error: Errno) -> FsError {
    match error {
        Errno::NOENT | Errno::NOTDIR | Errno::LOOP => path_changed(),
        _ => io_error("open", target.display_path(), io::Error::from(error)),
    }
}

#[cfg(unix)]
fn unix_cstring(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
}

/// Build the same version token as [`stat_unix`] from a directory-relative stat.
#[cfg(unix)]
// Field widths differ between macOS and Linux, so every field is widened explicitly.
#[allow(clippy::unnecessary_cast)]
fn stat_raw(info: &rustix::fs::Stat) -> FsStat {
    let kind = match rustix::fs::FileType::from_raw_mode(info.st_mode) {
        rustix::fs::FileType::RegularFile => FsEntryType::File,
        rustix::fs::FileType::Directory => FsEntryType::Directory,
        _ => FsEntryType::Other,
    };
    FsStat {
        version: version(
            info.st_dev as u64,
            info.st_ino as u64,
            info.st_size as u64,
            info.st_mtime as i64,
            info.st_mtime_nsec as i64,
            info.st_ctime as i64,
            info.st_ctime_nsec as i64,
        ),
        kind,
        size: info.st_size as u64,
        modified: modified_time(info.st_mtime as i64, info.st_mtime_nsec as i64),
    }
}

#[cfg(unix)]
pub(super) fn stat_with_permissions(path: &Path) -> io::Result<(FsStat, fs::Permissions)> {
    let metadata = fs::symlink_metadata(path)?;
    Ok((stat_unix(&metadata), metadata.permissions()))
}

#[cfg(unix)]
fn stat_path(path: &Path) -> io::Result<FsStat> {
    Ok(stat_unix(&fs::metadata(path)?))
}

#[cfg(unix)]
pub(super) fn stat_file(file: &fs::File) -> io::Result<FsStat> {
    Ok(stat_unix(&file.metadata()?))
}

#[cfg(unix)]
pub(super) fn stat_unix(metadata: &fs::Metadata) -> FsStat {
    use std::os::unix::fs::MetadataExt;
    let version = version(
        metadata.dev(),
        metadata.ino(),
        metadata.size(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    );
    stat_with_version(metadata, version)
}

/// Opaque version of a file on Unix, shared by path and handle based stats.
#[cfg(unix)]
fn version(
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
) -> FsVersion {
    FsVersion::new(format!(
        "{dev}:{ino}:{size}:{mtime}.{mtime_nsec:09}:{ctime}.{ctime_nsec:09}"
    ))
}

#[cfg(unix)]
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
        modified: metadata.modified().ok(),
    }
}

/// Convert an OS timestamp without panicking on unsupported host clock ranges.
fn modified_time(seconds: i64, nanoseconds: i64) -> Option<SystemTime> {
    let nanoseconds = u32::try_from(nanoseconds)
        .ok()
        .filter(|value| *value < 1_000_000_000)?;
    let whole = if seconds < 0 {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))?
    } else {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))?
    };
    whole.checked_add(Duration::from_nanos(u64::from(nanoseconds)))
}

#[cfg(test)]
#[path = "../../tests/unit/file_system/path.rs"]
mod tests;
