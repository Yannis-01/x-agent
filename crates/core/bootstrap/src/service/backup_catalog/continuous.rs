//! 服务生成的 WAL 代际目录、清单读取与保留清理。

use super::{DATABASE_FILE, MANIFEST_FILE, invalid_directory, plain_directory, require_regular};
use codeagent_plugin_session_management::storage::{BackupManifest, WalCaptureRecord};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const ROOT: &str = "continuous-wal-v1";
const PREFIX: &str = "generation-";
const ARCHIVE: &str = "archive.json";
const COVERAGE_GAP: &str = "coverage-gap.json";
const MANIFEST_LIMIT: u64 = 8 * 1024 * 1024;

mod retention;
pub(crate) use retention::{finish_removal, pending_removals, remove_generation};

pub(crate) struct Candidate {
    pub(crate) path: PathBuf,
    pub(crate) base: BackupManifest,
    pub(crate) record: Option<WalCaptureRecord>,
}

impl Candidate {
    pub(crate) fn recovered_at(&self) -> u64 {
        self.record
            .as_ref()
            .map_or(self.base.completed_at_unix_seconds, |record| {
                record.replayed.completed_at_unix_seconds
            })
    }
}

pub(crate) fn create_generation(backups: &Path) -> io::Result<tempfile::TempDir> {
    ensure_directory(backups)?;
    let root = backups.join(ROOT);
    ensure_directory(&root)?;
    let directory = tempfile::Builder::new().prefix(PREFIX).tempdir_in(&root)?;
    #[cfg(unix)]
    {
        File::open(&root)?.sync_all()?;
        File::open(backups)?.sync_all()?;
    }
    Ok(directory)
}

#[derive(Clone, Copy)]
pub(crate) enum CoverageGapReason {
    CaptureLimitExceeded,
    SourceGenerationChanged,
}

impl CoverageGapReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::CaptureLimitExceeded => "wal_capture_limit_exceeded",
            Self::SourceGenerationChanged => "wal_source_generation_changed",
        }
    }
}

pub(crate) fn mark_coverage_gap(directory: &Path, reason: CoverageGapReason) -> io::Result<()> {
    let mut marker = File::create_new(directory.join(COVERAGE_GAP))?;
    writeln!(marker, "{{\"reason\":\"{}\"}}", reason.as_str())?;
    marker.sync_all()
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
        if !generation_name(&entry.file_name().to_string_lossy()) || !entry.file_type()?.is_dir() {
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
    if database.len() != base.file_size_bytes {
        return Err(invalid("WAL generation base size differs from manifest"));
    }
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
    let mut bytes = Vec::new();
    file.take(MANIFEST_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(invalid("continuous WAL record exceeds byte limit"));
    }
    let record: WalCaptureRecord = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if record.base != *base
        || record.archive.format_version != 1
        || record.archive.base_sha256 != base.sha256
        || record.archive.final_image_sha256 != record.replayed.sha256
        || record.archive.segments.is_empty()
        || record.archive.segments.len() > 128
        || record.replayed.completed_at_unix_seconds < base.completed_at_unix_seconds
        || !(base.completed_at_unix_seconds..=record.replayed.completed_at_unix_seconds)
            .contains(&(record.captured_at_unix_millis / 1_000))
        || record
            .archive
            .segments
            .iter()
            .any(|segment| !sha256(&segment.sha256))
    {
        return Err(invalid("continuous WAL record lineage is invalid"));
    }
    Ok(record)
}

fn generation_name(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|suffix| {
        suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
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
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    if !plain_directory(path)? {
        return Err(invalid_directory());
    }
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
