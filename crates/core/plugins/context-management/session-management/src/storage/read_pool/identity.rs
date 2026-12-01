//! 保证读连接重新打开原始库文件。

use crate::storage::{StorageError, StorageResult};
use std::path::Path;

#[cfg(unix)]
#[derive(Eq, PartialEq)]
pub(super) struct FileIdentity {
    device: u64,
    inode: u64,
}

#[cfg(unix)]
impl FileIdentity {
    pub(super) fn read(path: &Path) -> StorageResult<Self> {
        use std::os::unix::fs::MetadataExt;

        // POSIX 关闭同一文件的额外描述符可能释放 SQLite 持有的进程级锁。
        // stat 直接读取设备和 inode，无需获得文件描述符。
        let metadata = std::fs::metadata(path).map_err(|_| StorageError::ReadDatabaseIdentity)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

#[cfg(windows)]
#[derive(Eq, PartialEq)]
pub(super) struct FileIdentity(same_file::Handle);

#[cfg(windows)]
impl FileIdentity {
    pub(super) fn read(path: &Path) -> StorageResult<Self> {
        same_file::Handle::from_path(path)
            .map(Self)
            .map_err(|_| StorageError::ReadDatabaseIdentity)
    }
}
