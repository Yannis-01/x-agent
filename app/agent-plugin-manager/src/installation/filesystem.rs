//! 版本目录的有界校验和无覆盖发布。

use super::{ARCHIVE_NAME, InstallationError};
use crate::VerifiedPluginPackage;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const RECEIPT_NAME: &str = "receipt.json";
const PAYLOAD_DIR: &str = "payload";

pub(super) struct PackageLayout<'a> {
    files: BTreeMap<PathBuf, &'a [u8]>,
    directories: BTreeSet<PathBuf>,
    archive: &'a [u8],
}

impl<'a> PackageLayout<'a> {
    pub(super) fn new(
        archive: &'a [u8],
        receipt: &'a [u8],
        package: &'a VerifiedPluginPackage,
    ) -> Result<Self, InstallationError> {
        let mut files = BTreeMap::from([
            (PathBuf::from(ARCHIVE_NAME), archive),
            (PathBuf::from(RECEIPT_NAME), receipt),
        ]);
        let mut directories = BTreeSet::from([PathBuf::new()]);
        for (name, bytes) in package.files() {
            // 安装只消费验证器提供的路径，独立 payload 避免覆盖收据和原始包。
            let path = Path::new(PAYLOAD_DIR).join(name);
            for ancestor in path.ancestors().skip(1) {
                directories.insert(ancestor.to_path_buf());
            }
            files.insert(path, bytes);
        }
        if directories
            .iter()
            .any(|directory| files.contains_key(directory))
        {
            return Err(InstallationError::InvalidInstallation);
        }
        Ok(Self {
            files,
            directories,
            archive,
        })
    }

    pub(super) fn write(&self, staging: &Path) -> io::Result<()> {
        for relative in self
            .directories
            .iter()
            .filter(|path| !path.as_os_str().is_empty())
        {
            fs::create_dir(staging.join(relative))?;
        }
        for (relative, bytes) in &self.files {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(staging.join(relative))?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        // 先同步子目录，让最终原子发布引用的整棵目录树已落盘。
        for relative in self.directories.iter().rev() {
            sync_directory(&staging.join(relative))?;
        }
        Ok(())
    }

    pub(super) fn archive_matches(&self, destination: &Path) -> io::Result<bool> {
        file_matches(&destination.join(ARCHIVE_NAME), self.archive)
    }

    pub(super) fn check(&self, destination: &Path) -> Result<(), InstallationError> {
        // 扫描已签名内容所需的目录，仅允许准确匹配。附加文件也视为损坏。
        for relative in &self.directories {
            let directory = destination.join(relative);
            ensure_directory(&directory).map_err(map_inconsistent_file)?;
            for entry in fs::read_dir(&directory)? {
                let path = relative.join(entry?.file_name());
                if !self.files.contains_key(&path) && !self.directories.contains(&path) {
                    return Err(InstallationError::InvalidInstallation);
                }
            }
        }
        for (relative, bytes) in &self.files {
            if !file_matches(&destination.join(relative), bytes).map_err(map_inconsistent_file)? {
                return Err(InstallationError::InvalidInstallation);
            }
        }
        Ok(())
    }
}

fn map_inconsistent_file(error: io::Error) -> InstallationError {
    if matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::InvalidData
    ) {
        InstallationError::InvalidInstallation
    } else {
        error.into()
    }
}

pub(super) fn ensure_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || is_redirect(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a real directory",
        ));
    }
    Ok(())
}

fn ensure_regular_file(metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_file() || is_redirect(metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular file",
        ));
    }
    Ok(())
}

/// 先排除特殊文件，再用不跟随最终分量链接的打开方式读取实际句柄。
pub(super) fn open_published_file(path: &Path) -> io::Result<File> {
    ensure_regular_file(&fs::symlink_metadata(path)?)?;
    let file = open_without_redirect(path)?;
    ensure_regular_file(&file.metadata()?)?;
    Ok(file)
}

/// 锁文件跨独立安装库句柄复用。现有路径必须是本地普通文件。
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) fn open_mutation_lock(path: &Path) -> io::Result<File> {
    let file = open_mutation_lock_file(path)?;
    file.lock()?;
    Ok(file)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) fn try_open_mutation_lock(path: &Path) -> io::Result<File> {
    try_open_lock(path, File::try_lock)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) fn try_open_shared_mutation_lock(path: &Path) -> io::Result<File> {
    try_open_lock(path, File::try_lock_shared)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn try_open_lock(
    path: &Path,
    lock: impl FnOnce(&File) -> Result<(), std::fs::TryLockError>,
) -> io::Result<File> {
    let file = open_mutation_lock_file(path)?;
    match lock(&file) {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(io::ErrorKind::WouldBlock.into()),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) fn open_mutation_lock_until(path: &Path, stop: &dyn Fn() -> bool) -> io::Result<File> {
    check_mutation_stop(stop)?;
    let file = open_mutation_lock_file(path)?;
    loop {
        check_mutation_stop(stop)?;
        match file.try_lock() {
            Ok(()) => {
                check_mutation_stop(stop)?;
                return Ok(file);
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

pub(super) fn check_mutation_stop(stop: &dyn Fn() -> bool) -> io::Result<()> {
    if stop() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "plugin mutation interrupted before publication",
        ));
    }
    Ok(())
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn open_mutation_lock_file(path: &Path) -> io::Result<File> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure_regular_file(&metadata)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    ensure_regular_file(&file.metadata()?)?;
    Ok(file)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn open_mutation_lock(_: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no native no-follow file lock",
    ))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn open_mutation_lock_until(path: &Path, stop: &dyn Fn() -> bool) -> io::Result<File> {
    check_mutation_stop(stop)?;
    open_mutation_lock(path)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn try_open_mutation_lock(path: &Path) -> io::Result<File> {
    open_mutation_lock(path)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn try_open_shared_mutation_lock(path: &Path) -> io::Result<File> {
    open_mutation_lock(path)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_without_redirect(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags};
    rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(io::Error::from)
}

#[cfg(windows)]
fn open_without_redirect(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn open_without_redirect(_: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no native no-follow file open",
    ))
}

fn is_redirect(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

fn file_matches(path: &Path, expected: &[u8]) -> io::Result<bool> {
    let mut file = open_published_file(path)?;
    if file.metadata()?.len() != expected.len() as u64 {
        return Ok(false);
    }
    let mut buffer = [0_u8; 8192];
    for chunk in expected.chunks(buffer.len()) {
        let part = &mut buffer[..chunk.len()];
        match file.read_exact(part) {
            Ok(()) if part == chunk => {}
            Ok(()) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(file.read(&mut buffer[..1])? == 0)
}

#[cfg(unix)]
pub(super) fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
pub(super) fn sync_directory(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn publish_no_replace(staging: &Path, destination: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, staging, CWD, destination, RenameFlags::NOREPLACE).map_err(io::Error::from)
}

#[cfg(windows)]
pub(super) fn publish_no_replace(staging: &Path, destination: &Path) -> io::Result<()> {
    move_file(staging, destination, 0)
}

#[cfg(windows)]
pub(super) fn publish_replace(staging: &Path, destination: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING;
    move_file(staging, destination, MOVEFILE_REPLACE_EXISTING)
}

#[cfg(not(windows))]
pub(super) fn publish_replace(staging: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(staging, destination)
}

#[cfg(windows)]
fn move_file(staging: &Path, destination: &Path, flags: u32) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }
    let source = wide_path(staging);
    let target = wide_path(destination);
    // 路径以零终止且在调用期间有效，源与目标同卷，无需跨卷复制。
    if unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_WRITE_THROUGH | flags,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn publish_no_replace(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no atomic directory publication primitive",
    ))
}
