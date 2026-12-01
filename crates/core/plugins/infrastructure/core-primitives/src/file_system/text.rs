use super::{check_cancelled, io_error, path, path::stat_file};
use core_contracts::{
    CancellationToken,
    fs::{FsByteRange, FsEntryType, FsError, FsErrorCode, FsStat, FsTarget, FsTextRead, FsVersion},
};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
};

const BINARY_SAMPLE_BYTES: usize = 8192;
const CHUNK_BYTES: usize = 64 * 1024;

pub(crate) fn read_text(
    target: &FsTarget,
    limit: usize,
    signal: &CancellationToken,
) -> Result<FsTextRead, FsError> {
    let (mut file, before) = open_regular(target)?;
    let raw = read_bounded(&mut file, &before, target, limit, signal)?;
    if raw[..raw.len().min(BINARY_SAMPLE_BYTES)].contains(&0) {
        return Err(not_text(target));
    }
    let text = String::from_utf8(raw).map_err(|_| not_text(target))?;
    confirm_version(&file, target, &before.version)?;
    // The handle may still hold the replaced inode if the path was renamed over during the read.
    if path::stat(target)?.as_ref().map(|info| &info.version) != Some(&before.version) {
        return Err(changed_while_reading());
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
    let (mut file, info) = open_regular(target)?;
    read_bounded(&mut file, &info, target, byte_limit(max_bytes)?, signal)
}

pub(crate) fn read_byte_range(
    target: &FsTarget,
    range: FsByteRange,
    signal: &CancellationToken,
) -> Result<Vec<u8>, FsError> {
    let (mut file, info) = open_regular(target)?;
    if range.offset >= info.size || range.length == 0 {
        return Ok(Vec::new());
    }
    let limit = byte_limit(range.length)?;
    file.seek(SeekFrom::Start(range.offset))
        .map_err(|error| io_error("seek", target.display_path(), error))?;
    read_to_limit(file.take(range.length), target, limit, signal)
}

fn byte_limit(limit: u64) -> Result<usize, FsError> {
    if limit >= isize::MAX as u64 {
        return Err(too_large(isize::MAX as usize - 1));
    }
    Ok(limit as usize)
}

pub(crate) struct TextReader {
    file: File,
    target: FsTarget,
    version: FsVersion,
    sample_left: usize,
    pending: [u8; 3],
    pending_len: usize,
}

impl TextReader {
    pub(crate) fn open(target: FsTarget) -> Result<Self, FsError> {
        let (file, info) = open_regular(&target)?;
        Ok(Self {
            file,
            target,
            version: info.version,
            sample_left: BINARY_SAMPLE_BYTES,
            pending: [0; 3],
            pending_len: 0,
        })
    }

    pub(crate) fn next_chunk(
        &mut self,
        signal: &CancellationToken,
    ) -> Result<Option<String>, FsError> {
        let mut chunk = [0; CHUNK_BYTES + 3];
        loop {
            check_cancelled(signal)?;
            chunk[..self.pending_len].copy_from_slice(&self.pending[..self.pending_len]);
            let count = read_chunk(
                &mut self.file,
                &mut chunk[self.pending_len..self.pending_len + CHUNK_BYTES],
                &self.target,
            )?;
            if count == 0 {
                if self.pending_len != 0 {
                    return Err(not_text(&self.target));
                }
                confirm_version(&self.file, &self.target, &self.version)?;
                return Ok(None);
            }
            let end = self.pending_len + count;
            let sample_size = self.sample_left.min(count);
            if chunk[self.pending_len..self.pending_len + sample_size].contains(&0) {
                return Err(not_text(&self.target));
            }
            self.sample_left -= sample_size;
            match std::str::from_utf8(&chunk[..end]) {
                Ok(text) => {
                    self.pending_len = 0;
                    return Ok(Some(text.to_owned()));
                }
                Err(error) if error.error_len().is_none() => {
                    let prefix = error.valid_up_to();
                    self.pending_len = end - prefix;
                    self.pending[..self.pending_len].copy_from_slice(&chunk[prefix..end]);
                    if prefix != 0 {
                        return Ok(Some(
                            std::str::from_utf8(&chunk[..prefix])
                                .expect("validated UTF-8 prefix")
                                .to_owned(),
                        ));
                    }
                }
                Err(_) => return Err(not_text(&self.target)),
            }
        }
    }
}

fn confirm_version(file: &File, target: &FsTarget, prior: &FsVersion) -> Result<(), FsError> {
    let after = stat_file(file).map_err(|error| io_error("stat", target.display_path(), error))?;
    if &after.version != prior {
        return Err(changed_while_reading());
    }
    Ok(())
}

fn changed_while_reading() -> FsError {
    FsError::new(
        FsErrorCode::StaleVersion,
        "file changed while it was being read",
    )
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

pub(super) fn read_bounded(
    file: &mut File,
    info: &FsStat,
    target: &FsTarget,
    limit: usize,
    signal: &CancellationToken,
) -> Result<Vec<u8>, FsError> {
    if info.size > limit as u64 {
        return Err(too_large(limit));
    }
    read_to_limit(file.take(limit as u64 + 1), target, limit, signal)
}

fn read_to_limit(
    mut reader: impl Read,
    target: &FsTarget,
    limit: usize,
    signal: &CancellationToken,
) -> Result<Vec<u8>, FsError> {
    let mut bytes = Vec::new();
    let mut chunk = [0; CHUNK_BYTES];
    loop {
        check_cancelled(signal)?;
        let count = read_chunk(&mut reader, &mut chunk, target)?;
        if count == 0 {
            return Ok(bytes);
        }
        if bytes.len() + count > limit {
            return Err(too_large(limit));
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

fn read_chunk(
    reader: &mut impl Read,
    chunk: &mut [u8],
    target: &FsTarget,
) -> Result<usize, FsError> {
    loop {
        match reader.read(chunk) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => {
                return result.map_err(|error| io_error("read", target.display_path(), error));
            }
        }
    }
}

pub(super) fn not_regular(target: &FsTarget) -> FsError {
    FsError::new(
        FsErrorCode::NotRegularFile,
        format!("{} is not a regular file", target.display_path().display()),
    )
}

fn not_text(target: &FsTarget) -> FsError {
    FsError::new(
        FsErrorCode::NotText,
        format!("{} is not UTF-8 text", target.display_path().display()),
    )
}

pub(crate) fn too_large(limit: usize) -> FsError {
    FsError::new(
        FsErrorCode::TooLarge,
        format!("file exceeds the {limit} byte limit"),
    )
}
