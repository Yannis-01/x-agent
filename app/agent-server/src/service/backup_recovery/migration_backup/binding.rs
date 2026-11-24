//! 用已校验的升级前数据库及日志重新构造已提交视图，绑定归档和恢复镜像。

use super::*;

const MAX_SOURCE_MANIFEST_BYTES: u64 = 1_024;

pub(in crate::service) fn verify_binding(
    directory: &Path,
    manifest: &BackupManifest,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> io::Result<()> {
    let encoded = read_source_manifest(directory)?;
    let files: BTreeMap<String, String> =
        serde_json::from_slice(&encoded).map_err(io::Error::other)?;
    let expected_name = format!(
        "{MIGRATION_PREFIX}{}",
        hex::encode(Sha256::digest(&encoded))
    );
    if directory.file_name().and_then(|name| name.to_str()) != Some(&expected_name)
        || serde_json::to_vec(&files).map_err(io::Error::other)? != encoded
        || !files.contains_key(MIGRATION_BASE_FILE)
    {
        return Err(invalid_archive());
    }
    for name in [MIGRATION_WAL_FILE, MIGRATION_JOURNAL_FILE] {
        if !files.contains_key(name) && fs::symlink_metadata(directory.join(name)).is_ok() {
            return Err(invalid_archive());
        }
    }
    let temp = tempfile::tempdir()?;
    let raw_database = temp.path().join("source.sqlite");
    for (name, sha256) in files {
        let path = match name.as_str() {
            MIGRATION_BASE_FILE => raw_database.clone(),
            MIGRATION_WAL_FILE => append_suffix(&raw_database, "-wal"),
            MIGRATION_JOURNAL_FILE => append_suffix(&raw_database, "-journal"),
            _ => return Err(invalid_archive()),
        };
        if archive_with_cancellation(&directory.join(name), &path, &cancelled)? != sha256 {
            return Err(invalid_archive());
        }
    }
    // 允许 SQLite 在私有副本上恢复热日志，原始归档始终只读。
    SqliteStore::needs_startup_migration_backup(&raw_database).map_err(io::Error::other)?;
    let reinstated = create_image(&raw_database, &temp.path().join(DATABASE_FILE), cancelled)?;
    if reinstated.sha256 != manifest.sha256 {
        return Err(invalid_archive());
    }
    Ok(())
}

pub(super) fn read_source_manifest(directory: &Path) -> io::Result<Vec<u8>> {
    let raw_manifest = directory.join(MIGRATION_FILES_MANIFEST);
    require_regular(&fs::symlink_metadata(&raw_manifest)?)?;
    let mut encoded = Vec::new();
    File::open(&raw_manifest)?
        .take(MAX_SOURCE_MANIFEST_BYTES + 1)
        .read_to_end(&mut encoded)?;
    if encoded.len() as u64 > MAX_SOURCE_MANIFEST_BYTES {
        return Err(invalid_archive());
    }
    Ok(encoded)
}
