use super::{check_cancelled, io_error, mutation::already_present, path};
use core_contracts::CancellationToken;
use fs_contracts::{FsError, FsErrorCode, FsTarget, FsVersion};
use std::{
    collections::hash_map::RandomState,
    ffi::{OsStr, OsString},
    fs::{self, File},
    hash::{BuildHasher, Hash, Hasher},
    io::{self, Write},
    sync::atomic::{AtomicU64, Ordering},
};

/// Write through a private staging entry and publish to the verified parent.
pub(super) fn publish(
    target: &FsTarget,
    content: &[u8],
    permissions: Option<&fs::Permissions>,
    create_if_absent: bool,
    signal: &CancellationToken,
    validate: impl FnOnce(&path::ParentDir) -> Result<(), FsError>,
) -> Result<Option<FsVersion>, FsError> {
    check_cancelled(signal)?;
    let parent = if create_if_absent {
        path::ParentDir::open(target)?
    } else {
        path::ParentDir::open_existing(target).map_err(path::stale_if_missing)?
    };
    let mut staged = with_staging_name(|name| parent.stage(name))
        .map_err(|error| io_error("write", target.display_path(), error))?;
    let written = write_staged(staged.file(), target, content, permissions, signal)?;
    path::check_identity(target).map_err(path::stale_if_missing)?;
    let _publication = (!create_if_absent)
        .then(|| parent.lock_for_publish(target))
        .transpose()?;
    validate(&parent)?;
    check_cancelled(signal)?;

    staged.publish(!create_if_absent).map_err(|error| {
        if create_if_absent && error.kind() == io::ErrorKind::AlreadyExists {
            match parent.stat(target) {
                Err(error) if error.code == FsErrorCode::NotRegularFile => error,
                _ => already_present(),
            }
        } else {
            io_error("write", target.display_path(), error)
        }
    })?;
    Ok(published_version(&parent, staged.file(), &written, target))
}

/// Associate a version only with the handle that supplied the published bytes.
fn published_version(
    parent: &path::ParentDir,
    file: &File,
    staged: &fs::Metadata,
    target: &FsTarget,
) -> Option<FsVersion> {
    let handle = path::stat_file(file).ok()?;
    let current = parent.stat(target).ok()??;
    let metadata = file.metadata().ok()?;
    (handle.version == current.version
        && metadata.len() == staged.len()
        && metadata.modified().ok()? == staged.modified().ok()?)
    .then_some(current.version)
}

pub(super) fn with_staging_name<T>(
    mut create: impl FnMut(&OsStr) -> io::Result<T>,
) -> io::Result<T> {
    for _ in 0..8_usize {
        match create(&staging_name()) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => return result,
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a staging entry",
    ))
}

fn write_staged(
    mut file: &File,
    target: &FsTarget,
    content: &[u8],
    permissions: Option<&fs::Permissions>,
    signal: &CancellationToken,
) -> Result<fs::Metadata, FsError> {
    let error = |error| io_error("write", target.display_path(), error);
    for chunk in content.chunks(64 * 1024) {
        check_cancelled(signal)?;
        file.write_all(chunk).map_err(error)?;
    }
    if let Some(permissions) = permissions {
        set_permissions(file, permissions).map_err(error)?;
    }
    file.sync_all().map_err(error)?;
    file.metadata().map_err(error)
}

/// Random name for the staging entry. Creation is exclusive, so a guess only
/// causes a retry.
fn staging_name() -> OsString {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    std::process::id().hash(&mut hasher);
    std::thread::current().id().hash(&mut hasher);
    format!(".codeagent-fs-{:016x}", hasher.finish()).into()
}

#[cfg(unix)]
fn set_permissions(file: &File, permissions: &fs::Permissions) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // Replacement creates an inode owned by this process, so omit set-id bits.
    file.set_permissions(fs::Permissions::from_mode(permissions.mode() & 0o1777))
}

#[cfg(windows)]
fn set_permissions(file: &File, permissions: &fs::Permissions) -> io::Result<()> {
    file.set_permissions(permissions.clone())
}
