use serde::Deserialize;
use std::time::{Duration, Instant};
use storage_contracts::storage::StorageError;

const MIB: usize = 1024 * 1024;

/// 受支持的 SQLite 持久化日志模式。
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SqliteJournalMode {
    /// 预写式日志 WAL。
    Wal,
    /// 提交时删除回滚日志。
    Delete,
    /// 提交时将回滚日志截断为零长度。
    Truncate,
    /// 保留回滚日志文件已分配的空间。
    Persist,
}

/// 同一个本地存储插件代次共享的技术配置与资源限额。
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    /// SQLite 日志模式。
    pub sqlite_journal_mode: SqliteJournalMode,
    /// SQLite 等待事务锁的超时时间，单位为毫秒。
    pub sqlite_busy_timeout_ms: u64,
    /// SQLite 每连接页缓存上限，单位为 KiB。
    pub sqlite_cache_size_kib: u32,
    /// 等待 JSONL 写入器租约的超时时间，单位为毫秒。
    pub jsonl_lock_timeout_ms: u64,
    /// JSONL 合批等待的最长时间，单位为毫秒。
    pub jsonl_flush_interval_ms: u64,
    /// 同时打开的数据库执行器数量上限。
    pub max_open_databases: usize,
    /// 同时活动的 JSONL 写入器数量上限。
    pub max_jsonl_writers: usize,
    /// 单个资源允许的最大在途及排队请求数。
    pub max_pending_operations_per_resource: usize,
    /// 单个资源允许排队的数据字节数上限。
    pub max_queued_bytes_per_resource: usize,
    /// 整个插件允许排队的数据总字节数上限。
    pub max_queued_bytes_total: usize,
    /// 单次普通文件写入允许的最大字节数。
    pub max_file_write_bytes: usize,
    /// 单次读取或查询结果允许返回的最大字节数。
    pub max_read_bytes: usize,
    /// 单条 JSONL 记录编码后的最大字节数，包含换行符。
    pub max_jsonl_entry_bytes: usize,
    /// 单次查询页允许返回的最大记录数。
    pub max_query_rows: usize,
    /// 单次结构声明允许包含的最大项目数。
    pub max_schema_items: usize,
    /// 单个事务操作组允许包含的最大操作数。
    pub max_transaction_operations: usize,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            sqlite_journal_mode: SqliteJournalMode::Wal,
            sqlite_busy_timeout_ms: 5000,
            sqlite_cache_size_kib: 256,
            jsonl_lock_timeout_ms: 5000,
            jsonl_flush_interval_ms: 100,
            max_open_databases: 8,
            max_jsonl_writers: 128,
            max_pending_operations_per_resource: 256,
            max_queued_bytes_per_resource: 64 * MIB,
            max_queued_bytes_total: 128 * MIB,
            max_file_write_bytes: 64 * MIB,
            max_read_bytes: 8 * MIB,
            max_jsonl_entry_bytes: 8 * MIB,
            max_query_rows: 1000,
            max_schema_items: 256,
            max_transaction_operations: 256,
        }
    }
}

impl StorageConfig {
    /// 打开任何资源之前，校验定时参数范围及接纳限额。
    pub fn validate(&self) -> Result<(), StorageError> {
        let now = Instant::now();
        for (name, millis) in [
            ("sqlite_busy_timeout_ms", self.sqlite_busy_timeout_ms),
            ("jsonl_lock_timeout_ms", self.jsonl_lock_timeout_ms),
            ("jsonl_flush_interval_ms", self.jsonl_flush_interval_ms),
        ] {
            if millis == 0
                || i64::try_from(millis).is_err()
                || now.checked_add(Duration::from_millis(millis)).is_none()
            {
                return Err(StorageError::InvalidQuery(format!(
                    "{name} is outside the supported timer range"
                )));
            }
        }
        if i32::try_from(self.sqlite_busy_timeout_ms).is_err() {
            return Err(StorageError::InvalidQuery(
                "SQLite busy timeout exceeds i32 milliseconds".into(),
            ));
        }
        if !(64..=1_048_576).contains(&self.sqlite_cache_size_kib) {
            return Err(StorageError::InvalidQuery(
                "sqlite_cache_size_kib is outside the supported cache range".into(),
            ));
        }
        for (name, limit) in [
            ("max_open_databases", self.max_open_databases),
            ("max_jsonl_writers", self.max_jsonl_writers),
            (
                "max_pending_operations_per_resource",
                self.max_pending_operations_per_resource,
            ),
            (
                "max_queued_bytes_per_resource",
                self.max_queued_bytes_per_resource,
            ),
            ("max_queued_bytes_total", self.max_queued_bytes_total),
            ("max_file_write_bytes", self.max_file_write_bytes),
            ("max_read_bytes", self.max_read_bytes),
            ("max_jsonl_entry_bytes", self.max_jsonl_entry_bytes),
            ("max_query_rows", self.max_query_rows),
            ("max_schema_items", self.max_schema_items),
            (
                "max_transaction_operations",
                self.max_transaction_operations,
            ),
        ] {
            if limit == 0 || limit > isize::MAX as usize {
                return Err(StorageError::InvalidQuery(format!(
                    "{name} is outside the supported size range"
                )));
            }
        }
        if self.max_queued_bytes_per_resource > self.max_queued_bytes_total
            || self.max_file_write_bytes > self.max_queued_bytes_per_resource
            || self.max_jsonl_entry_bytes > self.max_queued_bytes_per_resource
        {
            return Err(StorageError::InvalidQuery(
                "request limits must fit the resource and global byte budgets".into(),
            ));
        }
        Ok(())
    }
}
