//! 校验 SQLite WAL 的物理帧、代际盐值与滚动校验和。

use super::{BackupControl, BackupError, MAX_DATABASE_BYTES, MAX_WAL_BYTES, WalSegment, invalid};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub(super) const HEADER_LEN: usize = 32;
pub(super) const FRAME_HEADER_LEN: usize = 24;
const WAL_VERSION: u32 = 3_007_000;

pub(super) fn write_archive(
    paths: &[PathBuf],
    segments: &[WalSegment],
    page_size: usize,
    output: &mut File,
    control: &BackupControl<'_>,
) -> Result<(), BackupError> {
    let mut validator = None;
    let mut page = vec![0; page_size];
    let mut total_bytes = 0_u64;
    for (path, segment) in paths.iter().zip(segments) {
        control.check()?;
        let beginning = validator.is_none();
        let frame_count = segment.last_frame - segment.first_frame + 1;
        let length = frame_count
            .checked_mul((FRAME_HEADER_LEN + page_size) as u64)
            .and_then(|length| length.checked_add(if beginning { HEADER_LEN as u64 } else { 0 }))
            .ok_or_else(|| invalid("WAL segment byte length exceeds supported size"))?;
        total_bytes = total_bytes
            .checked_add(length)
            .filter(|total| *total <= MAX_WAL_BYTES)
            .ok_or_else(|| invalid("WAL archive exceeds the recovery byte limit"))?;
        let mut source = segment_file(path, length)?;
        let mut digest = Sha256::new();
        if beginning {
            let mut header = [0; HEADER_LEN];
            source.read_exact(&mut header)?;
            validator = Some(WalValidator::from_header(&header, page_size)?);
            digest.update(header);
            output.write_all(&header)?;
        }
        let validator = validator
            .as_mut()
            .expect("first segment carries the WAL header");
        let mut committed = false;
        let mut header = [0; FRAME_HEADER_LEN];
        for _ in 0..frame_count {
            control.check()?;
            source.read_exact(&mut header)?;
            source.read_exact(&mut page)?;
            committed = validator.verify_frame(&header, &page)?;
            digest.update(header);
            digest.update(&page);
            output.write_all(&header)?;
            output.write_all(&page)?;
        }
        // SQLite 可静默忽略无效或未提交的尾部。归档要求显式拒绝这类尾帧。
        if !committed {
            return Err(invalid("WAL segment ends without a commit frame"));
        }
        if source.read(&mut [0])? != 0 || format!("{:x}", digest.finalize()) != segment.sha256 {
            return Err(invalid("WAL segment size or SHA-256 differs from archive"));
        }
    }
    Ok(())
}

pub(super) struct WalValidator {
    little_endian: bool,
    salt: [u8; 8],
    pub(super) rolling: [u32; 2],
    max_page_count: u64,
}

impl WalValidator {
    pub(super) fn from_header(
        header: &[u8; HEADER_LEN],
        page_size: usize,
    ) -> Result<Self, BackupError> {
        let little_endian = match big_word(&header[..4]) {
            0x377f0682 => true,
            0x377f0683 => false,
            _ => return Err(invalid("WAL header magic is invalid")),
        };
        let archived_page_size = big_word(&header[8..12]) as usize;
        if big_word(&header[4..8]) != WAL_VERSION
            || !(512..=65536).contains(&archived_page_size)
            || !archived_page_size.is_power_of_two()
            || archived_page_size != page_size
        {
            return Err(invalid("WAL version or page size differs from its base"));
        }
        let rolling = checksum(&header[..24], [0; 2], little_endian);
        require_checksum(rolling, &header[24..])?;
        Ok(Self {
            little_endian,
            salt: header[16..24].try_into().expect("fixed WAL salt width"),
            rolling,
            max_page_count: MAX_DATABASE_BYTES / page_size as u64,
        })
    }

    pub(super) fn verify_frame(
        &mut self,
        frame: &[u8; FRAME_HEADER_LEN],
        page: &[u8],
    ) -> Result<bool, BackupError> {
        let page_number = big_word(&frame[..4]);
        if page_number == 0
            || u64::from(page_number) > self.max_page_count
            || frame[8..16] != self.salt
        {
            return Err(invalid("WAL frame page or generation salt is invalid"));
        }
        let transaction_size = big_word(&frame[4..8]);
        if u64::from(transaction_size) > self.max_page_count {
            // 提交帧中的页数可能要求创建远大于实际 WAL 文件的稀疏镜像。
            return Err(invalid("WAL commit exceeds the recovery database limit"));
        }
        let prefix = checksum(&frame[..8], self.rolling, self.little_endian);
        self.rolling = checksum(page, prefix, self.little_endian);
        require_checksum(self.rolling, &frame[16..])?;
        Ok(transaction_size != 0)
    }
}

fn segment_file(path: &Path, length: u64) -> Result<File, BackupError> {
    let metadata = fs::symlink_metadata(path)?;
    if !plain_file(&metadata) {
        return Err(invalid("WAL segment must be a regular file"));
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    if !plain_file(&opened) || opened.len() != length {
        return Err(invalid(
            "WAL segment does not match its physical frame range",
        ));
    }
    Ok(file)
}

pub(super) fn plain_file(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn checksum(bytes: &[u8], mut rolling: [u32; 2], little_endian: bool) -> [u32; 2] {
    let word = if little_endian {
        u32::from_le_bytes
    } else {
        u32::from_be_bytes
    };
    let (pairs, remainder) = bytes.as_chunks::<8>();
    debug_assert!(remainder.is_empty());
    for pair in pairs {
        rolling[0] = rolling[0]
            .wrapping_add(word(pair[..4].try_into().expect("fixed checksum word")))
            .wrapping_add(rolling[1]);
        rolling[1] = rolling[1]
            .wrapping_add(word(pair[4..].try_into().expect("fixed checksum word")))
            .wrapping_add(rolling[0]);
    }
    rolling
}

fn require_checksum(expected: [u32; 2], stored: &[u8]) -> Result<(), BackupError> {
    if expected != [big_word(&stored[..4]), big_word(&stored[4..])] {
        return Err(invalid("WAL rolling checksum differs from frame"));
    }
    Ok(())
}

fn big_word(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().expect("fixed-width big-endian word"))
}
