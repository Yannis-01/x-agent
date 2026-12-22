//! 读写协调器持锁时，从当前 WAL 暂存新增的已提交物理帧。

use super::{
    BackupControl, BackupError, WalSegment,
    frames::{FRAME_HEADER_LEN, HEADER_LEN, WalValidator, plain_file},
    invalid,
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_storage";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in super::super) struct LiveTail {
    header: [u8; HEADER_LEN],
    frame: u64,
    checksum: [u32; 2],
}

pub(in super::super) fn stage_segment(
    source: &Path,
    page_size: usize,
    after: Option<LiveTail>,
    output: &mut NamedTempFile,
    control: &BackupControl<'_>,
    max_wal_bytes: u64,
) -> Result<Option<(LiveTail, WalSegment)>, BackupError> {
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound && after.is_none() => {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    if !plain_file(&metadata) {
        return Err(invalid("live WAL is not a regular file"));
    }
    if metadata.len() > max_wal_bytes {
        return Err(BackupError::WalLimitExceeded);
    }
    if metadata.len() == 0 && after.is_none() {
        return Ok(None);
    }
    let opened = File::open(source)?;
    let opening = opened.metadata()?;
    if !plain_file(&opening) || opening.len() != metadata.len() {
        return Err(invalid("live WAL changed while opening its file"));
    }
    let mut source = io::BufReader::new(opened);
    let mut header = [0; HEADER_LEN];
    source.read_exact(&mut header)?;
    if after.is_some_and(|tail| tail.header != header) {
        return Err(invalid(
            "live WAL generation changed before archive rotation",
        ));
    }
    let frame_len = (FRAME_HEADER_LEN + page_size) as u64;
    let count = metadata
        .len()
        .checked_sub(HEADER_LEN as u64)
        .ok_or_else(|| invalid("live WAL is shorter than its header"))?
        / frame_len;
    if let Some(tail) = after {
        if count < tail.frame {
            return Err(invalid("live WAL was truncated before archive rotation"));
        }
        // 归档前缀已经落盘且不可变。没有新物理帧时只检查代际头，避免空闲轮询重复扫描。
        if count == tail.frame {
            return Ok(None);
        }
    }
    let mut validator = WalValidator::from_header(&header, page_size)?;
    let first_frame = after.map_or(1, |tail| tail.frame + 1);
    let mut hash = Sha256::new();
    if after.is_none() {
        output.write_all(&header)?;
        hash.update(header);
    }
    let mut frame = [0; FRAME_HEADER_LEN];
    let mut page = vec![0; page_size];
    let mut next = None;
    let mut unreadable_frame = None;
    for number in 1..=count {
        control.check()?;
        source.read_exact(&mut frame)?;
        source.read_exact(&mut page)?;
        let committed = match validator.verify_frame(&frame, &page) {
            Ok(committed) => committed,
            // SQLite 可能在物理尾部留下前一事务的空闲或未提交帧。
            Err(_) if number >= first_frame => {
                unreadable_frame = Some(number);
                break;
            }
            Err(error) => return Err(error),
        };
        let current = LiveTail {
            header,
            frame: number,
            checksum: validator.rolling,
        };
        if number < first_frame {
            if number + 1 == first_frame && (!committed || after != Some(current)) {
                return Err(invalid("live WAL prefix changed since prior publication"));
            }
            continue;
        }
        output.write_all(&frame)?;
        output.write_all(&page)?;
        hash.update(frame);
        hash.update(&page);
        if committed {
            next = Some((current, format!("{:x}", hash.clone().finalize())));
        }
    }
    if let Some(frame_number) = unreadable_frame {
        // 常态分支：只记退出时的一条，不逐帧记录。
        agent_telemetry::event!(Debug, "live_wal_frame_verification_ended_capture_early");
        tracing::debug!(
            target: LOG_TARGET,
            wal_frame = frame_number,
            "error.type" = "wal_frame_invalid",
            "live_wal_frame_verification_ended_capture_early"
        );
    }
    let Some((tail, sha256)) = next else {
        return Ok(None);
    };
    // 只发布截至最后提交帧的字节，尝试回放未提交尾部会被拒绝。
    let length = (tail.frame - first_frame + 1) * frame_len
        + if after.is_none() {
            HEADER_LEN as u64
        } else {
            0
        };
    output.as_file_mut().set_len(length)?;
    output.as_file().sync_all()?;
    Ok(Some((
        tail,
        WalSegment {
            first_frame,
            last_frame: tail.frame,
            sha256,
        },
    )))
}
