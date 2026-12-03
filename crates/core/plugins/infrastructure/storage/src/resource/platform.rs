use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    path::PathBuf,
};

use storage_contracts::storage::{StorageError, StorageStage};

use super::{Medium, ResourceKey};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use unix::Directory;
#[cfg(windows)]
use windows::Directory;

pub(crate) struct BoundTarget {
    directory: Directory,
    name: OsString,
}

impl BoundTarget {
    pub(crate) fn open(path: PathBuf) -> Result<Self, StorageError> {
        if !path.is_absolute() {
            return Err(StorageError::InvalidPath(
                "an absolute local path is required".into(),
            ));
        }
        let name = path
            .file_name()
            .ok_or_else(|| StorageError::InvalidPath("a target filename is required".into()))?
            .to_owned();
        let parent = path
            .parent()
            .ok_or_else(|| StorageError::InvalidPath("a parent directory is required".into()))?;
        Directory::validate_name(&name)?;
        let directory = Directory::open(parent)?;
        // 已存在的目标改用磁盘上的规范名称。同一文件通过别名（例如 NTFS 的
        // 8.3 短文件名）传入时，资源键与租约文件才能与长文件名归并。
        let name = directory.long_name(&name)?.unwrap_or(name);
        Ok(Self { directory, name })
    }

    pub(crate) fn key(&self, medium: Medium) -> Result<ResourceKey, StorageError> {
        Ok(ResourceKey::new(
            medium,
            self.directory.id(),
            self.directory.key_name(&self.name)?,
        ))
    }

    pub(crate) fn validate_parent(&self) -> Result<(), StorageError> {
        self.directory.validate()
    }

    /// 目标已存在时必须是本目录下的普通文件；尚不存在表示追加时新建。
    pub(crate) fn validate_jsonl(&self) -> Result<(), StorageError> {
        match self.directory.check_sqlite_name(&self.name) {
            Ok(()) | Err(StorageError::FileNotFound) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn validate_sqlite(&self) -> Result<(), StorageError> {
        self.validate_parent()?;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = self.name.clone();
            name.push(suffix);
            match self.directory.check_sqlite_name(&name) {
                Ok(()) | Err(StorageError::FileNotFound) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub(crate) fn read(&self) -> Result<File, StorageError> {
        self.directory.open_file(&self.name, Access::Read)
    }

    pub(crate) fn write(&self) -> Result<File, StorageError> {
        self.directory.open_file(&self.name, Access::ReadWrite)
    }

    pub(crate) fn create(&self) -> Result<File, StorageError> {
        self.directory.open_file(&self.name, Access::CreateNew)
    }

    pub(crate) fn verify(&self, file: &File) -> Result<(), StorageError> {
        self.directory.verify_name(&self.name, file)
    }

    pub(crate) fn try_writer_lock(&self) -> Result<Option<File>, StorageError> {
        // 先确认已存在的目标是普通文件，再创建租约；目标是目录等无效目标时
        // 不会留下旁路文件和已登记的写入器。
        self.validate_jsonl()?;
        let name = lease_name(&self.name);
        let file = match self.directory.open_file(&name, Access::CreateNew) {
            Ok(file) => file,
            Err(StorageError::Io { source, .. })
                if source.kind() == io::ErrorKind::AlreadyExists =>
            {
                self.directory.open_file(&name, Access::ReadWrite)?
            }
            Err(error) => return Err(error),
        };
        match file.try_lock() {
            Ok(()) => {
                self.directory.verify_name(&name, &file)?;
                Ok(Some(file))
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(io_error(StorageStage::Open, error)),
        }
    }

    pub(crate) fn remove(&self) -> Result<bool, StorageError> {
        self.directory.remove(&self.name)
    }

    pub(crate) fn temporary(&self) -> Result<(OsString, File), StorageError> {
        for _ in 0..8 {
            let mut random = [0_u8; 16];
            getrandom::fill(&mut random).map_err(|error| {
                io_error(StorageStage::Open, io::Error::other(error.to_string()))
            })?;
            let token = u128::from_ne_bytes(random);
            let filename = OsString::from(format!(".codeagent-{token:032x}.tmp"));
            match self.directory.open_file(&filename, Access::CreateNew) {
                Ok(file) => return Ok((filename, file)),
                Err(StorageError::Io { source, .. })
                    if source.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(StorageError::ResourceBusy)
    }

    pub(crate) fn replace(&self, staging: &OsStr, file: &File) -> Result<(), StorageError> {
        self.directory.replace(staging, file, &self.name)
    }

    pub(crate) fn discard(&self, staging: &OsStr, file: &File) -> Result<(), StorageError> {
        self.directory.verify_name(staging, file)?;
        self.directory.remove(staging).map(|_| ())
    }

    pub(crate) fn sync_directory(&self) -> Result<(), StorageError> {
        self.sync_namespace()
            .map_err(|error| unknown(StorageStage::DirectorySync, error))
    }

    pub(crate) fn sync_namespace(&self) -> io::Result<()> {
        self.directory.sync()
    }
}

/// 租约文件名有长度上限。目标名加上固定后缀会超出文件系统分量上限时，
/// 改用由目标名派生的定长名称；不同目标若哈希相同只会互相报占用，不会同时写入。
fn lease_name(target: &OsStr) -> OsString {
    const PREFIX: &str = ".codeagent-jsonl-";
    const SUFFIX: &str = ".lock";
    #[cfg(windows)]
    let units: Vec<u8> = target.encode_wide().flat_map(u16::to_le_bytes).collect();
    #[cfg(not(windows))]
    let units: Vec<u8> = std::os::unix::ffi::OsStrExt::as_bytes(target).to_vec();
    if units.len() <= 200 {
        let mut name = target.to_owned();
        name.push(SUFFIX);
        return name;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in units {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    OsString::from(format!("{PREFIX}{hash:016x}{SUFFIX}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    ReadWrite,
    CreateNew,
}

fn io_error(stage: StorageStage, source: io::Error) -> StorageError {
    StorageError::Io {
        stage,
        source,
        rolled_back: false,
    }
}

fn unknown(stage: StorageStage, source: io::Error) -> StorageError {
    StorageError::UnknownState {
        stage,
        source: Box::new(source),
        recovery: None,
    }
}

fn open_error(error: io::Error) -> StorageError {
    if error.kind() == io::ErrorKind::NotFound {
        return StorageError::FileNotFound;
    }
    io_error(StorageStage::Open, error)
}

#[cfg(test)]
#[path = "../../tests/unit/resource/platform.rs"]
mod tests;
