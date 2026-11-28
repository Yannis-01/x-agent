//! 日备份目录命名、文件清单和完整性验证。

use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use codeagent_plugin_session_management::storage::{BackupError, BackupManifest, SqliteStore};
use std::{
    fs::{self, Metadata},
    io,
    path::{Path, PathBuf},
};

pub(super) mod continuous;

pub(super) const DATABASE_FILE: &str = "database.sqlite";
// 旧版本生成的 WAL 附件没有对应的 SQLite 基础文件，只为读取和清理旧备份识别文件名。
pub(super) const LEGACY_WAL_FILE: &str = "wal.archive";
pub(super) const LEGACY_WAL_MANIFEST_FILE: &str = "wal-manifest.json";
pub(super) const MANIFEST_FILE: &str = "manifest.json";
pub(super) const PREFIX: &str = "daily-";
pub(super) const MANUAL_PREFIX: &str = "manual-";
pub(super) const MIGRATION_PREFIX: &str = "migration-";
pub(super) const MIGRATION_BASE_FILE: &str = "before-migration.sqlite";
pub(super) const MIGRATION_WAL_FILE: &str = "before-migration.sqlite-wal";
pub(super) const MIGRATION_JOURNAL_FILE: &str = "before-migration.sqlite-journal";
pub(super) const MIGRATION_FILES_MANIFEST: &str = "before-migration.json";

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

pub(super) fn is_backup_name(name: &str) -> bool {
    date_suffix(name).is_some() || is_manual_name(name) || is_migration_name(name)
}

pub(super) fn is_manual_name(name: &str) -> bool {
    has_digest_suffix(name, MANUAL_PREFIX)
}

pub(super) fn is_migration_name(name: &str) -> bool {
    has_digest_suffix(name, MIGRATION_PREFIX)
}

fn has_digest_suffix(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|suffix| {
        suffix.len() == 64
            && suffix
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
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

pub(super) fn date_suffix(name: &str) -> Option<&str> {
    let date = name.strip_prefix(PREFIX)?;
    let bytes = date.as_bytes();
    if bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, &byte)| {
            if matches!(index, 4 | 7) {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
    {
        valid_date(date).then_some(date)
    } else {
        None
    }
}

pub(super) fn require_regular(metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_file() || reparse_or_symlink(metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "database recovery requires an ordinary file",
        ));
    }
    Ok(())
}

pub(super) fn plain_directory(path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    Ok(metadata.is_dir() && !reparse_or_symlink(&metadata))
}

fn reparse_or_symlink(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

pub(super) fn invalid_directory() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "backup recovery requires a local regular directory",
    )
}

fn valid_date(date: &str) -> bool {
    // 调用前已经校验 ASCII 结构。此处排除无法由每日备份生成的无效日历日期。
    let year: u16 = date[..4].parse().expect("validated date digits");
    let month: u8 = date[5..7].parse().expect("validated date digits");
    let day: u8 = date[8..].parse().expect("validated date digits");
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let last_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year != 0 && (1..=last_day).contains(&day)
}
