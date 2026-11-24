//! 备份停机取消、分段文件读写和 SQLite 恢复扫描取消。

use super::BackupError;
use rusqlite::Connection;
use std::{
    io::{self, Read, Write},
    sync::Arc,
};

const BUFFER_SIZE: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct BackupControl<'a> {
    pub(super) expected_snapshot_schema: Option<&'a str>,
    cancelled: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl<'a> BackupControl<'a> {
    pub(super) fn recoverable(
        expected_snapshot_schema: &'a str,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            expected_snapshot_schema: Some(expected_snapshot_schema),
            cancelled: Some(Arc::new(cancelled)),
        }
    }

    pub(super) fn is_cancellable(&self) -> bool {
        self.cancelled.is_some()
    }

    pub(super) fn check(&self) -> Result<(), BackupError> {
        if self.cancelled.as_ref().is_some_and(|cancelled| cancelled()) {
            return Err(BackupError::Cancelled);
        }
        Ok(())
    }

    pub(super) fn attach_sqlite(&self, connection: &Connection) {
        if let Some(cancelled) = self.cancelled.clone() {
            // 恢复扫描可能执行长查询，通过 SQLite 指令进度协作停止。
            connection.progress_handler(4_096, Some(move || cancelled()));
        }
    }

    pub(super) fn copy_stream(
        &self,
        reader: &mut impl Read,
        writer: &mut impl Write,
    ) -> Result<u64, BackupError> {
        if !self.is_cancellable() {
            return Ok(io::copy(reader, writer)?);
        }
        let mut buffer = [0; BUFFER_SIZE];
        let mut total = 0;
        loop {
            self.check()?;
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                return Ok(total);
            }
            writer.write_all(&buffer[..read])?;
            total += read as u64;
        }
    }
}
