//! JSONL 文件的创建与崩溃半行修复。阻塞文件操作只在线程池内执行。

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use tokio::task::spawn_blocking;

use super::super::format::{FORMAT_VERSION, TYPE, TYPE_FORMAT};
use super::super::write_engine::create_private_dir_all;

/// 修复末尾半行时反向扫描的读取块大小。
const REPAIR_CHUNK_BYTES: u64 = 64 * 1024;

/// 确保文件存在并修复末尾半行；返回文件是否为本次新建。
pub(super) async fn ensure_transcript_file(file: PathBuf) -> io::Result<bool> {
    spawn_blocking(move || create_transcript_file(&file))
        .await
        .unwrap_or_else(|error| Err(io::Error::other(format!("repair task failed: {error}"))))
}

/// 创建或复用会话文件：确保项目目录存在（unix 0o700）；文件不存在则新建
/// （unix 0o600，写入 v2 版本头，返回 `true`），已存在则修复末尾半行（返回 `false`）。
/// 已存在的空文件补写版本头，避免「无版本头的旧文件」被当成 v2 追加。
fn create_transcript_file(file: &Path) -> io::Result<bool> {
    if let Some(project_dir) = file.parent() {
        create_private_dir_all(project_dir)?;
    }
    match open_session_file(file, true) {
        Ok(mut new_file) => {
            new_file.write_all(&version_header())?;
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let mut file = open_session_file(file, false)?;
            repair_trailing_partial_line(&file)?;
            if file.metadata()?.len() == 0 {
                file.write_all(&version_header())?;
            }
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// v2 版本头行：`{"type":"format","version":2}`，末尾换行。
pub(super) fn version_header() -> Vec<u8> {
    format!("{{\"{TYPE}\":\"{TYPE_FORMAT}\",\"version\":{FORMAT_VERSION}}}\n").into_bytes()
}

/// 以读写方式打开会话文件；`create_new` 时新建（unix 下新文件 0o600）。
#[cfg(unix)]
pub(super) fn open_session_file(path: &Path, create_new: bool) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options.read(true).write(true).mode(0o600);
    if create_new {
        options.create_new(true);
    }
    options.open(path)
}

/// 以读写方式打开会话文件；Windows 忽略权限位。
#[cfg(not(unix))]
pub(super) fn open_session_file(path: &Path, create_new: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    if create_new {
        options.create_new(true);
    }
    options.open(path)
}

/// 文件尾不是 `\n` 时截断到最后一条完整行；全文件无 `\n` 则清空。
/// 从文件尾按 [`REPAIR_CHUNK_BYTES`] 块反向扫描，不整读文件。
fn repair_trailing_partial_line(file: &File) -> io::Result<()> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    let mut reader = file;
    let mut end = len;
    let mut buf = vec![0u8; REPAIR_CHUNK_BYTES as usize];
    loop {
        let size = REPAIR_CHUNK_BYTES.min(end);
        let start = end - size;
        reader.seek(SeekFrom::Start(start))?;
        reader.read_exact(&mut buf[..size as usize])?;
        if let Some(offset) = buf[..size as usize].iter().rposition(|&byte| byte == b'\n') {
            let line_end = start + offset as u64 + 1;
            return if line_end == len {
                Ok(())
            } else {
                file.set_len(line_end)
            };
        }
        if start == 0 {
            return file.set_len(0);
        }
        end = start;
    }
}
