//! 观测主库写事务，不向观测方传递 SQL、业务内容或错误正文。

use crate::{SqliteStore, StorageError, StorageResult, core::is_lock_contention};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteTransactionOutcome {
    Ok,
    Contention,
    Error,
}

pub(super) type WriteTransactionObserver = dyn Fn(Duration, WriteTransactionOutcome) + Send + Sync;

impl SqliteStore {
    /// 服务端在发布存储克隆前设置观察器。写事务释放连接后才调用。
    pub fn with_write_transaction_observer(
        mut self,
        observer: impl Fn(Duration, WriteTransactionOutcome) + Send + Sync + 'static,
    ) -> Self {
        self.write_observer = Some(Arc::new(observer));
        self
    }

    pub(super) fn observe_write_transaction<T>(
        &self,
        write: impl FnOnce() -> StorageResult<T>,
    ) -> StorageResult<T> {
        let Some(observer) = &self.write_observer else {
            return write();
        };
        let start = Instant::now();
        let result = write();
        // 争用分类只用于遥测。原错误、提交证明和重试资格仍由业务路径处理。
        let outcome = match &result {
            Ok(_) => WriteTransactionOutcome::Ok,
            Err(StorageError::WriteContention) => WriteTransactionOutcome::Contention,
            Err(StorageError::Sqlite(error)) if is_lock_contention(error) => {
                WriteTransactionOutcome::Contention
            }
            Err(_) => WriteTransactionOutcome::Error,
        };
        observer(start.elapsed(), outcome);
        result
    }
}
