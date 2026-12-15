//! 在实例锁内保全升级前数据库、原始日志和经过验证的恢复镜像。

use super::append_suffix;
use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use crate::service::backup_catalog::{
    DATABASE_FILE, MANIFEST_FILE, MIGRATION_BASE_FILE, MIGRATION_FILES_MANIFEST,
    MIGRATION_JOURNAL_FILE, MIGRATION_PREFIX, MIGRATION_WAL_FILE, backup_io_error,
    invalid_directory, plain_directory, read_completed_bundle, require_regular,
};
use codeagent_plugin_session_management::storage::{
    BackupError, BackupManifest, SqliteStore, StorageError,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

mod binding;
pub(in crate::service) use binding::verify_binding;

pub(super) fn prepare(original: &Path, copied: &Path, backups: &Path) -> io::Result<String> {
    fs::create_dir_all(backups)?;
    if !plain_directory(backups)? {
        return Err(invalid_directory());
    }
    let staging = tempfile::tempdir_in(backups)?;
    let mut files = BTreeMap::new();
    files.insert(
        MIGRATION_BASE_FILE,
        archive(original, &staging.path().join(MIGRATION_BASE_FILE))?,
    );
    for (suffix, name) in [
        ("-wal", MIGRATION_WAL_FILE),
        ("-journal", MIGRATION_JOURNAL_FILE),
    ] {
        let input = append_suffix(original, suffix);
        match fs::symlink_metadata(&input) {
            Ok(metadata) => {
                require_regular(&metadata)?;
                files.insert(name, archive(&input, &staging.path().join(name))?);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    let files_manifest = serde_json::to_vec(&files).map_err(io::Error::other)?;
    let signature = hex::encode(Sha256::digest(&files_manifest));
    let name = format!("{MIGRATION_PREFIX}{signature}");
    let destination = backups.join(&name);
    // 先从本次原始状态重新生成已提交镜像，再决定同名归档能否复用。
    let manifest = create_image(copied, &staging.path().join(DATABASE_FILE), || false)?;
    match fs::symlink_metadata(&destination) {
        Ok(_) => {
            let existing = read_completed_bundle(&destination)?;
            if existing.sha256 != manifest.sha256 {
                return Err(invalid_archive());
            }
            SqliteStore::verify_recoverable_backup(
                destination.join(DATABASE_FILE),
                &existing,
                SNAPSHOT_SCHEMA_VERSION,
                || false,
            )
            .map_err(map_snapshot_error)?;
            if binding::read_source_manifest(&destination)? != files_manifest {
                return Err(invalid_archive());
            }
            for (name, expected) in files {
                let file = File::open(destination.join(name))?;
                if checksum(file, io::sink(), &|| false)? != expected {
                    return Err(invalid_archive());
                }
            }
            return Ok(name);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    manifest
        .write_json(staging.path().join(MANIFEST_FILE))
        .map_err(backup_io_error)?;
    let mut raw_manifest = File::create(staging.path().join(MIGRATION_FILES_MANIFEST))?;
    raw_manifest.write_all(&files_manifest)?;
    raw_manifest.sync_all()?;
    drop(raw_manifest);
    #[cfg(unix)]
    File::open(staging.path())?.sync_all()?;
    fs::rename(staging.path(), destination)?;
    #[cfg(unix)]
    File::open(backups)?.sync_all()?;
    Ok(name)
}

fn archive(input: &Path, output: &Path) -> io::Result<String> {
    archive_with_cancellation(input, output, &|| false)
}

fn archive_with_cancellation(
    input: &Path,
    output: &Path,
    cancelled: &impl Fn() -> bool,
) -> io::Result<String> {
    require_regular(&fs::symlink_metadata(input)?)?;
    let mut file = File::create(output)?;
    let hash = checksum(File::open(input)?, &mut file, cancelled)?;
    file.sync_all()?;
    Ok(hash)
}

fn checksum(
    mut input: impl Read,
    mut output: impl Write,
    cancelled: &impl Fn() -> bool,
) -> io::Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = [0; 16 * 1024];
    loop {
        if cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                BackupError::Cancelled,
            ));
        }
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
    }
    Ok(hex::encode(digest.finalize()))
}

fn create_image(
    source: &Path,
    destination: &Path,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> io::Result<BackupManifest> {
    // 从独立副本读取已提交视图，避免恢复热日志或创建 SHM 时接触原数据库文件。
    SqliteStore::create_recoverable_file_backup(
        source,
        destination,
        SNAPSHOT_SCHEMA_VERSION,
        cancelled,
    )
    .map_err(map_snapshot_error)
}

fn invalid_archive() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "pre-migration archive hash does not match",
    )
}

fn map_snapshot_error(error: BackupError) -> io::Error {
    match error {
        BackupError::Invalid(_) => io::Error::other(StorageError::Recovery(error.to_string())),
        BackupError::Storage(error) => io::Error::other(error),
        BackupError::Sqlite(error) => io::Error::other(StorageError::Sqlite(error)),
        error => backup_io_error(error),
    }
}
