use super::{check_cancelled, io_error, mutation::already_present, path, stat, text};
use core_contracts::{
    CancellationToken,
    fs::{FsError, FsTarget, FsVersion},
};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

pub(super) fn publish(
    target: &FsTarget,
    content: &[u8],
    permissions: Option<&fs::Permissions>,
    create_if_absent: bool,
    signal: &CancellationToken,
    validate: impl FnOnce() -> Result<(), FsError>,
) -> Result<Option<FsVersion>, FsError> {
    check_cancelled(signal)?;
    let destination = target.key().as_path();
    let parent = destination
        .parent()
        .ok_or_else(|| text::not_regular(target))?;
    let error = |error| io_error("write", target.display_path(), error);
    fs::create_dir_all(parent).map_err(error)?;

    let mut builder = tempfile::Builder::new();
    builder.prefix(".codeagent-fs-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let staging = builder.tempdir_in(parent).map_err(error)?;
    let staged_path = staging.path().join("content");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&staged_path).map_err(error)?;
    for chunk in content.chunks(64 * 1024) {
        check_cancelled(signal)?;
        file.write_all(chunk).map_err(error)?;
    }
    if let Some(permissions) = permissions {
        set_permissions(&file, permissions).map_err(error)?;
    }
    file.sync_all().map_err(error)?;
    let staged_metadata = file.metadata().map_err(error)?;
    path::check_identity(target)?;
    validate()?;
    check_cancelled(signal)?;

    if create_if_absent {
        publish_new(&staged_path, destination).map_err(|source| {
            if source.kind() != io::ErrorKind::AlreadyExists {
                return error(source);
            }
            match fs::symlink_metadata(destination) {
                Ok(info) if !info.is_file() => text::not_regular(target),
                _ => already_present(),
            }
        })?;
    } else {
        fs::rename(&staged_path, destination).map_err(error)?;
    }

    if let Err(error) = staging.close() {
        tracing::warn!(target: "codeagent_observability", kind = ?error.kind(), "could not remove committed file staging directory");
    }
    Ok(published_version(&file, &staged_metadata, target))
}

/// Associate a version only with the handle that supplied the published bytes.
fn published_version(file: &File, staged: &fs::Metadata, target: &FsTarget) -> Option<FsVersion> {
    let handle = path::stat_file(file).ok()?;
    let current = stat(target).ok()??;
    let metadata = file.metadata().ok()?;
    (handle.version == current.version
        && metadata.len() == staged.len()
        && metadata.modified().ok()? == staged.modified().ok()?)
    .then_some(current.version)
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

#[cfg(unix)]
fn publish_new(staged: &Path, destination: &Path) -> io::Result<()> {
    fs::hard_link(staged, destination)
}

#[cfg(windows)]
fn publish_new(staged: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

    let staged: Vec<_> = staged.as_os_str().encode_wide().chain([0]).collect();
    let destination: Vec<_> = destination.as_os_str().encode_wide().chain([0]).collect();
    // Both paths are NUL-terminated and remain valid for the call.
    if unsafe {
        MoveFileExW(
            staged.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
