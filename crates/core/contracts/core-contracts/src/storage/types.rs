use super::{DatabaseBackend, StorageError, StorageFuture};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc};

/// 保留原始存储类型的数据库值。
#[derive(Clone, Debug, PartialEq)]
pub enum DbValue {
    /// SQL 空值 NULL。
    Null,
    /// 64 位有符号整数。
    Integer(i64),
    /// 有限浮点数；后端拒绝 NaN 及正负无穷大。
    Real(f64),
    /// UTF-8 编码文本。
    Text(String),
    /// 任意二进制字节。
    Blob(Vec<u8>),
}

/// 一条记录的字段名与字段值。
pub type DbRecord = BTreeMap<String, DbValue>;

/// 指定列的排序方向。
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OrderDirection {
    /// 升序。
    Asc,
    /// 降序。
    Desc,
}

/// 等值筛选条件，以及查询可选的排序和分页参数。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DbFilter {
    /// 所有条件按“并且”组合；条件列表为空时匹配全部记录。
    pub eq: Vec<(String, DbValue)>,
    /// 排序列及方向；排序值相同时，按主键顺序确定先后。
    pub order_by: Option<(String, OrderDirection)>,
    /// 跳过的匹配记录数。
    pub offset: Option<u64>,
    /// 当前页最多返回的记录数。
    pub limit: Option<usize>,
}

/// 同步且仅执行一次的修改回调，用于计算非主键字段的新值。
///
/// 在数据库执行线程的事务内部运行。仅返回发生变化的字段，
/// 不要执行 I/O、阻塞等待异步任务，也不要再次调用存储接口。
pub type RecordUpdater =
    Box<dyn FnOnce(DbRecord) -> Result<DbRecord, StorageError> + Send + 'static>;

/// 列声明允许使用的数据类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbColumnType {
    /// 有符号整数。
    Integer,
    /// 有限实数。
    Real,
    /// UTF-8 编码文本。
    Text,
    /// 二进制数据。
    Blob,
}

/// 单个字段的结构声明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbColumn {
    /// 列名。
    pub name: String,
    /// 字段要求的数据类型。
    pub value_type: DbColumnType,
    /// 是否允许 SQL 空值 NULL。
    pub nullable: bool,
}

/// 索引声明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbIndex {
    /// 索引名，在整个数据库内唯一。
    pub name: String,
    /// 按索引顺序排列的列名。
    pub columns: Vec<String>,
    /// 索引是否要求字段组合唯一。
    pub unique: bool,
}

/// 单张数据表的结构声明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbTableSchema {
    /// 表名。
    pub name: String,
    /// 列及其类型声明。
    pub columns: Vec<DbColumn>,
    /// 按主键顺序排列的非空主键列，必须显式声明。
    pub primary_key: Vec<String>,
    /// 需要创建或核验的附加索引。
    pub indexes: Vec<DbIndex>,
}

/// 在同一次结构初始化事务中执行的全部声明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbSchema {
    /// 需要创建或核验的数据表。
    pub tables: Vec<DbTableSchema>,
}

/// 同一数据库的原子写操作组中的一项操作。
#[derive(Clone, Debug, PartialEq)]
pub enum DbWriteOperation {
    /// 按完整主键新增或更新；字段要求与 db_upsert 一致。
    Upsert {
        /// 目标表名。
        table: String,
        /// 包含完整主键及全部必填字段的记录。
        record: DbRecord,
    },
    /// 插入一条记录。
    Insert {
        /// 目标表名。
        table: String,
        /// 要插入的字段及字段值。
        record: DbRecord,
    },
    /// 修改满足条件的记录。
    Update {
        /// 目标表名。
        table: String,
        /// 等值筛选条件。
        filter: DbFilter,
        /// 要修改的字段及新值。
        changes: DbRecord,
    },
    /// 删除满足条件的记录。
    Delete {
        /// 目标表名。
        table: String,
        /// 等值筛选条件。
        filter: DbFilter,
    },
}

/// 独占修复 JSONL 尾行时记录的字节长度信息。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JsonlRepairReport {
    /// 修复前的文件长度，单位为字节。
    pub original_bytes: u64,
    /// 修复后的文件长度，单位为字节。
    pub retained_bytes: u64,
    /// 本次修复移除的字节数。
    pub removed_bytes: u64,
}

/// 受管理的数据库借用；克隆出的句柄共享关闭状态。
#[derive(Clone)]
pub struct DatabaseHandle {
    backend: Arc<dyn DatabaseBackend>,
}

impl DatabaseHandle {
    /// 包装数据库打开器提供的一次受管理借用。
    pub fn new(backend: Arc<dyn DatabaseBackend>) -> Self {
        Self { backend }
    }

    /// 在同一事务中创建或核验数据结构，整体成功或整体回滚。
    pub fn db_ensure_schema(&self, schema: DbSchema) -> StorageFuture<'_, ()> {
        self.backend.db_ensure_schema(schema)
    }

    /// 插入一条记录。
    pub fn db_insert(&self, table: String, record: DbRecord) -> StorageFuture<'_, ()> {
        self.backend.db_insert(table, record)
    }

    /// 按声明的完整主键原子新增或更新，返回受影响行数。
    /// 必须提供所有必填字段；已有记录中未传入的可空字段保持原值。
    /// 仅主键冲突且无字段可修改时返回 0，其他成功新增或更新返回 1。
    pub fn db_upsert(&self, table: String, record: DbRecord) -> StorageFuture<'_, u64> {
        self.backend.db_upsert(table, record)
    }

    /// 返回按稳定顺序排列、受数量和字节限额约束的一页记录。
    pub fn db_query(&self, table: String, filter: DbFilter) -> StorageFuture<'_, Vec<DbRecord>> {
        self.backend.db_query(table, filter)
    }

    /// 返回满足条件的全部记录数。
    pub fn db_count(&self, table: String, filter: DbFilter) -> StorageFuture<'_, u64> {
        self.backend.db_count(table, filter)
    }

    /// 修改匹配的记录，返回受影响的记录数。
    pub fn db_update(
        &self,
        table: String,
        filter: DbFilter,
        changes: DbRecord,
    ) -> StorageFuture<'_, u64> {
        self.backend.db_update(table, filter, changes)
    }

    /// 在同一事务中读取并更新指定主键的一条记录。
    pub fn db_update_atomic(
        &self,
        table: String,
        key: DbFilter,
        update: RecordUpdater,
    ) -> StorageFuture<'_, DbRecord> {
        self.backend.db_update_atomic(table, key, update)
    }

    /// 删除匹配的记录，返回受影响的记录数。
    pub fn db_delete(&self, table: String, filter: DbFilter) -> StorageFuture<'_, u64> {
        self.backend.db_delete(table, filter)
    }

    /// 按顺序在同一事务中执行一组写操作，提交后返回各步受影响的记录数。
    pub fn db_transaction(&self, operations: Vec<DbWriteOperation>) -> StorageFuture<'_, Vec<u64>> {
        self.backend.db_transaction(operations)
    }

    /// 停止当前数据库借用的新接纳，并等待它已接纳的命令全部完成。
    pub fn close(&self) -> StorageFuture<'_, ()> {
        self.backend.close()
    }
}
