//! 日备份目录命名、文件清单和完整性验证。

use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use codeagent_plugin_session_management::storage::{BackupError, BackupManifest, SqliteStore};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(super) mod continuous;

pub(super) use codeagent_plugin_updates_and_operations::backup::catalog::{
    DATABASE_FILE, LEGACY_WAL_FILE, LEGACY_WAL_MANIFEST_FILE, MANIFEST_FILE, MANUAL_PREFIX,
    MIGRATION_BASE_FILE, MIGRATION_FILES_MANIFEST, MIGRATION_JOURNAL_FILE, MIGRATION_PREFIX,
    MIGRATION_WAL_FILE, PREFIX, date_suffix, invalid_directory, is_backup_name, is_manual_name,
    is_migration_name, plain_directory, remove_daily_backup, require_regular,
};

/// 报告与启动恢复按同一顺序选择已校验的全量镜像，报告无需发布维护副本。
pub(super) fn latest_verified(
    backups: &Path,
    accepts_name: fn(&str) -> bool,
    accepts_manifest: impl Fn(&BackupManifest) -> bool,
    cancelled: impl Fn() -> bool + Send + Sync + Clone + 'static,
) -> io::Result<Option<BackupManifest>> {
    for (name, directory, manifest) in recovery_candidates(backups, accepts_name)? {
        if cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                BackupError::Cancelled,
            ));
        }
        if !accepts_manifest(&manifest) {
            continue;
        }
        match verify_bundle(&directory, &manifest, cancelled.clone()) {
            Ok(()) => return Ok(Some(manifest)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(error) => {
                tracing::warn!(backup_id = %name, kind = ?error.kind(), "backup verification failed");
            }
        }
    }
    Ok(None)
}

pub(super) fn verify_backup_bundle(
    directory: &Path,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> io::Result<BackupManifest> {
    let manifest = read_completed_bundle(directory)?;
    verify_bundle(directory, &manifest, cancelled)?;
    Ok(manifest)
}

fn verify_bundle(
    directory: &Path,
    manifest: &BackupManifest,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> io::Result<()> {
    let cancelled = std::sync::Arc::new(cancelled);
    let backup_cancel = cancelled.clone();
    SqliteStore::verify_recoverable_backup(
        directory.join(DATABASE_FILE),
        manifest,
        SNAPSHOT_SCHEMA_VERSION,
        move || backup_cancel(),
    )
    .map_err(backup_io_error)?;
    if directory
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_migration_name)
    {
        super::backup_recovery::migration_backup::verify_binding(directory, manifest, move || {
            cancelled()
        })?;
    }
    Ok(())
}

pub(super) fn recovery_candidates(
    backups: &Path,
    accepts_name: fn(&str) -> bool,
) -> io::Result<Vec<(String, PathBuf, BackupManifest)>> {
    match plain_directory(backups) {
        Ok(true) => {}
        Ok(false) => return Err(invalid_directory()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let mut candidates = Vec::new();
    for entry in fs::read_dir(backups)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| accepts_name(name)) else {
            continue;
        };
        let path = entry.path();
        match read_completed_bundle(&path) {
            Ok(manifest) => candidates.push((name.to_owned(), path, manifest)),
            Err(error) => {
                tracing::warn!(backup_id = %name, kind = ?error.kind(), "backup bundle was rejected")
            }
        }
    }
    // 完成时间相同的日期型镜像保持日历优先级，手动镜像优先于同秒的自动镜像。
    candidates.sort_unstable_by(|left, right| {
        right
            .2
            .completed_at_unix_seconds
            .cmp(&left.2.completed_at_unix_seconds)
            .then_with(|| right.0.cmp(&left.0))
    });
    Ok(candidates)
}

pub(super) fn backup_io_error(error: BackupError) -> io::Error {
    match error {
        BackupError::Cancelled => io::Error::new(io::ErrorKind::Interrupted, error),
        _ => io::Error::other(error),
    }
}

pub(super) fn read_completed_bundle(directory: &Path) -> io::Result<BackupManifest> {
    if !plain_directory(directory)? {
        return Err(invalid_directory());
    }
    let migration = directory
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_migration_name);
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        require_regular(&fs::symlink_metadata(entry.path())?)?;
        let name = name.to_str();
        let regular = matches!(
            name,
            Some(DATABASE_FILE | MANIFEST_FILE | LEGACY_WAL_FILE | LEGACY_WAL_MANIFEST_FILE)
        );
        let pre_migration = migration
            && matches!(
                name,
                Some(
                    MIGRATION_BASE_FILE
                        | MIGRATION_WAL_FILE
                        | MIGRATION_JOURNAL_FILE
                        | MIGRATION_FILES_MANIFEST
                )
            );
        if !regular && !pre_migration {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "daily backup directory has unexpected files",
            ));
        }
    }
    let manifest =
        BackupManifest::read_json(directory.join(MANIFEST_FILE)).map_err(io::Error::other)?;
    if fs::metadata(directory.join(DATABASE_FILE))?.len() != manifest.file_size_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "daily backup file size differs from its manifest",
        ));
    }
    Ok(manifest)
}
