//! 按 SQLite WAL 代际建立基线、增量捕获并发布可重放的清单。

use super::{
    BackupControl, BackupError, BackupManifest, SqliteStore, StorageError, WalArchive, copy_pages,
    create_online_backup, digest, sidecars,
    wal_replay::{self, LiveTail, MAX_DATABASE_BYTES, MAX_WAL_BYTES, stage_segment},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

const BASE: &str = "database.sqlite";
const BASE_MANIFEST: &str = "manifest.json";
const MAX_SEGMENTS: usize = 128;
const MAX_MARKER_BYTES: u64 = 8 * 1024 * 1024;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_storage";

/// io::Error 的稳定分类，避免把错误原文或路径带进日志。
fn io_error_kind(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::AlreadyExists => "already_exists",
        io::ErrorKind::InvalidInput => "invalid_input",
        io::ErrorKind::Interrupted => "interrupted",
        io::ErrorKind::UnexpectedEof => "unexpected_eof",
        io::ErrorKind::TimedOut => "timed_out",
        io::ErrorKind::WouldBlock => "would_block",
        io::ErrorKind::WriteZero => "write_zero",
        _ => "io_failure",
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/storage/backup/wal_capture/tests.rs"]
mod tests;
mod writer;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WalCaptureRecord {
    pub base: BackupManifest,
    pub archive: WalArchive,
    pub replayed: BackupManifest,
    pub captured_at_unix_millis: u64,
}

pub struct WalGeneration {
    generation: String,
    source: PathBuf,
    source_version: i64,
    directory: PathBuf,
    page_size: usize,
    base: BackupManifest,
    archive: WalArchive,
    tail: Option<LiveTail>,
}

impl SqliteStore {
    /// 先持久化新基线，再截断主 WAL。失败时旧归档仍可独立恢复。
    pub fn begin_wal_generation(
        &self,
        directory: &Path,
        expected_schema: &str,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<WalGeneration, BackupError> {
        let control = BackupControl::recoverable(expected_schema, cancelled);
        let writer = self.connection.lock().map_err(|_| StorageError::Poisoned)?;
        begin(&writer, directory, &control, None)
    }
}

fn begin(
    writer: &Connection,
    directory: &Path,
    control: &BackupControl<'_>,
    predecessor_sha256: Option<&str>,
) -> Result<WalGeneration, BackupError> {
    let source = database_path(writer)?;
    let source_version = writer::data_version(writer)?;
    let page_count: u64 = writer.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let current_page_size: u64 = writer.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    if page_count.saturating_mul(current_page_size) > MAX_DATABASE_BYTES {
        return Err(BackupError::Invalid(
            "WAL base exceeds the recovery byte limit".into(),
        ));
    }
    let base_path = directory.join(BASE);
    let base = create_online_backup(&base_path, control, |image| {
        copy_pages(writer, image, control)
    })?;
    if predecessor_sha256.is_some_and(|expected| expected != base.sha256) {
        return Err(BackupError::Invalid(
            "new WAL base differs from the preceding sealed image".into(),
        ));
    }
    let copy = NamedTempFile::new_in(directory)?;
    fs::copy(&base_path, copy.path())?;
    let page_size = wal_replay::prepare_base(copy.path())?;
    let wal_mode_base_sha256 = digest(&mut File::open(copy.path())?, control)?;
    base.write_json(directory.join(BASE_MANIFEST))?;
    sync_directory(directory)?;
    control.check()?;
    // 只有基线与截断属于同一数据版本时才允许使用新代。
    let generation = writer::activate(writer, source_version)?;
    let archive = WalArchive {
        format_version: 1,
        base_sha256: base.sha256.clone(),
        wal_mode_base_sha256,
        final_image_sha256: String::new(),
        segments: Vec::new(),
    };
    Ok(WalGeneration {
        generation,
        source,
        source_version,
        directory: directory.to_owned(),
        page_size,
        base,
        archive,
        tail: None,
    })
}

impl WalGeneration {
    /// 当前活动归档目录。保留任务必须跳过该目录。
    pub fn archive_directory(&self) -> &Path {
        &self.directory
    }

    pub fn base_manifest(&self) -> &BackupManifest {
        &self.base
    }

    pub fn should_rotate(&self) -> bool {
        // 预留仅在轮换时使用的尾片，覆盖发布前与最后一次采集之间的提交。
        self.archive.segments.len() >= MAX_SEGMENTS - 1
            || self.archive.segments.last().is_some_and(|segment| {
                segment
                    .last_frame
                    .saturating_mul(self.page_size as u64 + 24)
                    >= 32 * 1024 * 1024
            })
    }

    /// 新片段不可变，校验末态后用一次原子替换发布新清单。
    pub fn capture(
        &mut self,
        store: &SqliteStore,
        expected_schema: &str,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Option<WalCaptureRecord>, BackupError> {
        self.capture_with_limit(store, expected_schema, cancelled, MAX_WAL_BYTES)
    }

    fn capture_with_limit(
        &mut self,
        store: &SqliteStore,
        expected_schema: &str,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
        max_wal_bytes: u64,
    ) -> Result<Option<WalCaptureRecord>, BackupError> {
        let control = BackupControl::recoverable(expected_schema, cancelled);
        control.check()?;
        let mut stage = NamedTempFile::new_in(&self.directory)?;
        let pending = {
            let writer = store
                .connection
                .lock()
                .map_err(|_| StorageError::Poisoned)?;
            self.read_pending(&writer, &mut stage, &control, max_wal_bytes)?
        };
        self.publish(stage, pending, &control, MAX_SEGMENTS)
    }

    /// 持写锁封存旧代尾片并建立新代基线，禁止提交落在两代边界之间。
    pub fn rotate(
        &mut self,
        store: &SqliteStore,
        directory: &Path,
        expected_schema: &str,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<(Self, Option<WalCaptureRecord>), BackupError> {
        let control = BackupControl::recoverable(expected_schema, cancelled);
        let writer = store
            .connection
            .lock()
            .map_err(|_| StorageError::Poisoned)?;
        let mut stage = NamedTempFile::new_in(&self.directory)?;
        let pending = self.read_pending(&writer, &mut stage, &control, MAX_WAL_BYTES)?;
        let previous_tail = self.publish(stage, pending, &control, MAX_SEGMENTS)?;
        let predecessor = self
            .tail
            .is_some()
            .then_some(self.archive.final_image_sha256.as_str());
        let next = begin(&writer, directory, &control, predecessor)?;
        Ok((next, previous_tail))
    }

    fn read_pending(
        &self,
        writer: &Connection,
        stage: &mut NamedTempFile,
        control: &BackupControl<'_>,
        max_wal_bytes: u64,
    ) -> Result<Option<PendingSegment>, BackupError> {
        if database_path(writer)? != self.source {
            return Err(BackupError::Invalid(
                "live WAL writer source changed".into(),
            ));
        }
        if writer::current_generation(writer)? != self.generation {
            return Err(BackupError::WalSourceChanged);
        }
        if writer::data_version(writer)? != self.source_version {
            // 另一连接可能已经检查点并重用 WAL，当前物理帧不能再与旧基线拼接。
            return Err(BackupError::WalSourceChanged);
        }
        let source = sidecars(&self.source).next().expect("WAL sidecar path");
        let captured_at = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let captured_at_unix_millis = u64::try_from(captured_at.as_millis()).map_err(|_| {
            BackupError::Invalid("WAL capture clock exceeds available range".into())
        })?;
        let pending = stage_segment(
            &source,
            self.page_size,
            self.tail,
            stage,
            control,
            max_wal_bytes,
        );
        if writer::data_version(writer)? != self.source_version {
            return Err(BackupError::WalSourceChanged);
        }
        Ok(pending?.map(|(tail, segment)| PendingSegment {
            tail,
            segment,
            captured_at_unix_millis,
        }))
    }

    fn publish(
        &mut self,
        mut stage: NamedTempFile,
        pending: Option<PendingSegment>,
        control: &BackupControl<'_>,
        max_segments: usize,
    ) -> Result<Option<WalCaptureRecord>, BackupError> {
        let Some(PendingSegment {
            tail,
            mut segment,
            captured_at_unix_millis,
        }) = pending
        else {
            return Ok(None);
        };
        let mut archive = self.archive.clone();
        let superseded = if archive.segments.len() == max_segments {
            // 轮换失败后可以继续在旧代扩充最后一个片段，之前公布的片段仍然不可变。
            let previous = archive.segments.pop().expect("segment limit is positive");
            let previous_path = self.directory.join(format!("{}.wal", previous.sha256));
            stage = merge_last_segment(&previous_path, &previous, stage, &self.directory, control)?;
            segment.first_frame = previous.first_frame;
            segment.sha256 = digest(stage.as_file_mut(), control)?;
            Some(previous_path)
        } else {
            None
        };
        let mut segment_paths = archive
            .segments
            .iter()
            .map(|item| self.directory.join(format!("{}.wal", item.sha256)))
            .collect::<Vec<_>>();
        segment_paths.push(stage.path().to_owned());
        let segment_path = self.directory.join(format!("{}.wal", segment.sha256));
        archive.segments.push(segment);
        let replay = tempfile::tempdir_in(&self.directory)?;
        let replayed = wal_replay::replay(
            &self.directory.join(BASE),
            &self.base,
            &archive,
            &segment_paths,
            &replay.path().join(BASE),
            control,
            None,
        )?;
        archive.final_image_sha256.clone_from(&replayed.sha256);
        let record = WalCaptureRecord {
            base: self.base.clone(),
            archive,
            replayed,
            captured_at_unix_millis,
        };
        control.check()?;
        match stage.persist_noclobber(&segment_path) {
            Ok(_) => (),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                if digest(&mut File::open(&segment_path)?, control)?
                    != record.archive.segments.last().expect("new segment").sha256
                {
                    return Err(BackupError::Invalid(
                        "existing WAL segment differs from staged bytes".into(),
                    ));
                }
            }
            Err(error) => return Err(error.error.into()),
        }
        sync_directory(&self.directory)?;
        let mut marker = NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer(marker.as_file_mut(), &record)?;
        marker.write_all(b"\n")?;
        if marker.as_file().metadata()?.len() > MAX_MARKER_BYTES {
            return Err(BackupError::Invalid(
                "continuous WAL record exceeds byte limit".into(),
            ));
        }
        marker.as_file().sync_all()?;
        marker
            .persist(self.directory.join("archive.json"))
            .map_err(|failure| failure.error)?;
        sync_directory(&self.directory)?;
        // 目录同步完成后再推进内存游标。同步失败时保留旧游标和旧片段，允许重试。
        self.tail = Some(tail);
        self.archive = record.archive.clone();
        let mut removal_failure = None;
        if let Some(superseded) = superseded {
            // 只保留稳定分类和文件名摘要，路径与 io::Error 原文都不进日志。
            let name = superseded
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            if let Err(error) = fs::remove_file(&superseded) {
                removal_failure = Some((error.kind(), name));
            }
        }
        if let Some((kind, name)) = removal_failure {
            // 采集按周期运转，删除权限持续不可用时每次轮转都会失败：持续状态只记 DEBUG。
            agent_telemetry::event!(Debug, "superseded_wal_segment_not_removed");
            tracing::debug!(
                target: LOG_TARGET,
                wal_segment = name.as_deref().unwrap_or("unavailable"),
                "error.type" = io_error_kind(kind),
                "superseded_wal_segment_not_removed"
            );
        }
        Ok(Some(record))
    }
}

fn merge_last_segment(
    previous_path: &Path,
    previous: &super::WalSegment,
    mut following: NamedTempFile,
    directory: &Path,
    control: &BackupControl<'_>,
) -> Result<NamedTempFile, BackupError> {
    let metadata = fs::symlink_metadata(previous_path)?;
    if !metadata.is_file() || metadata.len() > MAX_WAL_BYTES {
        return Err(BackupError::Invalid("WAL segment cannot be merged".into()));
    }
    let mut prefix = File::open(previous_path)?;
    if digest(&mut prefix, control)? != previous.sha256 {
        return Err(BackupError::Invalid(
            "superseded WAL segment differs from its digest".into(),
        ));
    }
    prefix.rewind()?;
    following.as_file_mut().rewind()?;
    let mut merged = NamedTempFile::new_in(directory)?;
    control.copy_stream(&mut prefix.take(metadata.len()), merged.as_file_mut())?;
    control.copy_stream(following.as_file_mut(), merged.as_file_mut())?;
    merged.as_file().sync_all()?;
    Ok(merged)
}

struct PendingSegment {
    tail: LiveTail,
    segment: super::WalSegment,
    captured_at_unix_millis: u64,
}

fn database_path(connection: &Connection) -> Result<PathBuf, BackupError> {
    let path = connection
        .path()
        .filter(|path| !path.is_empty())
        .ok_or_else(|| BackupError::Invalid("WAL capture needs a file-backed writer".into()))?;
    Ok(std::path::absolute(path)?)
}

fn sync_directory(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}
