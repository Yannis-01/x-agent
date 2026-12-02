use super::{check_cancelled, io_error, mutation::already_present, path, stat, text};
use core_contracts::{
    CancellationToken,
    fs::{FsError, FsTarget, FsVersion},
};
use std::{
    collections::hash_map::RandomState,
    ffi::OsString,
    fs::{self, File},
    hash::{BuildHasher, Hash, Hasher},
    io::{self, Write},
    sync::atomic::{AtomicU64, Ordering},
};

/// Write through a staging entry inside the verified parent directory, then publish
/// it under the destination name through the same directory handle.
pub(super) fn publish(
    target: &FsTarget,
    content: &[u8],
    permissions: Option<&fs::Permissions>,
    create_if_absent: bool,
    signal: &CancellationToken,
    validate: impl FnOnce(&path::ParentDir) -> Result<(), FsError>,
) -> Result<Option<FsVersion>, FsError> {
    check_cancelled(signal)?;
    let parent = path::ParentDir::open(target)?;
    let mut staged = StagedFile::create(&parent, target, content, permissions, signal)?;
    path::check_identity(target)?;
    validate(&parent)?;
    check_cancelled(signal)?;

    if create_if_absent {
        staged.publish(false).map_err(|source| {
            if source.kind() != io::ErrorKind::AlreadyExists {
                return io_error("write", target.display_path(), source);
            }
            match fs::symlink_metadata(target.key().as_path()) {
                Ok(info) if !info.is_file() => text::not_regular(target),
                _ => already_present(),
            }
        })?;
    } else {
        staged
            .publish(true)
            .map_err(|error| io_error("write", target.display_path(), error))?;
    }
    Ok(published_version(staged.file(), staged.metadata(), target))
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

struct StagedFile<'a> {
    parent: &'a path::ParentDir,
    file: File,
    name: OsString,
    metadata: fs::Metadata,
    committed: bool,
}

impl<'a> StagedFile<'a> {
    fn create(
        parent: &'a path::ParentDir,
        target: &FsTarget,
        content: &[u8],
        permissions: Option<&fs::Permissions>,
        signal: &CancellationToken,
    ) -> Result<Self, FsError> {
        let error = |error| io_error("write", target.display_path(), error);
        let mut created = None;
        for _ in 0..8_usize {
            let name = staging_name();
            match parent.create(&name) {
                Ok(file) => {
                    created = Some((file, name));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(error(e)),
            }
        }
        let (mut file, name) = created.ok_or_else(|| {
            error(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not create a staging entry",
            ))
        })?;
        let result = (|| {
            parent.verify().map_err(error)?;
            for chunk in content.chunks(64 * 1024) {
                check_cancelled(signal)?;
                file.write_all(chunk).map_err(error)?;
            }
            if let Some(permissions) = permissions {
                set_permissions(&file, permissions).map_err(error)?;
            }
            file.sync_all().map_err(error)?;
            file.metadata().map_err(error)
        })();
        match result {
            Ok(metadata) => Ok(Self {
                parent,
                file,
                name,
                metadata,
                committed: false,
            }),
            Err(error) => {
                let _ = parent.remove(&name);
                Err(error)
            }
        }
    }

    fn file(&self) -> &File {
        &self.file
    }

    fn metadata(&self) -> &fs::Metadata {
        &self.metadata
    }

    /// Publish through the verified directory. The staging entry is removed afterwards
    /// when a no-clobber publication leaves its link behind.
    fn publish(&mut self, replace: bool) -> io::Result<()> {
        #[cfg(unix)]
        let result = self.parent.publish(&self.name, replace);
        #[cfg(windows)]
        let result = self.parent.publish(&self.file, replace);
        result?;
        self.committed = true;
        match self.parent.remove(&self.name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(target: "codeagent_observability", kind = ?error.kind(), "could not remove published filesystem staging entry");
            }
        }
        Ok(())
    }
}

impl Drop for StagedFile<'_> {
    fn drop(&mut self) {
        if !self.committed
            && let Err(error) = self.parent.remove(&self.name)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(target: "codeagent_observability", kind = ?error.kind(), "could not remove filesystem staging entry");
        }
    }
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
