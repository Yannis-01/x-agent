//! 从运维人员明确放置的归档恢复同一全量基线上的已提交帧。

use super::{
    DATABASE_FILE, MaintenanceRecovery, SNAPSHOT_SCHEMA_VERSION, invalid_directory,
    plain_directory, require_regular, restore_candidate,
};
use codeagent_plugin_session_management::storage::{
    BackupManifest, DeletedSessionDigests, SqliteStore, WalArchive,
};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    time::Instant,
};

const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_SEGMENTS: usize = 128;

pub(super) fn restore(
    root: &Path,
    bundle: &Path,
    base: &BackupManifest,
    maintenance: &Path,
    deadline: Instant,
    deleted: &DeletedSessionDigests,
) -> io::Result<Option<MaintenanceRecovery>> {
    if Instant::now() >= deadline || !optional_directory(root)? {
        return Ok(None);
    }
    // 全量清单已经校验摘要字符集，因此目录只能绑定这份基线。
    let archive_directory = root.join(&base.sha256);
    if !optional_directory(&archive_directory)? {
        return Ok(None);
    }
    let archive = read_manifest(&archive_directory.join("archive.json"))?;
    if archive.format_version != 1
        || archive.base_sha256 != base.sha256
        || archive.segments.is_empty()
        || archive.segments.len() > MAX_SEGMENTS
    {
        return Err(invalid(
            "trusted WAL manifest does not match the backup base",
        ));
    }
    let segments = (1..=archive.segments.len())
        .map(|index| archive_directory.join(format!("segment-{index:04}.wal")))
        .collect::<Vec<_>>();
    for segment in &segments {
        require_regular(&fs::symlink_metadata(segment)?)?;
    }
    let stage = tempfile::tempdir_in(maintenance)?;
    let mut manifest = SqliteStore::replay_wal_archive(
        bundle.join(DATABASE_FILE),
        base,
        &archive,
        &segments,
        stage.path().join(DATABASE_FILE),
        SNAPSHOT_SCHEMA_VERSION,
        move || Instant::now() >= deadline,
    )
    .map_err(io::Error::other)?;
    if Instant::now() >= deadline {
        return Ok(None);
    }
    // 报告沿用全量备份完成时间，游标则来自已经过校验的增量末态。
    manifest.completed_at_unix_seconds = base.completed_at_unix_seconds;
    restore_candidate(stage.path(), maintenance, manifest, deleted).map(Some)
}

fn read_manifest(path: &Path) -> io::Result<WalArchive> {
    require_regular(&fs::symlink_metadata(path)?)?;
    let file = File::open(path)?;
    require_regular(&file.metadata()?)?;
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_MANIFEST_BYTES as usize {
        return Err(invalid("trusted WAL manifest exceeds the byte limit"));
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid("trusted WAL manifest is invalid"))
}

fn optional_directory(path: &Path) -> io::Result<bool> {
    match plain_directory(path) {
        Ok(true) => Ok(true),
        Ok(false) => Err(invalid_directory()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
