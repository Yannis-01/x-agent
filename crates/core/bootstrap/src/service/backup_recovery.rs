//! 启动故障时选择已验证的备份，恢复到只读维护副本。

use super::backup_catalog::{
    DATABASE_FILE, invalid_directory, is_backup_name, plain_directory, recovery_candidates,
    require_regular,
};
use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use codeagent_plugin_session_management::storage::{
    BackupManifest, DeletedSessionDigests, SessionDeletionFence, SqliteStore, StorageError,
};
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod continuous;
mod migration_gate;
pub(in crate::service) use migration_gate::{confirm_startup, pending_backup, recover_pending};
pub(in crate::service) mod migration_backup;
mod trusted_wal;

const WAL_REPLAY_BUDGET: Duration = Duration::from_secs(15);
const DELETION_FENCE_FILE: &str = "session-deletion-fences.sqlite";

pub(super) struct MaintenanceRecovery {
    pub(super) store: SqliteStore,
    pub(super) path: PathBuf,
    pub(super) manifest: BackupManifest,
}

pub(super) fn is_recoverable_open_failure(error: &io::Error) -> bool {
    error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<StorageError>())
        .is_some_and(StorageError::is_recoverable_open_failure)
}

/// 在实例锁内试开独立副本后再打开主库，损坏时保留原库和日志。
pub(super) fn open_primary(
    path: &Path,
    read_connections: usize,
    backups: &Path,
) -> io::Result<SqliteStore> {
    probe_existing_database(path, backups)?;
    validate_primary_schema(SqliteStore::open_with_read_connections(
        path,
        read_connections,
    ))
}

/// The instance lock covers preflight, migration and publication of readiness.
/// A crash in between leaves the exact pre-upgrade image pinned for the next boot.
pub(super) fn open_startup_primary(
    path: &Path,
    read_connections: usize,
    backups: &Path,
    fence: &SessionDeletionFence,
) -> io::Result<SqliteStore> {
    if !path.try_exists()? {
        return open_expected_primary(path, read_connections, backups, fence);
    }
    if let Some(name) = probe_existing_database(path, backups)? {
        migration_gate::begin(backups, &name)?;
    }
    validate_primary_schema(SqliteStore::open_existing_with_read_connections(
        path,
        read_connections,
    ))
}

pub(super) fn open_expected_primary(
    path: &Path,
    read_connections: usize,
    backups: &Path,
    fence: &SessionDeletionFence,
) -> io::Result<SqliteStore> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if fence.expects_existing_primary().map_err(io::Error::other)? {
                Err(io::Error::other(StorageError::Recovery(
                    "expected primary database is missing".into(),
                )))
            } else {
                open_primary(path, read_connections, backups)
            }
        }
        Err(error) => Err(error),
        Ok(_) => open_present_primary(path, read_connections, backups),
    }
}

/// 离线维护只能打开已有主库，沿用正常启动的迁移备份与结构校验。
pub(super) fn open_present_primary(
    path: &Path,
    read_connections: usize,
    backups: &Path,
) -> io::Result<SqliteStore> {
    require_regular(&fs::symlink_metadata(path)?)?;
    probe_existing_database(path, backups)?;
    validate_primary_schema(SqliteStore::open_existing_with_read_connections(
        path,
        read_connections,
    ))
}

fn validate_primary_schema(store: Result<SqliteStore, StorageError>) -> io::Result<SqliteStore> {
    let store = store.map_err(io::Error::other)?;
    store.validate_critical_schema().map_err(io::Error::other)?;
    Ok(store)
}

fn probe_existing_database(path: &Path, backups: &Path) -> io::Result<Option<String>> {
    if pending_backup(backups)?.is_some() {
        return Err(io::Error::other(
            "unconfirmed migration; use the verified maintenance image",
        ));
    }
    let parent = path.parent().ok_or_else(invalid_directory)?;
    if !plain_directory(parent)? {
        return Err(invalid_directory());
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => require_regular(&metadata)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let temp = tempfile::tempdir_in(parent)?;
    let image = temp.path().join(DATABASE_FILE);
    fs::copy(path, &image)?;
    // WAL 或热回滚日志可能含已提交页面。SHM 是派生索引，由暂存库自己重建。
    for suffix in ["-wal", "-journal"] {
        let original_sidecar = append_suffix(path, suffix);
        match fs::symlink_metadata(&original_sidecar) {
            Ok(metadata) => {
                require_regular(&metadata)?;
                fs::copy(original_sidecar, append_suffix(&image, suffix))?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    let migration =
        if SqliteStore::needs_startup_migration_backup(&image).map_err(io::Error::other)? {
            // 发布完成的升级前快照后，才允许 SQLx 修改探测副本或主库。
            Some(migration_backup::prepare(path, &image, backups)?)
        } else {
            None
        };
    // 打开和迁移成功后仍可能存在坏页或索引损坏，在触及原库前检查副本。
    SqliteStore::open(image)
        .and_then(|store| {
            store.validate_sqlite_structure()?;
            store.validate_critical_schema()
        })
        .map_err(io::Error::other)?;
    Ok(migration)
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    PathBuf::from(name)
}

/// 调用方持有服务实例锁。恢复过程只在受控的维护目录发布备份副本。
pub(super) fn recover_with_deletion_fence(
    data_dir: &Path,
    fence: &SessionDeletionFence,
) -> io::Result<Option<MaintenanceRecovery>> {
    if !fence
        .allows_automatic_recovery()
        .map_err(io::Error::other)?
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "session deletion fence backfill is incomplete",
        ));
    }
    recover_candidate(data_dir, Some(fence))
}

#[cfg(test)]
pub(super) fn recover_latest_backup(data_dir: &Path) -> io::Result<Option<MaintenanceRecovery>> {
    recover_candidate(data_dir, None)
}

fn recover_candidate(
    data_dir: &Path,
    fence: Option<&SessionDeletionFence>,
) -> io::Result<Option<MaintenanceRecovery>> {
    if !plain_directory(data_dir)? {
        return Err(invalid_directory());
    }
    let backups = data_dir.join("backups");
    let candidates =
        continuous::recovery_candidates(&backups, recovery_candidates(&backups, is_backup_name)?);
    if candidates.is_empty() {
        return Ok(None);
    }

    let database = data_dir.join("db");
    ensure_directory(&database)?;
    let deleted = match fence {
        Some(fence) => fence.known_deletions(),
        None => open_deletion_fence(&database)?.known_deletions(),
    }
    .map_err(io::Error::other)?;
    let maintenance = database.join("maintenance");
    ensure_directory(&maintenance)?;
    let wal_root = data_dir.join("backups/trusted-wal-v1");
    let deadline = Instant::now() + WAL_REPLAY_BUDGET;
    for candidate in candidates {
        match candidate {
            continuous::RecoveryCandidate::Daily {
                name,
                directory,
                manifest,
                ..
            } => {
                if super::backup_catalog::is_migration_name(&name)
                    && let Err(error) =
                        migration_backup::verify_binding(&directory, &manifest, move || {
                            Instant::now() >= deadline
                        })
                {
                    tracing::warn!(backup_id = %name, kind = ?error.kind(), "migration archive does not match its recovery image");
                    continue;
                }
                match trusted_wal::restore(
                    &wal_root,
                    &directory,
                    &manifest,
                    &maintenance,
                    deadline,
                    &deleted,
                ) {
                    Ok(Some(recovered)) => return Ok(Some(recovered)),
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(backup_id = %name, kind = ?error.kind(), "trusted WAL replay rejected during startup recovery");
                    }
                }
                match restore_candidate(&directory, &maintenance, manifest, &deleted) {
                    Ok(recovered) => return Ok(Some(recovered)),
                    Err(error) => {
                        tracing::warn!(backup_id = %name, kind = ?error.kind(), "backup was rejected during startup recovery")
                    }
                }
            }
            other => match other.restore(&maintenance, deadline, &deleted) {
                Ok(Some(recovered)) => return Ok(Some(recovered)),
                Ok(None) => (),
                Err(error) => {
                    tracing::warn!(kind = ?error.kind(), "continuous WAL recovery candidate rejected")
                }
            },
        }
    }
    Ok(None)
}

fn restore_candidate(
    directory: &Path,
    maintenance: &Path,
    manifest: BackupManifest,
    deleted: &DeletedSessionDigests,
) -> io::Result<MaintenanceRecovery> {
    // 清单已验证 SHA-256 的字符集，摘要作为文件名既限定位置也允许重启幂等复用。
    let path = maintenance.join(format!("{}.sqlite", manifest.sha256));
    let store = SqliteStore::open_maintenance_backup_guarded(
        directory.join(DATABASE_FILE),
        &manifest,
        &path,
        SNAPSHOT_SCHEMA_VERSION,
        Some(deleted),
    )
    .map_err(io::Error::other)?;
    Ok(MaintenanceRecovery {
        store,
        path,
        manifest,
    })
}

pub(super) fn open_deletion_fence(database: &Path) -> io::Result<SessionDeletionFence> {
    if !plain_directory(database)? {
        return Err(invalid_directory());
    }
    let path = database.join(DELETION_FENCE_FILE);
    for suffix in ["-journal", "-wal", "-shm"] {
        match fs::symlink_metadata(append_suffix(&path, suffix)) {
            Ok(metadata) => require_regular(&metadata)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    SessionDeletionFence::open(&path).map_err(io::Error::other)
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    match created {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if !plain_directory(path)? {
        return Err(invalid_directory());
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/service/backup_recovery/tests.rs"]
mod tests;
