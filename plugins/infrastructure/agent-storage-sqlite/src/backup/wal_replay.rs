//! 对已绑定全量基线的原生 WAL 分段进行私有回放。

use super::{
    BackupControl, BackupError, BackupManifest, SqliteStore, copy_validated,
    create_file_backup_with_control, digest, ensure_destination_empty, parent_directory, publish,
    sidecars,
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempPath};

mod frames;
mod live;
pub(super) use live::{LiveTail, stage_segment};

pub(super) const MAX_DATABASE_BYTES: u64 = 1024 * 1024 * 1024;
pub(super) const MAX_WAL_BYTES: u64 = 256 * 1024 * 1024;

/// 一代 WAL 的分段清单，从第一个物理帧起连续归档。摘要由受信任的归档方生成。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WalArchive {
    pub format_version: u32,
    pub base_sha256: String,
    pub wal_mode_base_sha256: String,
    pub final_image_sha256: String,
    pub segments: Vec<WalSegment>,
}

/// 范围为一基、两端含边界。首段含 WAL 头，各段结束于事务提交帧。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WalSegment {
    pub first_frame: u64,
    pub last_frame: u64,
    pub sha256: String,
}

impl SqliteStore {
    /// 原生回放仅访问私有副本。末态摘要和恢复扫描均通过后，才发布独立镜像。
    pub fn replay_wal_archive(
        base: impl AsRef<Path>,
        base_manifest: &BackupManifest,
        archive: &WalArchive,
        segment_paths: &[PathBuf],
        destination: impl AsRef<Path>,
        expected_snapshot_schema: &str,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<BackupManifest, BackupError> {
        let control = BackupControl::recoverable(expected_snapshot_schema, cancelled);
        let destination = destination.as_ref();
        control.check()?;
        validate_archive(archive, base_manifest, segment_paths.len())?;
        let result = replay(
            base.as_ref(),
            base_manifest,
            archive,
            segment_paths,
            destination,
            &control,
            Some(&archive.final_image_sha256),
        )?;
        Ok(result)
    }
}

/// 采集方使用同一验证与回放路径计算末态摘要。公开恢复入口始终要求摘要匹配。
pub(super) fn replay(
    base: &Path,
    base_manifest: &BackupManifest,
    archive: &WalArchive,
    segment_paths: &[PathBuf],
    destination: &Path,
    control: &BackupControl<'_>,
    expected_result: Option<&str>,
) -> Result<BackupManifest, BackupError> {
    if base_manifest.file_size_bytes > MAX_DATABASE_BYTES {
        return Err(invalid("WAL base exceeds the recovery byte limit"));
    }
    ensure_destination_empty(destination)?;
    let work = tempfile::tempdir_in(parent_directory(destination))?;
    let mut prepared = NamedTempFile::with_prefix_in("wal-base-", work.path())?;
    copy_validated(base, base_manifest, &mut prepared, control)?;
    let page_size = prepare_base(prepared.path())?;
    if digest(prepared.as_file_mut(), control)? != archive.wal_mode_base_sha256 {
        return Err(invalid("WAL-mode base digest differs from archive"));
    }

    let wal_path = sidecars(prepared.path()).next().expect("WAL sidecar path");
    {
        let mut wal = File::create_new(&wal_path)?;
        frames::write_archive(
            segment_paths,
            &archive.segments,
            page_size,
            &mut wal,
            control,
        )?;
        wal.sync_all()?;
    }
    let image = work.path().join("verified.sqlite");
    // 由 SQLite 解释已验证的 WAL，并将可见的已提交页面折入独立镜像。
    let result = create_file_backup_with_control(prepared.path(), &image, control)?;
    if expected_result.is_some_and(|digest| digest != result.sha256) {
        return Err(invalid("replayed backup image digest differs from archive"));
    }
    // 结果仍在私有目录，复用验证过的同一文件进行无覆盖发布。
    let staged = NamedTempFile::from_parts(File::open(&image)?, TempPath::try_from_path(image)?);
    control.check()?;
    publish(staged, destination)?;
    Ok(result)
}

pub(super) fn prepare_base(path: &Path) -> Result<usize, BackupError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let database = Connection::open_with_flags(path, flags)?;
    let mode: String = database.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(invalid("could not prepare the WAL replay base"));
    }
    let page_size: usize = database.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    database.close().map_err(|(_, error)| error)?;
    for sidecar in sidecars(path) {
        if super::exists_including_symlink(&sidecar)? {
            return Err(invalid("WAL replay base already has a sidecar"));
        }
    }
    Ok(page_size)
}

fn validate_archive(
    archive: &WalArchive,
    base: &BackupManifest,
    path_count: usize,
) -> Result<(), BackupError> {
    if archive.format_version != 1
        || archive.base_sha256 != base.sha256
        || !valid_digest(&archive.wal_mode_base_sha256)
        || !valid_digest(&archive.final_image_sha256)
        || path_count == 0
        || archive.segments.len() != path_count
    {
        return Err(invalid("invalid WAL archive lineage or segment set"));
    }
    let mut next = 1;
    for segment in &archive.segments {
        if segment.first_frame != next
            || segment.last_frame < next
            || !valid_digest(&segment.sha256)
        {
            return Err(invalid("invalid or discontinuous WAL frame range"));
        }
        next = segment
            .last_frame
            .checked_add(1)
            .ok_or_else(|| invalid("WAL frame range exceeds supported size"))?;
    }
    Ok(())
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn invalid(detail: &str) -> BackupError {
    BackupError::Invalid(detail.to_owned())
}
