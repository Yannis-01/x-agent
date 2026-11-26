//! 后端无关的记忆存储槽。
use agent_contracts::memory::*;
use cordis_kernel::Service;
use std::sync::Arc;

/// 所有记忆实现共享同一个服务类型；运行代次检查由提供插件的适配器执行。
#[derive(Clone)]
pub struct MemoryService(Arc<dyn MemoryRetrieval>);

impl MemoryService {
    pub fn new(retrieval: impl MemoryRetrieval) -> Self {
        Self(Arc::new(retrieval))
    }
}

impl Service for MemoryService {
    const NAME: &'static str = "codeagent.memory.retrieval";
}

impl MemoryRetrieval for MemoryService {
    fn search(
        &self,
        context: &agent_contracts::CallContext,
        query: &str,
        limits: MemorySearchLimits,
    ) -> Result<Vec<MemoryCandidate>, MemoryError> {
        self.0.search(context, query, limits)
    }
}

#[derive(Clone)]
pub struct MemoryStoreService(Arc<dyn MemoryStore>);
impl MemoryStoreService {
    pub fn new(backend: impl MemoryStore) -> Self {
        Self(Arc::new(backend))
    }
}
impl Service for MemoryStoreService {
    const NAME: &'static str = "codeagent.memory.store";
}
impl MemoryStore for MemoryStoreService {
    fn search_memory_in_scope(
        &self,
        scope: MemoryScope<'_>,
        query: &str,
        limit: i64,
        snippet_byte_limit: i64,
        interrupted: Box<dyn FnMut() -> bool + Send>,
    ) -> Result<Vec<MemorySearchResult>, MemoryStoreError> {
        self.0
            .search_memory_in_scope(scope, query, limit, snippet_byte_limit, interrupted)
    }
    fn insert_memory_document(
        &self,
        scope: MemoryScope<'_>,
        document: MemoryWrite<'_>,
    ) -> Result<(), MemoryStoreError> {
        self.0.insert_memory_document(scope, document)
    }
    fn delete_memory_document_in_scope(
        &self,
        scope: MemoryScope<'_>,
        document_id: &str,
        deleted_at: &str,
    ) -> Result<(), MemoryStoreError> {
        self.0
            .delete_memory_document_in_scope(scope, document_id, deleted_at)
    }
}
