use super::{io_error, text};
use core_contracts::fs::{
    FsEntryType, FsError, FsErrorCode, FsStat, FsTarget, FsTargetKey, FsVersion,
};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};

#[cfg(unix)]
use rustix::fs::{AtFlags, Mode, OFlags};
#[cfg(unix)]
use rustix::io::Errno;
#[cfg(windows)]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::{ffi::CString, os::unix::ffi::OsStrExt};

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
        return Err(path_changed());
    }
    Ok(())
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
    #[cfg(windows)]
    path: PathBuf,
}

impl ParentDir {
    pub(crate) fn open(target: &FsTarget) -> Result<Self, FsError> {
        let key = target.key().as_path();
        let name = key
            .file_name()
            .ok_or_else(|| text::not_regular(target))?
            .to_owned();
        let path = key
            .parent()
            .ok_or_else(|| text::not_regular(target))?
            .to_path_buf();
        let dir = open_chain(&path, target)?;
        Ok(Self {
            dir,
            name,
            #[cfg(windows)]
            path,
        })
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
    /// Create a staging entry inside the verified directory.
    pub(crate) fn create(&self, name: &OsStr) -> io::Result<File> {
        let flags = OFlags::RDWR
            .union(OFlags::CREATE)
            .union(OFlags::EXCL)
            .union(OFlags::NOFOLLOW)
            .union(OFlags::CLOEXEC);
        Ok(rustix::fs::openat(
            &self.dir,
            unix_cstring(name)?,
            flags,
            Mode::RUSR.union(Mode::WUSR),
        )?
        .into())
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        Ok(())
    }

    /// Publish the staging entry under the destination name in the same directory.
    pub(crate) fn publish(&self, staged: &OsStr, replace: bool) -> io::Result<()> {
        let staged = unix_cstring(staged)?;
        let name = unix_cstring(&self.name)?;
        if replace {
            rustix::fs::renameat(&self.dir, &staged, &self.dir, &name)?;
        } else {
            rustix::fs::linkat(&self.dir, &staged, &self.dir, &name, AtFlags::empty())?;
        }
        Ok(())
    }

    pub(crate) fn remove(&self, name: &OsStr) -> io::Result<()> {
        rustix::fs::unlinkat(&self.dir, unix_cstring(name)?, AtFlags::empty())?;
        Ok(())
    }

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
fn open_chain(path: &Path, target: &FsTarget) -> Result<File, FsError> {
    let root = rustix::fs::open("/", DIRECTORY_FLAGS, Mode::empty())
        .map_err(|error| directory_error(target, error))?;
    let mut dir = File::from(root);
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => dir = open_component(&dir, name, target)?,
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
fn open_component(dir: &File, name: &OsStr, target: &FsTarget) -> Result<File, FsError> {
    let name =
        unix_cstring(name).map_err(|error| io_error("open", target.display_path(), error))?;
    let mut created = false;
    loop {
        match rustix::fs::openat(dir, &name, DIRECTORY_FLAGS, Mode::empty()) {
            Ok(fd) => return Ok(File::from(fd)),
            Err(Errno::NOENT) if !created => {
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
    }
}

#[cfg(windows)]
impl ParentDir {
    pub(crate) fn create(&self, name: &OsStr) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
        use windows_sys::Win32::Storage::FileSystem::DELETE;

        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            // Publication renames through this handle, which needs delete access.
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .open(self.path.join(name))
    }

    /// Confirm the path still names the directory held open before the staged entry was created.
    pub(crate) fn verify(&self) -> io::Result<()> {
        let fresh = open_directory(&self.path)?;
        if identity(&fresh)? != identity(&self.dir)? {
            return Err(io::Error::new(io::ErrorKind::Other, Redirected));
        }
        Ok(())
    }

    /// Rename the staged file into the verified directory through its handle.
    pub(crate) fn publish(&self, staged: &File, replace: bool) -> io::Result<()> {
        use std::{
            mem::{offset_of, size_of},
            os::windows::{ffi::OsStrExt, io::AsRawHandle},
        };
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle,
        };

        let name: Vec<u16> = self.name.encode_wide().collect();
        let name_bytes = u32::try_from(name.len() * 2)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file name too long"))?;
        let header = offset_of!(FILE_RENAME_INFO, FileName) as u32;
        let size = header + name_bytes + 2;
        // The buffer is word aligned for FILE_RENAME_INFO and holds the name plus NUL.
        let mut buffer = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        // SAFETY: the buffer covers the struct and FileNameLength bytes after it.
        let result = unsafe {
            let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
            (*info).Anonymous.ReplaceIfExists = replace;
            (*info).RootDirectory = self.dir.as_raw_handle();
            (*info).FileNameLength = name_bytes;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                buffer
                    .as_mut_ptr()
                    .cast::<u8>()
                    .add(header as usize)
                    .cast::<u16>(),
                name.len(),
            );
            SetFileInformationByHandle(
                staged.as_raw_handle(),
                FileRenameInfo,
                buffer.as_ptr().cast(),
                size,
            )
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn remove(&self, name: &OsStr) -> io::Result<()> {
        fs::remove_file(self.path.join(name))
    }

    fn stat_child(&self) -> io::Result<Option<FsStat>> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };

        let child = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.path.join(&self.name));
        match child {
            Ok(file) => stat_file(&file).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

#[cfg(windows)]
fn open_chain(path: &Path, target: &FsTarget) -> Result<File, FsError> {
    let mut current = PathBuf::new();
    let mut dir = None;
    for component in path.components() {
        let prefix_only = matches!(component, Component::Prefix(_));
        match component {
            Component::Prefix(_) | Component::RootDir => current.push(component.as_os_str()),
            Component::Normal(name) => current.push(name),
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(FsError::new(
                    FsErrorCode::NotFound,
                    "file path must be canonical",
                ));
            }
        }
        if !prefix_only {
            dir = Some(open_directory(&current).map_err(|error| directory_error(target, error))?);
        }
    }
    dir.ok_or_else(|| text::not_regular(target))
}

/// Open a directory without following a reparse point at its name.
#[cfg(windows)]
fn open_directory(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // A missing level is created inside the verified parent only.
            fs::create_dir(path)?;
            options.open(path)?
        }
        Err(error) => return Err(error),
    };
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(io::ErrorKind::Other, Redirected));
    }
    Ok(file)
}

#[cfg(windows)]
fn directory_error(target: &FsTarget, error: io::Error) -> FsError {
    if error
        .get_ref()
        .is_some_and(|inner| inner.is::<Redirected>())
    {
        return path_changed();
    }
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => path_changed(),
        _ => io_error("open", target.display_path(), error),
    }
}

/// A component of the directory path is now a reparse point or another directory.
#[cfg(windows)]
#[derive(Debug)]
struct Redirected;

#[cfg(windows)]
impl std::fmt::Display for Redirected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("directory path was redirected")
    }
}

#[cfg(windows)]
impl std::error::Error for Redirected {}

#[cfg(windows)]
fn identity(file: &File) -> io::Result<(u32, u32, u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The live directory handle and the fixed-size result buffer are owned by this call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

#[cfg(unix)]
fn stat_path(path: &Path) -> io::Result<FsStat> {
    Ok(stat_unix(&fs::metadata(path)?))
}

#[cfg(windows)]
fn stat_path(path: &Path) -> io::Result<FsStat> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    let file = OpenOptions::new()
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

#[cfg(all(test, unix))]
#[path = "../../tests/unit/file_system/path.rs"]
mod tests;
