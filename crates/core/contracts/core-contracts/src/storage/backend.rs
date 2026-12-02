use super::{
    DatabaseHandle, DbFilter, DbRecord, DbSchema, DbWriteOperation, JsonlRepairReport,
    RecordUpdater, StorageError,
};
use serde_json::Value;
use std::{future::Future, path::PathBuf, pin::Pin};

/// 可跨线程执行的异步存储操作；请求由操作持有，后端通过借用访问。
pub type StorageFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StorageError>> + Send + 'a>>;

/// 为调用方指定的本地路径提供受管理的数据库借用。
pub trait DatabaseOpener: Send + Sync + 'static {
    /// 在调用方指定的本地路径打开受管理的 SQLite 数据库借用。
    fn open_database(&self, path: PathBuf) -> StorageFuture<'_, DatabaseHandle>;
}

/// 单个逻辑数据库借用的操作与生命周期契约。
pub trait DatabaseBackend: Send + Sync + 'static {
    /// 在同一事务中创建或核验数据结构，整体成功或整体回滚。
    fn db_ensure_schema(&self, schema: DbSchema) -> StorageFuture<'_, ()>;

    /// 插入一条记录。
    fn db_insert(&self, table: String, record: DbRecord) -> StorageFuture<'_, ()>;

    /// 按声明的完整主键原子新增或更新；必须提供所有必填字段。
    /// 已有记录只修改显式传入的非主键字段；返回受影响行数。
    /// 仅主键冲突且无字段可修改时返回 0，其余成功新增或更新返回 1。
    fn db_upsert(&self, table: String, record: DbRecord) -> StorageFuture<'_, u64>;

    /// 返回按稳定顺序排列、受数量和字节限额约束的一页记录。
    fn db_query(&self, table: String, filter: DbFilter) -> StorageFuture<'_, Vec<DbRecord>>;

    /// 返回满足条件的全部记录数。
    fn db_count(&self, table: String, filter: DbFilter) -> StorageFuture<'_, u64>;

    /// 修改匹配的记录，返回受影响的记录数。
    fn db_update(
        &self,
        table: String,
        filter: DbFilter,
        changes: DbRecord,
    ) -> StorageFuture<'_, u64>;

    /// 在同一事务中读取并更新指定主键的一条记录。
    fn db_update_atomic(
        &self,
        table: String,
        key: DbFilter,
        update: RecordUpdater,
    ) -> StorageFuture<'_, DbRecord>;

    /// 删除匹配的记录，返回受影响的记录数。
    fn db_delete(&self, table: String, filter: DbFilter) -> StorageFuture<'_, u64>;

    /// 按顺序在同一事务中执行一组写操作，提交后返回各步受影响的记录数。
    fn db_transaction(&self, operations: Vec<DbWriteOperation>) -> StorageFuture<'_, Vec<u64>>;

    /// 停止当前数据库借用的新接纳，并等待它已接纳的命令全部完成。
    fn close(&self) -> StorageFuture<'_, ()>;
}

/// 本地 JSONL 文件的有序读写与持久化操作。
pub trait JsonlBackend: Send + Sync + 'static {
    /// 追加一条记录，持久化完成后返回。
    fn append_jsonl(&self, path: PathBuf, entry: Value) -> StorageFuture<'_, ()>;

    /// 按记录偏移读取受数量和字节限额约束的完整 JSON 记录。
    fn read_jsonl(&self, path: PathBuf, offset: u64, limit: usize)
    -> StorageFuture<'_, Vec<Value>>;

    /// 等待屏障之前已接纳且仍在途的追加请求完成。
    fn flush_jsonl(&self, path: PathBuf) -> StorageFuture<'_, ()>;

    /// 排空并关闭指定路径的 JSONL 写入器。
    fn close_jsonl(&self, path: PathBuf) -> StorageFuture<'_, ()>;

    /// 核验已有完整记录，只移除末尾未完成的半行。
    fn repair_jsonl_tail(&self, path: PathBuf) -> StorageFuture<'_, JsonlRepairReport>;
}

/// 普通本地文件的完整版本读写与管理操作。
pub trait FileBackend: Send + Sync + 'static {
    /// 原子替换整个文件，返回写入的字节数。
    fn save_file(&self, path: PathBuf, data: Vec<u8>) -> StorageFuture<'_, u64>;

    /// 从同一个文件版本中，按字节偏移读取受限长度的内容。
    fn read_file(&self, path: PathBuf, offset: u64, limit: usize) -> StorageFuture<'_, Vec<u8>>;

    /// 删除文件；文件已不存在时仍返回成功，支持重复调用。
    fn delete_file(&self, path: PathBuf) -> StorageFuture<'_, ()>;

    /// 检查指定位置是否存在普通文件。
    fn file_exists(&self, path: PathBuf) -> StorageFuture<'_, bool>;
}
