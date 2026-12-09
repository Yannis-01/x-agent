//! 导出文件的暂存写入与无覆盖发布（AR-SE-46）。
//!
//! 正文先写进目标目录里的临时文件，写完并落盘后再以“禁止覆盖”的方式改名为目标文件：写入失败、
//! 取消或目标已存在时，目标名不会被占用，临时文件随句柄一起删除。

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use tempfile::NamedTempFile;

/// 目标目录里的暂存文件；丢弃时尚未发布的暂存文件会被删除。
#[derive(Debug)]
pub(crate) struct StagedFile {
    writer: BufWriter<File>,
    temp: NamedTempFile,
    bytes: u64,
}

impl StagedFile {
    /// 在 `directory` 里创建暂存文件；目录不存在或不是目录时失败。
    pub(crate) fn create(directory: &Path) -> io::Result<Self> {
        if !directory.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "export output directory is missing",
            ));
        }
        let temp = NamedTempFile::new_in(directory)?;
        // 另开一个句柄给带缓冲的写入；发布前先关闭它，再由 `temp` 改名。
        let writer = BufWriter::new(temp.reopen()?);
        Ok(Self {
            writer,
            temp,
            bytes: 0_u64,
        })
    }

    /// 追加一段文本，返回本次写入的字节数。
    pub(crate) fn write(&mut self, text: &str) -> io::Result<u64> {
        self.writer.write_all(text.as_bytes())?;
        let written = text.len() as u64;
        self.bytes += written;
        Ok(written)
    }

    /// 把暂存内容落盘并以不覆盖的方式发布为 `target`；目标已存在时返回
    /// [`io::ErrorKind::AlreadyExists`]，原文件保持不变。成功时返回文件字节数。
    pub(crate) fn publish(mut self, target: &Path) -> io::Result<u64> {
        self.writer.flush()?;
        self.writer.get_ref().sync_all()?;
        let Self {
            writer,
            temp,
            bytes,
        } = self;
        drop(writer);
        temp.persist_noclobber(target)
            .map_err(|error| error.error)?;
        Ok(bytes)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_export/publish/tests.rs"]
mod tests;
