//! Conditional unlink of the entry actually detached from its public name.

mod no_inode;

use super::{PAYLOAD, ParentDir, StagingDirectory, unix_cstring};
use crate::file_system::{
    atomic::with_staging_name,
    io_error,
    path::{path_changed, stat_raw},
};
use fs_contracts::{FsEntryType, FsError, FsTarget, FsVersion};
use rustix::{fs, fs::AtFlags, io::Errno};
use std::{
    ffi::{CStr, OsStr},
    fs::File,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

impl ParentDir {
    pub(crate) fn remove_if_version(
        &self,
        target: &FsTarget,
        expected: &FsVersion,
        validate: impl FnOnce() -> Result<(), FsError>,
    ) -> Result<(), FsError> {
        let display = target.display_path();
        let name = unix_cstring(&self.name).map_err(|e| io_error("delete", display, e))?;
        let before = fs::statat(&self.dir, &name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| delete_error(display, e))?;
        let info = stat_raw(&before);
        if info.kind != FsEntryType::File || info.version != *expected {
            return Err(path_changed());
        }
        let stage = with_staging_name(|name| StagingDirectory::create(self, name));
        self.remove_with_stage(target, &name, &before, stage, validate)
    }

    fn remove_with_stage(
        &self,
        target: &FsTarget,
        name: &CStr,
        before: &fs::Stat,
        stage: std::io::Result<StagingDirectory<'_>>,
        validate: impl FnOnce() -> Result<(), FsError>,
    ) -> Result<(), FsError> {
        let display = target.display_path();
        let stage = match stage {
            Ok(stage) => stage,
            Err(error)
                if matches!(
                    Errno::from_io_error(&error),
                    Some(Errno::NOSPC | Errno::DQUOT)
                ) =>
            {
                validate()?;
                return no_inode::remove(self, name, before, target, error);
            }
            Err(error) => return Err(io_error("stage deletion", display, error)),
        };
        validate()?;
        fs::renameat(&self.dir, name, &stage.handle, PAYLOAD)
            .map_err(|e| delete_error(display, e))?;
        stage
            .removal_entry(target)
            .finish(self, name, before, target)
    }
}

fn delete_error(path: &Path, error: Errno) -> FsError {
    match error {
        Errno::NOENT => path_changed(),
        error => io_error("delete", path, error.into()),
    }
}

/// Only a captured name in a protected directory is eligible for unlink.
struct CapturedEntry<'a> {
    dir: &'a File,
    name: &'a CStr,
    path: PathBuf,
}

impl StagingDirectory<'_> {
    fn removal_entry(&self, target: &FsTarget) -> CapturedEntry<'_> {
        CapturedEntry {
            dir: &self.handle,
            name: PAYLOAD,
            path: target
                .key()
                .as_path()
                .with_file_name(OsStr::from_bytes(self.name.to_bytes()))
                .join(OsStr::from_bytes(PAYLOAD.to_bytes())),
        }
    }
}

impl CapturedEntry<'_> {
    fn finish(
        &self,
        parent: &ParentDir,
        name: &CStr,
        before: &fs::Stat,
        target: &FsTarget,
    ) -> Result<(), FsError> {
        let display = target.display_path();
        let result = match fs::statat(self.dir, self.name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(file) if matches_after_rename(before, &file) => {
                fs::unlinkat(self.dir, self.name, AtFlags::empty())
                    .map_err(|e| io_error("delete", display, e.into()))
            }
            Ok(_) => Err(path_changed()),
            Err(e) => Err(io_error("inspect staged deletion", display, e.into())),
        };
        if let Err(error) = result {
            if let Err(restore) = self.restore(parent, name) {
                // Leave the captured entry intact when another save claims the public name.
                return Err(FsError::with_cause(
                    error.code,
                    format!(
                        "{}; unable to restore {}: {restore}; retained entry at {}",
                        error.message,
                        display.display(),
                        self.path.display()
                    ),
                    restore,
                ));
            }
            return Err(error);
        }
        Ok(())
    }

    fn restore(&self, parent: &ParentDir, name: &CStr) -> rustix::io::Result<()> {
        match rename_exclusive(self.dir, self.name, &parent.dir, name) {
            Err(Errno::NOSYS | Errno::OPNOTSUPP | Errno::INVAL) => {}
            result => return result,
        }
        // linkat also publishes without replacement on filesystems lacking an
        // exclusive rename. Only discard the private link after publication.
        fs::linkat(self.dir, self.name, &parent.dir, name, AtFlags::empty())?;
        fs::unlinkat(self.dir, self.name, AtFlags::empty())
    }
}

#[cfg(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    target_os = "redox"
))]
fn rename_exclusive(from: &File, old: &CStr, to: &File, new: &CStr) -> rustix::io::Result<()> {
    fs::renameat_with(from, old, to, new, fs::RenameFlags::NOREPLACE)
}

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    target_os = "redox"
)))]
fn rename_exclusive(_: &File, _: &CStr, _: &File, _: &CStr) -> rustix::io::Result<()> {
    Err(Errno::NOSYS)
}

fn matches_after_rename(before: &fs::Stat, captured: &fs::Stat) -> bool {
    // The full version, including ctime, was checked before detach. rename
    // itself can advance ctime. Check identity, data and the other metadata
    // again on the detached entry, where a later public save cannot replace it.
    before.st_dev == captured.st_dev
        && before.st_ino == captured.st_ino
        && before.st_mode == captured.st_mode
        && before.st_size == captured.st_size
        && before.st_mtime == captured.st_mtime
        && before.st_mtime_nsec == captured.st_mtime_nsec
        && before.st_uid == captured.st_uid
        && before.st_gid == captured.st_gid
        && before.st_nlink == captured.st_nlink
}

#[cfg(test)]
#[path = "../../../../tests/unit/file_system/path/unix_stage/removal.rs"]
mod tests;
