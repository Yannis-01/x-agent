//! Lock and publish a whole physical settings file. The guard intentionally remains alive
//! after commit so the caller can publish the corresponding in-memory record under the lock.
mod generated;
mod gitignore;
mod path;
#[cfg(unix)]
#[path = "storage/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "storage/windows.rs"]
mod platform;
mod publish;

pub(crate) use generated::SchemaExport;
pub use gitignore::ensure_gitignore;
pub(super) use gitignore::{
    LOCAL_CAC_GITIGNORE_RULE, LOCAL_SETTINGS_GITIGNORE_RULE, ensure_local_gitignored,
};
pub use path::FileTarget;

use super::{
    canonical::{layer_hash, missing_hash},
    document::parse_file,
};
use configuration_and_feature_flags_contracts::settings::Document as Object;
use configuration_and_feature_flags_contracts::settings::{
    LayerHash, SettingsError, WritableSource, WriteResult,
};
use platform::Directory;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    path::Path,
    time::{Duration, Instant},
};

/// Create a new private file in an existing directory. The descriptor may be shared with a
/// managed child running as the same user. Existing files are never opened or truncated.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing filename"))?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing parent"))?;
    let parent = std::fs::canonicalize(parent)?;
    Directory::open(&parent, false)?.create_private(name)
}

struct RawFile {
    file: File,
    bytes: Vec<u8>,
    stamp: platform::FileStamp,
}

pub struct LockedFile {
    _lock: File,
    directory: Directory,
    target: FileTarget,
    source: WritableSource,
    original: Option<Object>,
    hash: LayerHash,
    stamp: Option<platform::FileStamp>,
}

fn io_error(path: &Path, e: io::Error) -> SettingsError {
    SettingsError::Storage(format!("{}: {e}", path.display()))
}

fn open_optional(result: io::Result<File>) -> io::Result<Option<File>> {
    match result {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// Detect file replacement and in-place updates without reading the full document twice.
// Include filesystem change time so restoring the modification time cannot hide an edit.
fn load(directory: &Directory, name: &OsStr) -> io::Result<Option<RawFile>> {
    let Some(file) = open_optional(directory.open_file(name))? else {
        return Ok(None);
    };
    let (bytes, stamp) = read_stable(&file)?;
    Ok(Some(RawFile { file, bytes, stamp }))
}

fn entry_stamp(directory: &Directory, name: &OsStr) -> io::Result<Option<platform::FileStamp>> {
    open_optional(directory.open_file(name))?
        .as_ref()
        .map(platform::stamp)
        .transpose()
}

// Read through the live path. Recheck its directory and entry after the caller's
// potentially expensive parsing or hashing, including when confirming a completed rename.
fn checked_entry<T>(
    bound: &Directory,
    target: &FileTarget,
    inspect: impl FnOnce(Option<&RawFile>) -> Result<T, SettingsError>,
) -> Result<T, SettingsError> {
    let reopen = || {
        target.recheck()?;
        bound
            .reopen(target.parent())
            .map_err(|e| io_error(target.path(), e))
    };
    let live = reopen()?;
    let raw = load(&live, target.name()).map_err(|e| io_error(target.path(), e))?;
    let result = inspect(raw.as_ref())?;
    let stamp = entry_stamp(&reopen()?, target.name()).map_err(|e| io_error(target.path(), e))?;
    if stamp.as_ref() != raw.as_ref().map(|r| &r.stamp) {
        return Err(SettingsError::SourceBusy(
            "settings entry changed during verification".into(),
        ));
    }
    Ok(result)
}

fn read_stable(mut file: &File) -> io::Result<(Vec<u8>, platform::FileStamp)> {
    let before = platform::stamp(file)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if platform::stamp(file)? != before {
        return Err(io::Error::other(
            "settings changed while the document was being read",
        ));
    }
    Ok((bytes, before))
}

fn decode(raw: Option<&RawFile>) -> Result<(Option<Object>, LayerHash), SettingsError> {
    match raw {
        Some(raw) => {
            let doc = parse_file(&raw.bytes)?;
            let hash = layer_hash(&doc)?;
            Ok((Some(doc), hash))
        }
        None => Ok((None, missing_hash())),
    }
}

fn acquire(directory: &Directory, name: &OsStr, timeout: Duration) -> io::Result<File> {
    let mut lock_name = OsString::from(name);
    lock_name.push(".lock");
    let file = directory.open_lock(&lock_name)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed() >= timeout => {
                return Err(io::ErrorKind::TimedOut.into());
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(
                    timeout
                        .saturating_sub(start.elapsed())
                        .min(Duration::from_millis(10)),
                );
            }
        }
    }
}

impl FileTarget {
    /// Normal reads, including reads of absent optional sources, cause no filesystem mutations.
    pub fn read(&self) -> Result<Option<Object>, SettingsError> {
        self.recheck()?;
        let directory = match Directory::open(self.parent(), false) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(self.path(), e)),
        };
        let raw = load(&directory, self.name()).map_err(|e| io_error(self.path(), e))?;
        raw.map(|raw| parse_file(&raw.bytes)).transpose()
    }

    pub fn lock(
        &self,
        source: WritableSource,
        timeout: Duration,
    ) -> Result<LockedFile, SettingsError> {
        self.recheck()?;
        let directory =
            Directory::open(self.parent(), true).map_err(|e| io_error(self.path(), e))?;
        let lock = acquire(&directory, self.name(), timeout).map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                SettingsError::LockTimeout { source }
            } else {
                io_error(self.path(), e)
            }
        })?;
        self.recheck()?;
        let raw = load(&directory, self.name()).map_err(|e| io_error(self.path(), e))?;
        let stamp = raw.as_ref().map(|r| r.stamp.clone());
        let (original, hash) = decode(raw.as_ref())?;
        Ok(LockedFile {
            _lock: lock,
            directory,
            target: self.clone(),
            source,
            original,
            hash,
            stamp,
        })
    }
}

impl LockedFile {
    pub fn document(&self) -> Option<&Object> {
        self.original.as_ref()
    }
    pub fn hash(&self) -> &LayerHash {
        &self.hash
    }
    pub fn compare(&self, expected: &LayerHash) -> Result<(), SettingsError> {
        if self.hash == *expected {
            return Ok(());
        }
        Err(SettingsError::LayerHashConflict {
            source: self.source,
            expected_hash: *expected,
            current_hash: self.hash,
        })
    }

    pub fn commit(&mut self, draft: Object) -> Result<WriteResult, SettingsError> {
        self.target.recheck()?;
        let path = self.target.path();
        let candidate = open_optional(self.directory.open_file(self.target.name()))
            .map_err(|e| io_error(path, e))?;
        let hash = layer_hash(&draft)?;
        let _edit_guard = if let Some(file) = candidate.as_ref().filter(|_| hash != self.hash) {
            if file
                .metadata()
                .map_err(|e| io_error(path, e))?
                .permissions()
                .readonly()
            {
                return Err(io_error(path, io::ErrorKind::PermissionDenied.into()));
            }
            // Writing through a directory entry must also respect the file's own ACL.
            // Probe before capturing the stamp and keep the handle alive:
            // Windows can advance ChangeTime without a content edit.
            Some(
                self.directory
                    .open_edit(self.target.name())
                    .map_err(|e| io_error(path, e))?,
            )
        } else {
            None
        };
        let stamp = candidate
            .as_ref()
            .map(platform::stamp)
            .transpose()
            .map_err(|e| io_error(path, e))?;
        if stamp != self.stamp {
            let current = match &candidate {
                None => missing_hash(),
                Some(file) => layer_hash(&parse_file(
                    &read_stable(file).map_err(|e| io_error(path, e))?.0,
                )?)?,
            };
            if current != self.hash {
                return Err(SettingsError::LayerHashConflict {
                    source: self.source,
                    expected_hash: self.hash,
                    current_hash: current,
                });
            }
        }
        if hash == self.hash || (self.original.is_none() && draft.is_empty()) {
            checked_entry(&self.directory, &self.target, |current| {
                self.check_hash(current)
            })?;
            return Ok(WriteResult {
                changed: false,
                hash: self.hash,
            });
        }
        let mut bytes =
            serde_json::to_vec_pretty(&draft).map_err(|e| SettingsError::Storage(e.to_string()))?;
        bytes.push(b'\n');
        let verified = parse_file(&bytes)?;
        if layer_hash(&verified)? != hash {
            return Err(SettingsError::Storage(
                "settings serialization changed the document".into(),
            ));
        }
        let staged = publish::stage(&self.directory, candidate.as_ref(), &bytes)
            .map_err(|e| io_error(path, e))?;
        self.publish_staged(staged, stamp.as_ref())?;
        self.confirm_published(hash)?;
        self.original = Some(draft);
        self.hash = hash;
        Ok(WriteResult {
            changed: true,
            hash,
        })
    }

    fn confirm_published(&mut self, hash: LayerHash) -> Result<(), SettingsError> {
        let read_back = checked_entry(&self.directory, &self.target, |raw| {
            Ok((decode(raw)?.1, raw.map(|r| r.stamp.clone())))
        });
        match read_back {
            Ok((actual, stamp)) if actual == hash && stamp.is_some() => self.stamp = stamp,
            _ => {
                return Err(SettingsError::CommitUnconfirmed {
                    source: self.source,
                    stage: "read_back".into(),
                });
            }
        }
        Ok(())
    }

    fn publish_staged(
        &self,
        staged: publish::Draft<'_>,
        expected_stamp: Option<&platform::FileStamp>,
    ) -> Result<(), SettingsError> {
        let name = self.target.name();
        checked_entry(&self.directory, &self.target, |current| {
            self.check_hash(current)?;
            if current.map(|r| &r.stamp) != expected_stamp {
                return Err(SettingsError::SourceBusy(
                    "settings file changed while preparing to publish; retry the write".into(),
                ));
            }
            Ok(())
        })?;
        staged
            .publish(name, expected_stamp.is_some())
            .map_err(|failure| match failure {
                publish::Failure::Atomic(e) => self.atomic_error(e),
                publish::Failure::After(stage) => SettingsError::CommitUnconfirmed {
                    source: self.source,
                    stage: stage.into(),
                },
            })
    }

    fn check_hash(&self, raw: Option<&RawFile>) -> Result<(), SettingsError> {
        let (_, current_hash) = decode(raw)?;
        if current_hash != self.hash {
            return Err(SettingsError::LayerHashConflict {
                source: self.source,
                expected_hash: self.hash,
                current_hash,
            });
        }
        Ok(())
    }

    fn atomic_error(&self, err: io::Error) -> SettingsError {
        let current = load(&self.directory, self.target.name())
            .ok()
            .and_then(|raw| decode(raw.as_ref()).ok())
            .map(|(_, hash)| hash);
        match current {
            Some(hash) if hash == self.hash => io_error(self.target.path(), err),
            Some(hash) if self.original.is_none() && err.kind() == io::ErrorKind::AlreadyExists => {
                SettingsError::LayerHashConflict {
                    source: self.source,
                    expected_hash: self.hash,
                    current_hash: hash,
                }
            }
            _ => SettingsError::CommitUnconfirmed {
                source: self.source,
                stage: "replace".into(),
            },
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/settings/storage.rs"]
mod tests;
