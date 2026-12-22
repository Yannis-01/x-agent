//! 分段 swap 文件存储：追加写固定大小段文件，读取走固定预算的 mmap 缓存。
//!
//! swap 文件是可再生缓存（JSONL 是唯一事实源），不需要持久化或崩溃一致性保证：
//! - 冷启动顺序写段文件，不 fsync；
//! - 每个 `MessageStore` 独占会话基目录下的实例子目录，最后一个引用释放时清理；
//! - 映射缓存按字节预算 LRU 淘汰并 unmap，避免工作集随会话增长；
//! - 目录不可写/写盘失败时退化为内存段，不丢消息；文件缺失或损坏按读取错误返回。

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use memmap2::Mmap;

use super::{MessageStoreError, PageId};

pub(crate) const LOG_TARGET: &str = "codeagent_session";

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

pub(crate) enum SegmentData {
    Mmap(Arc<Mmap>),
    Bytes(Arc<Vec<u8>>),
}

impl SegmentData {
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Mmap(mmap) => mmap.as_ref(),
            Self::Bytes(bytes) => bytes.as_slice(),
        }
    }
}

struct MappedCache {
    entries: Vec<(PageId, Arc<Mmap>)>,
    bytes: usize,
    budget: usize,
}

impl MappedCache {
    fn new(budget: usize) -> Self {
        Self {
            entries: Vec::new(),
            bytes: 0,
            budget,
        }
    }

    fn get(&mut self, page_id: PageId) -> Option<Arc<Mmap>> {
        let index = self.entries.iter().position(|(id, _)| *id == page_id)?;
        let entry = self.entries.remove(index);
        let map = Arc::clone(&entry.1);
        self.entries.push(entry);
        Some(map)
    }

    fn contains(&self, page_id: PageId) -> bool {
        self.entries.iter().any(|(id, _)| *id == page_id)
    }

    fn insert(&mut self, page_id: PageId, map: Arc<Mmap>) {
        self.bytes = self.bytes.saturating_add(map.len());
        self.entries.push((page_id, map));
        self.evict();
    }

    fn remove(&mut self, page_id: PageId) {
        if let Some(index) = self.entries.iter().position(|(id, _)| *id == page_id) {
            let (_, map) = self.entries.remove(index);
            self.bytes = self.bytes.saturating_sub(map.len());
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    fn evict(&mut self) {
        while self.bytes > self.budget && !self.entries.is_empty() {
            let (_, map) = self.entries.remove(0);
            self.bytes = self.bytes.saturating_sub(map.len());
        }
    }
}

struct SegmentsState {
    enabled: bool,
    cache: MappedCache,
    fallback: HashMap<PageId, Arc<Vec<u8>>>,
}

/// 分段文件句柄：固定大小段文件 + 预算内 mmap 缓存 + 降级内存段。
pub(crate) struct Segments {
    dir: PathBuf,
    state: Mutex<SegmentsState>,
}

impl Segments {
    pub(crate) fn new(base_dir: PathBuf, ram_budget: usize) -> Self {
        let instance = format!(
            "i{}-{}",
            std::process::id(),
            NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed)
        );
        let dir = base_dir.join(instance);
        let enabled = match fs::create_dir_all(&dir) {
            Ok(()) => true,
            Err(error) => {
                agent_telemetry::event!(Warn, "message_segment_dir_unavailable");
                tracing::warn!(
                    target: LOG_TARGET,
                    { "error.type" = crate::diagnostics::io_error_type(&error) },
                    "message_segment_dir_unavailable"
                );
                false
            }
        };
        Self {
            dir,
            state: Mutex::new(SegmentsState {
                enabled,
                cache: MappedCache::new(ram_budget),
                fallback: HashMap::new(),
            }),
        }
    }

    pub(crate) fn dir(&self) -> &PathBuf {
        &self.dir
    }

    fn path(&self, page_id: PageId) -> PathBuf {
        self.dir.join(format!("{page_id:08x}.swap"))
    }

    fn poisoned() -> MessageStoreError {
        MessageStoreError::SwapIo("segment store poisoned".to_owned())
    }

    /// 顺序写一个已封存段。失败时保留在内存 fallback 中，后续读取仍正确。
    pub(crate) fn write_segment(&self, page_id: PageId, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => {
                agent_telemetry::event!(Warn, "message_segment_store_poisoned");
                tracing::warn!(target: LOG_TARGET, page_id, "message_segment_store_poisoned");
                return;
            }
        };
        if !state.enabled {
            state.fallback.insert(page_id, Arc::new(bytes));
            return;
        }
        let path = self.path(page_id);
        match fs::write(&path, &bytes) {
            Ok(()) => {
                state.fallback.remove(&page_id);
            }
            Err(error) => {
                agent_telemetry::event!(Warn, "message_segment_write_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    page_id,
                    "error.type" = crate::diagnostics::io_error_type(&error),
                    "message_segment_write_failed"
                );
                state.fallback.insert(page_id, Arc::new(bytes));
            }
        }
    }

    pub(crate) fn load(&self, page_id: PageId) -> Result<SegmentData, MessageStoreError> {
        {
            let mut state = self.state.lock().map_err(|_| Self::poisoned())?;
            if let Some(bytes) = state.fallback.get(&page_id) {
                return Ok(SegmentData::Bytes(Arc::clone(bytes)));
            }
            if let Some(map) = state.cache.get(page_id) {
                return Ok(SegmentData::Mmap(map));
            }
        }
        let path = self.path(page_id);
        let file = File::open(&path).map_err(|error| {
            MessageStoreError::SwapIo(format!("segment {page_id} open failed: {error}"))
        })?;
        let metadata = file.metadata().map_err(|error| {
            MessageStoreError::SwapIo(format!("segment {page_id} stat failed: {error}"))
        })?;
        if metadata.len() == 0 {
            return Err(MessageStoreError::SwapIo(format!(
                "segment {page_id} is empty"
            )));
        }
        // swap 段封存后不可变，映射由本结构生命周期与 LRU 缓存管理。
        let mmap = unsafe { Mmap::map(&file) }.map_err(|error| {
            MessageStoreError::SwapIo(format!("segment {page_id} mmap failed: {error}"))
        })?;
        let map = Arc::new(mmap);
        let mut state = self.state.lock().map_err(|_| Self::poisoned())?;
        if let Some(bytes) = state.fallback.get(&page_id) {
            return Ok(SegmentData::Bytes(Arc::clone(bytes)));
        }
        if let Some(existing) = state.cache.get(page_id) {
            return Ok(SegmentData::Mmap(existing));
        }
        state.cache.insert(page_id, Arc::clone(&map));
        Ok(SegmentData::Mmap(map))
    }

    /// 页不再含 live 槽位时移除映射（文件保留；后续需要时重新映射）。
    pub(crate) fn unmap(&self, page_id: PageId) {
        if let Ok(mut state) = self.state.lock() {
            state.cache.remove(page_id);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_mapped(&self, page_id: PageId) -> bool {
        self.state
            .lock()
            .map(|state| state.cache.contains(page_id) || state.fallback.contains_key(&page_id))
            .unwrap_or(false)
    }

    #[cfg(test)]
    pub(crate) fn mapped_segments(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.cache.entries.len())
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn mapped_bytes(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.cache.bytes)
            .unwrap_or(0)
    }
}

impl Drop for Segments {
    fn drop(&mut self) {
        // 先释放全部 mmap/内存引用，再删除实例目录与空的会话基目录。
        if let Ok(mut state) = self.state.lock() {
            state.cache.clear();
            state.fallback.clear();
        }
        if let Ok(state) = self.state.get_mut() {
            state.cache.entries.clear();
            state.fallback.clear();
        }
        let _ = fs::remove_dir_all(&self.dir);
        if let Some(parent) = self.dir.parent() {
            let _ = fs::remove_dir(parent);
        }
    }
}
