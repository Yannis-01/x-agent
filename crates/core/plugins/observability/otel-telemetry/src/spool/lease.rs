//! Slot locks are released by the OS even on abort. Never remove or rename a
//! lease file, since that could allow a second live writer to lock a new inode.
use std::{
    fs::{self, File, TryLockError},
    io,
    path::Path,
};

pub(super) struct Lease {
    pub slot: i64,
    _file: File,
}

const SLOTS: std::ops::RangeInclusive<i64> = 1..=64;

pub(super) fn prepare(dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() || dir.as_os_str().to_string_lossy().starts_with("//") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    if matches!(dir.components().next(), Some(std::path::Component::Prefix(p))
        if !matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || redirected(&meta) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    for name in [
        "queue.db",
        "queue.db-wal",
        "queue.db-shm",
        "queue.db-journal",
    ] {
        regular(&dir.join(name))?;
    }
    Ok(())
}

fn redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        std::os::windows::fs::MetadataExt::file_attributes(meta) & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn regular(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !redirected(&meta) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(io::ErrorKind::PermissionDenied.into()),
    }
}

impl Lease {
    pub fn acquire(dir: &Path) -> io::Result<Self> {
        for slot in SLOTS {
            if let Some(lease) = Self::claim(dir, slot)? {
                return Ok(lease);
            }
        }
        Err(io::ErrorKind::WouldBlock.into())
    }

    pub fn claim(dir: &Path, slot: i64) -> io::Result<Option<Self>> {
        if !SLOTS.contains(&slot) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let path = dir.join(format!("writer-{slot}.lock"));
        regular(&path)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { slot, _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}
