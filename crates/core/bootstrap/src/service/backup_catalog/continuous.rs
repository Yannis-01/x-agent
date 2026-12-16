//! 服务生成的 WAL 代际目录、清单读取与保留清理。

use super::{DATABASE_FILE, MANIFEST_FILE, invalid_directory, plain_directory, require_regular};
use codeagent_plugin_session_management::storage::{BackupManifest, WalCaptureRecord};
use codeagent_plugin_updates_and_operations::backup::continuous::{
    ARCHIVE, ArchiveLineage, ROOT, is_generation_name, read_archive_record, recovered_at,
    validate_base_size,
};
pub(crate) use codeagent_plugin_updates_and_operations::backup::continuous::{
    CoverageGapReason, create_generation, finish_removal, mark_coverage_gap, pending_removals,
    remove_generation,
};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

pub(crate) struct Candidate {
    pub(crate) path: PathBuf,
    pub(crate) base: BackupManifest,
    pub(crate) record: Option<WalCaptureRecord>,
}

impl Candidate {
    pub(crate) fn recovered_at(&self) -> u64 {
        recovered_at(
            self.base.completed_at_unix_seconds,
            self.record
                .as_ref()
                .map(|record| record.replayed.completed_at_unix_seconds),
        )
    }
}

pub(crate) fn candidates(backups: &Path) -> io::Result<Vec<Candidate>> {
    let root = backups.join(ROOT);
    match plain_directory(&root) {
        Ok(true) => (),
        Ok(false) => return Err(invalid_directory()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let mut candidates = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if !is_generation_name(&entry.file_name().to_string_lossy()) || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let path = entry.path();
        match read_candidate(path) {
            Ok(candidate) => candidates.push(candidate),
            Err(error) => tracing::warn!(kind = ?error.kind(), "continuous WAL base was rejected"),
        }
    }
    Ok(candidates)
}

fn read_candidate(path: PathBuf) -> io::Result<Candidate> {
    if !plain_directory(&path)? {
        return Err(invalid_directory());
    }
    let base_path = path.join(MANIFEST_FILE);
    require_regular(&fs::symlink_metadata(&base_path)?)?;
    let database = fs::symlink_metadata(path.join(DATABASE_FILE))?;
    require_regular(&database)?;
    let base = BackupManifest::read_json(base_path).map_err(io::Error::other)?;
    validate_base_size(database.len(), base.file_size_bytes)?;
    let record = match read_archive(&path.join(ARCHIVE), &base) {
        Ok(record) => Some(record),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "continuous WAL manifest was rejected");
            None
        }
    };
    Ok(Candidate { path, base, record })
}

fn read_archive(path: &Path, base: &BackupManifest) -> io::Result<WalCaptureRecord> {
    require_regular(&fs::symlink_metadata(path)?)?;
    let file = File::open(path)?;
    require_regular(&file.metadata()?)?;
    let record: WalCaptureRecord = read_archive_record(file)?;
    ArchiveLineage {
        base_matches: record.base == *base,
        format_version: record.archive.format_version,
        base_sha256: &base.sha256,
        archive_base_sha256: &record.archive.base_sha256,
        final_image_sha256: &record.archive.final_image_sha256,
        replayed_sha256: &record.replayed.sha256,
        base_completed_at: base.completed_at_unix_seconds,
        replayed_completed_at: record.replayed.completed_at_unix_seconds,
        captured_at_millis: record.captured_at_unix_millis,
    }
    .validate(
        record
            .archive
            .segments
            .iter()
            .map(|segment| segment.sha256.as_str()),
    )?;
    Ok(record)
}
