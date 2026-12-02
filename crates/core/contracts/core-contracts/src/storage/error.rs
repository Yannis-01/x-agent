use std::{error::Error, io};
use thiserror::Error;

/// 操作发生错误的执行阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageStage {
    /// 绑定路径或打开句柄。
    Open,
    /// 读取已有内容。
    Read,
    /// 写入文件或数据库内容。
    Write,
    /// 同步文件内容。
    Sync,
    /// 发布或替换目录项。
    Publish,
    /// 同步已发布的目录项。
    DirectorySync,
    /// 删除目录项。
    Delete,
    /// 截断未完成的尾行。
    Repair,
    /// 开始事务并取得事务执行权。
    Begin,
    /// 提交事务。
    Commit,
    /// 恢复到已知的资源状态。
    Rollback,
    /// 关闭并释放资源。
    Close,
}

/// 存储操作错误；结果无法确认时，不得自动重放原操作。
#[derive(Debug, Error)]
pub enum StorageError {
    /// 路径或其所在文件系统不受支持。
    #[error("invalid storage path: {0}")]
    InvalidPath(String),
    /// 要读取的目标文件不存在。
    #[error("file not found")]
    FileNotFound,
    /// 请求的数据表不存在。
    #[error("table not found: {0}")]
    TableNotFound(String),
    /// 指定主键对应的记录不存在。
    #[error("record not found")]
    RecordNotFound,
    /// 结构声明、查询、配置或普通写入参数无效。
    #[error("invalid storage request: {0}")]
    InvalidQuery(String),
    /// 完整读改写请求或修改回调返回值无效。
    #[error("invalid atomic update: {0}")]
    InvalidUpdate(String),
    /// 结构声明、资源身份或写入与已有状态冲突。
    #[error("storage conflict: {0}")]
    Conflict(String),
    /// 请求的资源正被占用。
    #[error("storage resource is busy")]
    ResourceBusy,
    /// 接纳操作之前已达到配置的资源限额。
    #[error("storage resource limit: {0}")]
    ResourceLimit(&'static str),
    /// 当前插件代次或数据库借用已停止接纳新操作。
    #[error("storage resource is closed")]
    Closed,
    /// 此前出现无法确认的操作结果，当前资源已被隔离，不能继续使用。
    #[error("storage resource is faulted")]
    ResourceFaulted,
    /// 读取时遇到未完成的 JSONL 尾行。
    #[error("storage recovery required at byte {offset}")]
    RecoveryRequired {
        /// 未完成尾行的起始字节偏移。
        offset: u64,
    },
    /// 无法确认持久化、发布或回滚是否完成。
    #[error("storage result is unknown at {stage:?}: {source}")]
    UnknownState {
        /// 导致结果无法确认的执行阶段。
        stage: StorageStage,
        /// 原始错误。
        #[source]
        source: Box<dyn Error + Send + Sync>,
        /// 尝试恢复时产生的错误；未发生恢复错误时为空。
        recovery: Option<Box<dyn Error + Send + Sync>>,
    },
    /// 操作系统 I/O 错误。
    #[error("storage I/O failed at {stage:?}: {source}")]
    Io {
        /// 发生错误的阶段。
        stage: StorageStage,
        /// 原始 I/O 错误。
        #[source]
        source: io::Error,
        /// 后端是否已确认恢复到本次写入之前的状态。
        rolled_back: bool,
    },
    /// 数据库错误，不向调用方暴露特定后端的错误类型。
    #[error("database operation failed at {stage:?}: {source}")]
    Db {
        /// 发生错误的阶段。
        stage: StorageStage,
        /// 原始数据库后端错误。
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// JSON 或 JSONL 内容格式无效。
    #[error("JSON storage failed at byte {offset}: {source}")]
    Json {
        /// 错误在序列化输入或文件中的字节偏移。
        offset: u64,
        /// 原始 JSON 错误。
        #[source]
        source: serde_json::Error,
    },
    /// 操作组中的某一步失败，导致整个事务回滚。
    #[error("transaction operation {index}: {source}")]
    TransactionOperation {
        /// 失败操作在操作组中的位置，从零开始计数。
        index: usize,
        /// 原始错误类别及详细信息。
        #[source]
        source: Box<StorageError>,
    },
}
