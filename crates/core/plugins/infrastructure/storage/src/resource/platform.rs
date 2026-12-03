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
        let mut name = self.name.clone();
        name.push(".codeagent-jsonl.lock");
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
