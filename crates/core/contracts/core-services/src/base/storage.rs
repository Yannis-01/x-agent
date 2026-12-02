//! 由调用方指定本地保存位置的类型化 Cordis 存储服务。
use std::{path::PathBuf, sync::Arc};

use core_contracts::storage::{
    DatabaseHandle, DatabaseOpener, FileBackend, JsonlBackend, JsonlRepairReport, StorageFuture,
};
use serde_json::Value;

/// 将三种存储介质的请求分别委托给独立选择的后端。
pub struct StorageService {
    db: Arc<dyn DatabaseOpener>,
    jsonl: Arc<dyn JsonlBackend>,
    file: Arc<dyn FileBackend>,
}

impl StorageService {
    /// 为当前服务实例分别装配数据库、JSONL 和普通文件后端。
    pub fn new(
        db: Arc<dyn DatabaseOpener>,
        jsonl: Arc<dyn JsonlBackend>,
        file: Arc<dyn FileBackend>,
    ) -> Self {
        Self { db, jsonl, file }
    }

    /// 在调用方指定的本地路径打开受管理的 SQLite 数据库借用。
    pub fn open_database(&self, path: PathBuf) -> StorageFuture<'_, DatabaseHandle> {
        self.db.open_database(path)
    }

    /// 追加一条记录，持久化完成后返回。
    pub fn append_jsonl(&self, path: PathBuf, entry: Value) -> StorageFuture<'_, ()> {
        self.jsonl.append_jsonl(path, entry)
    }

    /// 按记录偏移读取受数量和字节限额约束的完整 JSON 记录。
    pub fn read_jsonl(
        &self,
        path: PathBuf,
        offset: u64,
        limit: usize,
    ) -> StorageFuture<'_, Vec<Value>> {
        self.jsonl.read_jsonl(path, offset, limit)
    }

    /// 等待屏障之前已接纳且仍在途的追加请求完成。
    pub fn flush_jsonl(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        self.jsonl.flush_jsonl(path)
    }

    /// 排空并关闭指定路径的 JSONL 写入器。
    pub fn close_jsonl(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        self.jsonl.close_jsonl(path)
    }

    /// 核验已有完整记录，只移除末尾未完成的半行。
    pub fn repair_jsonl_tail(&self, path: PathBuf) -> StorageFuture<'_, JsonlRepairReport> {
        self.jsonl.repair_jsonl_tail(path)
    }

    /// 原子替换整个文件，返回写入的字节数。
    pub fn save_file(&self, path: PathBuf, data: Vec<u8>) -> StorageFuture<'_, u64> {
        self.file.save_file(path, data)
    }

    /// 从同一个文件版本中，按字节偏移读取受限长度的内容。
    pub fn read_file(
        &self,
        path: PathBuf,
        offset: u64,
        limit: usize,
    ) -> StorageFuture<'_, Vec<u8>> {
        self.file.read_file(path, offset, limit)
    }

    /// 删除文件；文件已不存在时仍返回成功，支持重复调用。
    pub fn delete_file(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        self.file.delete_file(path)
    }

    /// 检查指定位置是否存在普通文件。
    pub fn file_exists(&self, path: PathBuf) -> StorageFuture<'_, bool> {
        self.file.file_exists(path)
    }
}

impl cordis_rs::Service for StorageService {
    const NAME: &'static str = "codeagent.storage";
}
