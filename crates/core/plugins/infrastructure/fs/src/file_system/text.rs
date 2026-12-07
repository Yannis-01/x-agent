use super::{check_cancelled, io_error, path, path::stat_file};
use core_contracts::CancellationToken;
use fs_contracts::{FsEntryType, FsError, FsErrorCode, FsStat, FsTarget, FsTextRead};
use std::{
    fs::{self, File},
    io::{self, Read},
};

pub(super) const BINARY_SAMPLE_BYTES: usize = 8192;
pub(super) const CHUNK_BYTES: usize = 64 * 1024;

pub(crate) fn read_text(
    target: &FsTarget,
    limit: usize,
    signal: &CancellationToken,
) -> Result<FsTextRead, FsError> {
    let (mut file, before) = open_regular(target)?;
    let raw = read_bounded(&mut file, &before, target, limit, signal)?;
    if raw.iter().take(BINARY_SAMPLE_BYTES).any(|&byte| byte == 0) {
        return Err(not_text(target));
    }
    let text = String::from_utf8(raw).map_err(|_| not_text(target))?;
    let after = stat_file(&file).map_err(|error| io_error("stat", target.display_path(), error))?;
    if after.version != before.version
        || path::stat(target)?.as_ref().map(|info| &info.version) != Some(&before.version)
    {
        return Err(FsError::new(
            FsErrorCode::StaleVersion,
            "file changed while it was being read",
        ));
    }
    Ok(FsTextRead {
        text,
        version: before.version,
    })
}

pub(crate) fn read_bytes(
    target: &FsTarget,
    max_bytes: u64,
    signal: &CancellationToken,
) -> Result<Vec<u8>, FsError> {
    if max_bytes >= isize::MAX as u64 {
        return Err(too_large((isize::MAX as usize).saturating_sub(1)));
    }
    let (mut file, info) = open_regular(target)?;
    read_bounded(&mut file, &info, target, max_bytes as usize, signal)
}

pub(super) fn open_regular(target: &FsTarget) -> Result<(File, FsStat), FsError> {
    let path = target.key().as_path();
    let info = fs::symlink_metadata(path)
        .map_err(|error| io_error("open", target.display_path(), error))?;
    if !info.is_file() {
        return Err(not_regular(target));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let file = options
        .open(path)
        .map_err(|error| io_error("open", target.display_path(), error))?;
    let info = stat_file(&file).map_err(|error| io_error("stat", target.display_path(), error))?;
    if info.kind != FsEntryType::File {
        return Err(not_regular(target));
    }
    Ok((file, info))
}

fn read_bounded(
    file: &mut File,
    info: &FsStat,
    target: &FsTarget,
    limit: usize,
    signal: &CancellationToken,
) -> Result<Vec<u8>, FsError> {
    if info.size > limit as u64 {
        return Err(too_large(limit));
    }
    let mut reader = file.take((limit as u64).saturating_add(1));
    let mut bytes = Vec::new();
    let mut chunk = [0; CHUNK_BYTES];
    loop {
        check_cancelled(signal)?;
        let count = match reader.read(&mut chunk) {
            Ok(0) => return Ok(bytes),
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_error("read", target.display_path(), error)),
        };
        if count > limit.saturating_sub(bytes.len()) {
            return Err(too_large(limit));
        }
        let filled = chunk.get(..count).ok_or_else(|| {
            FsError::new(FsErrorCode::IoError, "file read exceeded the buffer length")
        })?;
        bytes.try_reserve(filled.len()).map_err(|error| {
            FsError::with_cause(FsErrorCode::TooLarge, "cannot allocate read buffer", error)
        })?;
        bytes.extend_from_slice(filled);
    }
}

pub(super) fn not_regular(target: &FsTarget) -> FsError {
    FsError::new(
        FsErrorCode::NotRegularFile,
        format!("{} is not a regular file", target.display_path().display()),
    )
}

pub(super) fn not_text(target: &FsTarget) -> FsError {
    FsError::new(
        FsErrorCode::NotText,
        format!("{} is not UTF-8 text", target.display_path().display()),
    )
}

fn too_large(limit: usize) -> FsError {
    FsError::new(
        FsErrorCode::TooLarge,
        format!("file exceeds the {limit} byte limit"),
    )
}
