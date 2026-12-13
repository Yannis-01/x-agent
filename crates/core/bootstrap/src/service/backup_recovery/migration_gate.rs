//! A failed upgrade must never re-open the migrated primary as a normal boot.
use super::*;
use crate::service::backup_catalog::{is_migration_name, read_completed_bundle};
use std::io::Write;

const PENDING: &str = "migration-startup.pending";

pub(super) fn begin(backups: &Path, name: &str) -> io::Result<()> {
    if !is_migration_name(name) || !plain_directory(backups)? {
        return Err(invalid_directory());
    }
    let mut temp = tempfile::NamedTempFile::new_in(backups)?;
    temp.write_all(name.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(backups.join(PENDING))?;
    #[cfg(unix)]
    fs::File::open(backups)?.sync_all()?;
    Ok(())
}

pub(in crate::service) fn pending_backup(backups: &Path) -> io::Result<Option<String>> {
    let path = backups.join(PENDING);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            require_regular(&meta)?;
            if meta.len() > 160 || !plain_directory(backups)? {
                return Err(invalid_directory());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let name = fs::read_to_string(path)?;
    if !is_migration_name(&name) {
        return Err(invalid_directory());
    }
    Ok(Some(name))
}

pub(in crate::service) fn confirm_startup(backups: &Path) -> io::Result<()> {
    if pending_backup(backups)?.is_some() {
        fs::rename(
            backups.join(PENDING),
            backups.join("migration-startup.confirmed"),
        )?;
        #[cfg(unix)]
        fs::File::open(backups)?.sync_all()?;
    }
    Ok(())
}

pub(in crate::service) fn recover_pending(
    data_dir: &Path,
    fence: &SessionDeletionFence,
    name: &str,
) -> io::Result<MaintenanceRecovery> {
    if !is_migration_name(name)
        || !fence
            .allows_automatic_recovery()
            .map_err(io::Error::other)?
    {
        return Err(invalid_directory());
    }
    let directory = data_dir.join("backups").join(name);
    let manifest = read_completed_bundle(&directory)?;
    let deadline = Instant::now() + WAL_REPLAY_BUDGET;
    migration_backup::verify_binding(&directory, &manifest, move || Instant::now() >= deadline)?;
    let deleted = fence.known_deletions().map_err(io::Error::other)?;
    let maintenance = data_dir.join("db/maintenance");
    ensure_directory(&maintenance)?;
    restore_candidate(&directory, &maintenance, manifest, &deleted)
}
