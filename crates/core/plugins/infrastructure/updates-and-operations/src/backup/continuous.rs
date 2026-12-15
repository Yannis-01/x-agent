//! 连续 WAL 代际目录、归档校验、覆盖缺口标记与保留清理。

use super::catalog::{
    DATABASE_FILE, MANIFEST_FILE, invalid_directory, plain_directory, require_regular,
};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::TempDir;

pub const ROOT: &str = "continuous-wal-v1";
pub const PREFIX: &str = "generation-";
pub const ARCHIVE: &str = "archive.json";
pub const COVERAGE_GAP: &str = "coverage-gap.json";

const MANIFEST_LIMIT: u64 = 8 * 1024 * 1024;
const RETIRED_PREFIX: &str = "retired-";
const PAYLOAD: &str = "generation";
const INTENT: &str = "retention-intent";
const INTENT_BYTES: &[u8] = b"retired-by-retention-v1\n";

#[derive(Clone, Copy)]
pub enum CoverageGapReason {
    CaptureLimitExceeded,
    SourceGenerationChanged,
}

impl CoverageGapReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CaptureLimitExceeded => "wal_capture_limit_exceeded",
            Self::SourceGenerationChanged => "wal_source_generation_changed",
        }
    }
}

pub fn create_generation(backups: &Path) -> io::Result<TempDir> {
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

pub fn mark_coverage_gap(directory: &Path, reason: CoverageGapReason) -> io::Result<()> {
    let mut marker = File::create_new(directory.join(COVERAGE_GAP))?;
    writeln!(marker, "{{\"reason\":\"{}\"}}", reason.as_str())?;
    marker.sync_all()
}

pub fn is_generation_name(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|suffix| {
        suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

pub fn is_sha256_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn recovered_at(base_completed_at: u64, replayed_completed_at: Option<u64>) -> u64 {
    replayed_completed_at.unwrap_or(base_completed_at)
}

pub fn validate_base_size(actual: u64, expected: u64) -> io::Result<()> {
    if actual != expected {
        return Err(invalid("WAL generation base size differs from manifest"));
    }
    Ok(())
}

pub fn read_archive_record<T: serde::de::DeserializeOwned>(reader: impl Read) -> io::Result<T> {
    let mut bytes = Vec::new();
    reader.take(MANIFEST_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(invalid("continuous WAL record exceeds byte limit"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

/// Values projected from the storage manifests by the caller.
pub struct ArchiveLineage<'a> {
    pub base_matches: bool,
    pub format_version: u32,
    pub base_sha256: &'a str,
    pub archive_base_sha256: &'a str,
    pub final_image_sha256: &'a str,
    pub replayed_sha256: &'a str,
    pub base_completed_at: u64,
    pub replayed_completed_at: u64,
    pub captured_at_millis: u64,
}

impl ArchiveLineage<'_> {
    pub fn validate<'a>(
        self,
        mut segment_digests: impl ExactSizeIterator<Item = &'a str>,
    ) -> io::Result<()> {
        if !self.base_matches
            || self.format_version != 1
            || self.archive_base_sha256 != self.base_sha256
            || self.final_image_sha256 != self.replayed_sha256
            || !(1..=128).contains(&segment_digests.len())
            || self.replayed_completed_at < self.base_completed_at
            || !(self.base_completed_at..=self.replayed_completed_at)
                .contains(&(self.captured_at_millis / 1_000))
            || segment_digests.any(|digest| !is_sha256_digest(digest))
        {
            return Err(invalid("continuous WAL record lineage is invalid"));
        }
        Ok(())
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// 调用方持有实例锁和当前备份保留许可。
pub fn remove_generation(directory: &Path, cancelled: impl Fn() -> bool) -> io::Result<()> {
    if known_files(directory)?.is_none() {
        return Ok(());
    }
    let root = directory.parent().ok_or_else(invalid_directory)?;
    check_cancelled(&cancelled)?;
    let retired = tempfile::Builder::new()
        .prefix(RETIRED_PREFIX)
        .tempdir_in(root)?;
    let mut intent = File::create_new(retired.path().join(INTENT))?;
    intent.write_all(INTENT_BYTES)?;
    intent.sync_all()?;
    drop(intent);
    // 目的路径位于刚创建的私有目录。改名成功后，恢复枚举不会再选择该已退役代。
    check_cancelled(&cancelled)?;
    let retired = retired.keep();
    fs::rename(directory, retired.join(PAYLOAD))?;
    finish_removal(&retired, &cancelled)
}

pub fn pending_removals(backups: &Path, cancelled: impl Fn() -> bool) -> io::Result<Vec<PathBuf>> {
    let root = backups.join(ROOT);
    match plain_directory(&root) {
        Ok(true) => (),
        Ok(false) => return Err(invalid_directory()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let mut pending = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        check_cancelled(&cancelled)?;
        let is_retired = entry.file_name().to_str().is_some_and(|name| {
            name.strip_prefix(RETIRED_PREFIX).is_some_and(|suffix| {
                suffix.len() == 6 && suffix.bytes().all(|value| value.is_ascii_alphanumeric())
            })
        });
        if is_retired {
            // 路径类型和读取错误在逐项清理时处理，避免一个异常条目阻断枚举。
            pending.push(entry.path());
        }
    }
    Ok(pending)
}

pub fn finish_removal(retired: &Path, cancelled: &impl Fn() -> bool) -> io::Result<()> {
    check_cancelled(cancelled)?;
    if !plain_directory(retired)? {
        return Ok(());
    }
    let mut has_intent = false;
    let mut has_payload = false;
    for entry in fs::read_dir(retired)? {
        match entry?.file_name().to_str() {
            Some(INTENT) => has_intent = true,
            Some(PAYLOAD) => has_payload = true,
            _ => return Ok(()),
        }
    }
    if !has_intent {
        return if has_payload {
            Ok(())
        } else {
            fs::remove_dir(retired)
        };
    }
    let intent_path = retired.join(INTENT);
    if require_regular(&fs::symlink_metadata(&intent_path)?).is_err() {
        return Ok(());
    }
    let intent = File::open(&intent_path)?;
    if require_regular(&intent.metadata()?).is_err() {
        return Ok(());
    }
    let mut written = Vec::new();
    intent
        .take((INTENT_BYTES.len() + 1) as u64)
        .read_to_end(&mut written)?;
    if written != INTENT_BYTES {
        return Ok(());
    }
    if has_payload {
        let payload = retired.join(PAYLOAD);
        let Some(files) = known_files(&payload)? else {
            return Ok(());
        };
        // 目录改名的两端都先落盘。随后失败仍保留意图文件供下一次接续。
        sync_retirement(retired)?;
        for file in files {
            check_cancelled(cancelled)?;
            fs::remove_file(file)?;
        }
        fs::remove_dir(payload)?;
    }
    fs::remove_file(intent_path)?;
    fs::remove_dir(retired)
}

fn known_files(directory: &Path) -> io::Result<Option<Vec<PathBuf>>> {
    if !plain_directory(directory)? {
        return Ok(None);
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let known = name.to_str().is_some_and(|name| {
            matches!(name, DATABASE_FILE | MANIFEST_FILE | ARCHIVE | COVERAGE_GAP)
                || name.strip_suffix(".wal").is_some_and(is_sha256_digest)
        });
        // 即使已退役，也只处理已知普通归档文件，未知对象留给运维检查。
        if !known || require_regular(&fs::symlink_metadata(entry.path())?).is_err() {
            return Ok(None);
        }
        files.push(entry.path());
    }
    Ok(Some(files))
}

fn check_cancelled(cancelled: &impl Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "WAL retention cancelled",
        ));
    }
    Ok(())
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

fn sync_retirement(_retired: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let root = _retired.parent().ok_or_else(invalid_directory)?;
        File::open(root)?.sync_all()?;
        File::open(_retired)?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/backup/continuous/tests.rs"]
mod tests;
