//! 私有账本和初始化见证的本机文件边界。

use super::{conflict, invalid_data, valid_digest};
use crate::service::{
    backup_catalog::{plain_directory, require_regular},
    status_file::{sync_private_file_parent, write_private_file},
};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    path::{Component, Path, PathBuf, Prefix},
};

const FILE_NAME: &str = "builtin-persistence.json";
pub(super) const WITNESS_NAME: &str = "builtin-persistence.initialized";
const WITNESS_BODY: &[u8] = b"codeagent.builtin-persistence.v1";
const REATTACHMENT_WITNESS_NAME: &str = "builtin-persistence-reattached.sha256";
const DIGEST_FILE_BYTES: usize = 65;
const MAX_FILE_BYTES: usize = 1024 * 1024;

pub(super) struct LedgerFiles {
    directory: PathBuf,
}

impl LedgerFiles {
    pub(super) fn new(data_dir: &Path) -> Self {
        Self {
            directory: data_dir.to_owned(),
        }
    }

    pub(super) fn path(&self) -> PathBuf {
        self.directory.join(FILE_NAME)
    }

    pub(super) fn read(&self) -> io::Result<(bool, Option<Vec<u8>>)> {
        check_directory(&self.directory)?;
        let witnessed = self.read_witness()?;
        let bytes = read_private(&self.path(), MAX_FILE_BYTES)?;
        Ok((witnessed, bytes))
    }

    pub(super) fn write(&self, contents: &[u8]) -> io::Result<()> {
        if contents.len() >= MAX_FILE_BYTES {
            return Err(conflict());
        }
        check_directory(&self.directory)?;
        write_private_file(&self.path(), ".builtin-persistence-", contents)
    }

    pub(super) fn sync(&self) -> io::Result<()> {
        sync_private_file_parent(&self.path())
    }

    pub(super) fn read_reattachment_witness(&self) -> io::Result<Option<String>> {
        let path = self.directory.join(REATTACHMENT_WITNESS_NAME);
        let Some(bytes) = read_private(&path, DIGEST_FILE_BYTES)? else {
            return Ok(None);
        };
        bytes
            .strip_suffix(b"\n")
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .filter(|digest| valid_digest(digest))
            .map(|digest| Some(digest.to_owned()))
            .ok_or_else(invalid_data)
    }

    pub(super) fn publish_reattachment_witness(&self, digest: &str) -> io::Result<()> {
        check_directory(&self.directory)?;
        write_private_file(
            &self.directory.join(REATTACHMENT_WITNESS_NAME),
            ".builtin-persistence-reattached-",
            digest.as_bytes(),
        )
    }

    pub(super) fn ensure_witness(&self) -> io::Result<()> {
        check_directory(&self.directory)?;
        let path = self.directory.join(WITNESS_NAME);
        if self.read_witness()? {
            // 重放可能接到上次已原子改名但未完成目录同步的见证。
            sync_private_file_parent(&path)
        } else {
            write_private_file(&path, ".builtin-persistence-init-", WITNESS_BODY)
        }
    }

    fn read_witness(&self) -> io::Result<bool> {
        let path = self.directory.join(WITNESS_NAME);
        match read_private(&path, WITNESS_BODY.len() + 1)? {
            None => Ok(false),
            Some(bytes) if bytes.strip_suffix(b"\n") == Some(WITNESS_BODY) => Ok(true),
            Some(_) => Err(invalid_data()),
        }
    }
}

fn check_directory(directory: &Path) -> io::Result<()> {
    if directory.as_os_str().is_empty() {
        return Err(invalid_data());
    }
    let mut prefix = PathBuf::new();
    for component in directory.components() {
        match component {
            Component::ParentDir => return Err(invalid_data()),
            Component::Prefix(drive) => {
                if !directory.is_absolute()
                    || !matches!(drive.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
                {
                    return Err(invalid_data());
                }
                prefix.push(component.as_os_str());
                continue;
            }
            _ => prefix.push(component.as_os_str()),
        }
        if !plain_directory(&prefix)? {
            return Err(invalid_data());
        }
    }
    Ok(())
}

fn check_metadata(metadata: &Metadata) -> io::Result<()> {
    require_regular(metadata).map_err(|_| invalid_data())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0 || metadata.nlink() != 1 {
            return Err(invalid_data());
        }
    }
    Ok(())
}

fn read_private(path: &Path, maximum: usize) -> io::Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    check_metadata(&metadata)?;
    let file = open_private(path)?;
    check_open_file(&file)?;
    let mut bytes = Vec::new();
    file.take((maximum + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > maximum {
        return Err(invalid_data());
    }
    Ok(Some(bytes))
}

fn check_open_file(file: &File) -> io::Result<()> {
    check_metadata(&file.metadata()?)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut information = BY_HANDLE_FILE_INFORMATION::default();
        // 文件句柄保持存活，系统只写入固定大小的文件元数据。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut information) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if information.nNumberOfLinks != 1 {
            return Err(invalid_data());
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_private(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(io::Error::from)
}

#[cfg(windows)]
fn open_private(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn open_private(_: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "private ledger open is unavailable",
    ))
}
