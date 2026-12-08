//! 输出文件：路径分配、容量守卫与按偏移读取。

use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use task_jobs_contracts::JobsError;

pub(super) const READ_LIMIT: u64 = 8 * 1024 * 1024;
/// 容量守卫触发后写入文件的尾注，替代被截断的内容。
pub(super) const TRUNCATION_NOTICE: &[u8] =
    b"\n[output truncated: the task output limit was reached]\n";

/// 一个任务的输出文件。
pub(super) struct OutputFile {
    path: PathBuf,
    limit: u64,
    truncated: bool,
}

impl OutputFile {
    /// 创建输出文件。父目录由调用方保证存在。
    pub(super) fn create(path: PathBuf, limit: u64) -> Result<Self, JobsError> {
        let file = File::create(&path).map_err(|_| JobsError::OutputUnavailable)?;
        drop(file);
        Ok(Self {
            path,
            limit,
            truncated: false,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn truncated(&self) -> bool {
        self.truncated
    }

    /// 挂回一个已存在的输出文件；恢复重建记录时使用，不改动文件内容。
    pub(super) fn attach(path: PathBuf, limit: u64, truncated: bool) -> Option<Self> {
        path.is_file().then_some(Self {
            path,
            limit,
            truncated,
        })
    }

    /// 追加写入；超限后只写一次截断提示并报告容量上限已到。
    pub(super) fn append(&mut self, chunk: &[u8]) -> Result<bool, JobsError> {
        if self.truncated {
            return Ok(true);
        }
        let current = self.path.metadata().map(|meta| meta.len()).unwrap_or(0);
        let allowed = self.limit.saturating_sub(current);
        if chunk.len() as u64 > allowed {
            let head = &chunk[..allowed.min(chunk.len() as u64) as usize];
            self.write_all(head)?;
            self.write_all(TRUNCATION_NOTICE)?;
            self.truncated = true;
            return Ok(true);
        }
        self.write_all(chunk)?;
        Ok(false)
    }
}

impl OutputFile {
    /// 按偏移读取。返回读到的字节、下一个偏移与是否还有更多内容。
    pub(super) fn read(&self, offset: u64, limit: u64) -> Result<(Vec<u8>, u64, bool), JobsError> {
        let mut file = File::open(&self.path).map_err(|_| JobsError::OutputUnavailable)?;
        let len = file
            .metadata()
            .map_err(|_| JobsError::OutputUnavailable)?
            .len();
        let start = offset.min(len);
        file.seek(SeekFrom::Start(start))
            .map_err(|_| JobsError::OutputUnavailable)?;
        let allowed = limit.min(READ_LIMIT).min(len - start) as usize;
        let mut bytes = Vec::with_capacity(allowed.min(64 * 1024));
        let taken = file
            .take(allowed as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| JobsError::OutputUnavailable)?;
        let next = start + taken as u64;
        Ok((bytes, next, next < len))
    }

    fn write_all(&mut self, chunk: &[u8]) -> Result<(), JobsError> {
        if chunk.is_empty() {
            return Ok(());
        }
        let mut file = OpenOptions::new()
            .append(true)
            .open(&self.path)
            .map_err(|_| JobsError::OutputUnavailable)?;
        file.write_all(chunk)
            .map_err(|_| JobsError::OutputUnavailable)?;
        Ok(())
    }
}
