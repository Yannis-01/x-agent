//! 仅供维护诊断使用的只读备份副本。

use super::{
    BackupControl, BackupError, BackupManifest, SqliteStore, StorageError, copy_validated, digest,
    exists_including_symlink, inspect_database, parent_directory, publish, sidecars,
    validate_manifest_metadata,
};
use crate::storage::DeletedSessionDigests;
use rusqlite::{Connection, Error, ErrorCode, OpenFlags};
use std::{
    fs::{self, File},
    path::Path,
    sync::{Arc, Mutex},
};
use tempfile::NamedTempFile;

impl StorageError {
    /// 只在结构化损坏或恢复错误下允许回退。锁争用、权限和磁盘错误原样返回。
    pub fn is_recoverable_open_failure(&self) -> bool {
        matches!(self, Self::Recovery(_))
            || matches!(
                self,
                Self::RuntimeFault(crate::storage::RuntimeStorageFault::CriticalSchemaMissing)
            )
            || matches!(self, Self::Migration(error) if crate::storage::migration::allows_backup_recovery(error))
            || matches!(self, Self::Sqlite(Error::SqliteFailure(error, _))
                if matches!(error.code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase))
    }
}

impl SqliteStore {
    /// 只在新位置发布校验通过的备份；已有副本须匹配清单字节才允许只读复用。
    pub fn open_maintenance_backup(
        source: impl AsRef<Path>,
        expected: &BackupManifest,
        destination: impl AsRef<Path>,
        expected_snapshot_schema: &str,
    ) -> Result<Self, BackupError> {
        Self::open_maintenance_backup_guarded(
            source,
            expected,
            destination,
            expected_snapshot_schema,
            None,
        )
    }

    /// 校验已删除 Session 的独立护栏后才发布维护副本。
    pub fn open_maintenance_backup_guarded(
        source: impl AsRef<Path>,
        expected: &BackupManifest,
        destination: impl AsRef<Path>,
        expected_snapshot_schema: &str,
        deleted: Option<&DeletedSessionDigests>,
    ) -> Result<Self, BackupError> {
        expected.validate_format()?;
        let destination = destination.as_ref();
        let control = BackupControl::recoverable(expected_snapshot_schema, || false);
        reject_sidecars(destination)?;
        if exists_including_symlink(destination)? {
            validate_existing(destination, expected, &control)?;
        } else {
            let staging_dir = tempfile::tempdir_in(parent_directory(destination))?;
            let mut staged = NamedTempFile::new_in(staging_dir.path())?;
            copy_validated(source.as_ref(), expected, &mut staged, &control)?;
            if deleted.is_some() {
                check_deletion_fence(&open_read_only(staged.path())?, deleted)?;
            }
            staged.as_file().sync_all()?;
            match publish(staged, destination) {
                // 即使调用方没有持锁，也只能复用已经完整发布的同一份镜像。
                Err(BackupError::DestinationOccupied(_)) => {
                    reject_sidecars(destination)?;
                    validate_existing(destination, expected, &control)?;
                }
                result => result?,
            }
        }

        // 维护入口不执行 schema 初始化或恢复写入，连接本身也拒绝写操作。
        reject_sidecars(destination)?;
        let connection = open_read_only(destination)?;
        check_deletion_fence(&connection, deleted)?;
        Ok(Self {
            runtime_health: None,
            readers: None,
            connection: Arc::new(Mutex::new(connection)),
            snapshot_thresholds: Default::default(),
            snapshot_commit_notifier: None,
            write_observer: None,
            queue_limit: crate::storage::QUEUE_LIMIT,
            fact_delivery: Default::default(),
        })
    }
}

fn check_deletion_fence(
    connection: &Connection,
    deleted: Option<&DeletedSessionDigests>,
) -> Result<(), BackupError> {
    if let Some(deleted) = deleted
        && !deleted.excludes_image(connection)?
    {
        return Err(BackupError::Invalid(
            "backup includes an independently fenced session".into(),
        ));
    }
    Ok(())
}

fn open_read_only(path: &Path) -> Result<Connection, BackupError> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

fn reject_sidecars(destination: &Path) -> Result<(), BackupError> {
    for path in sidecars(destination) {
        if exists_including_symlink(&path)? {
            return Err(BackupError::DestinationOccupied(path));
        }
    }
    Ok(())
}

fn validate_existing(
    destination: &Path,
    expected: &BackupManifest,
    control: &BackupControl<'_>,
) -> Result<(), BackupError> {
    let metadata = fs::symlink_metadata(destination)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(BackupError::DestinationOccupied(destination.to_owned()));
        }
    }
    if !metadata.is_file() || metadata.len() != expected.file_size_bytes {
        return Err(BackupError::DestinationOccupied(destination.to_owned()));
    }
    let mut existing = File::open(destination)?;
    if digest(&mut existing, control)? != expected.sha256 {
        return Err(BackupError::DestinationOccupied(destination.to_owned()));
    }
    validate_manifest_metadata(inspect_database(destination, control)?, expected)
}
