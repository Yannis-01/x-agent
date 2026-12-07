//! Conditional unlink of the entry actually detached from its public name.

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
    os::unix::ffi::OsStrExt,
    path::Path,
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
        let stage = with_staging_name(|name| StagingDirectory::create(self, name))
            .map_err(|e| io_error("stage deletion", display, e))?;
        validate()?;
        fs::renameat(&self.dir, &name, &stage.handle, PAYLOAD)
            .map_err(|e| delete_error(display, e))?;
        stage.finish_removal(&name, &before, target)
    }
}

fn delete_error(path: &Path, error: Errno) -> FsError {
    match error {
        Errno::NOENT => path_changed(),
        error => io_error("delete", path, error.into()),
    }
}

impl StagingDirectory<'_> {
    fn finish_removal(
        &self,
        name: &CStr,
        before: &fs::Stat,
        target: &FsTarget,
    ) -> Result<(), FsError> {
        let display = target.display_path();
        let result = match fs::statat(&self.handle, PAYLOAD, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(file) if matches_after_rename(before, &file) => {
                fs::unlinkat(&self.handle, PAYLOAD, AtFlags::empty())
                    .map_err(|e| io_error("delete", display, e.into()))
            }
            Ok(_) => Err(path_changed()),
            Err(e) => Err(io_error("inspect staged deletion", display, e.into())),
        };
        if let Err(error) = result {
            if let Err(restore) = self.restore(name) {
                // Another save can claim the public name during rollback. Keep both
                // entries. StagingDirectory's drop only removes *empty* directories.
                let recovery = target
                    .key()
                    .as_path()
                    .with_file_name(OsStr::from_bytes(self.name.to_bytes()))
                    .join(OsStr::from_bytes(PAYLOAD.to_bytes()));
                return Err(FsError::with_cause(
                    error.code,
                    format!(
                        "{}; unable to restore {}: {restore}; retained entry at {}",
                        error.message,
                        display.display(),
                        recovery.display()
                    ),
                    restore,
                ));
            }
            return Err(error);
        }
        Ok(())
    }

    fn restore(&self, name: &CStr) -> rustix::io::Result<()> {
        #[cfg(any(
            target_vendor = "apple",
            target_os = "linux",
            target_os = "android",
            target_os = "redox"
        ))]
        match fs::renameat_with(
            &self.handle,
            PAYLOAD,
            &self.parent.dir,
            name,
            fs::RenameFlags::NOREPLACE,
        ) {
            Err(Errno::NOSYS | Errno::OPNOTSUPP | Errno::INVAL) => {}
            result => return result,
        }
        // linkat also publishes without replacement on filesystems lacking an
        // exclusive rename. Only discard the private link after publication.
        fs::linkat(
            &self.handle,
            PAYLOAD,
            &self.parent.dir,
            name,
            AtFlags::empty(),
        )?;
        fs::unlinkat(&self.handle, PAYLOAD, AtFlags::empty())
    }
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
