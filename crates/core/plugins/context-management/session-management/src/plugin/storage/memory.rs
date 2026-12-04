//! 将同一 SQLite 后端绑定到公共存储接口。
use crate::storage::SqliteStore;
use context_management_contracts::memory::*;
use std::sync::Arc;

impl MemoryStore for SqliteStore {
    fn search_memory_in_scope(
        &self,
        scope: MemoryScope<'_>,
        query: &str,
        limit: i64,
        snippet_byte_limit: i64,
        interrupted: MemorySearchCancellation,
    ) -> Result<Vec<MemorySearchResult>, MemoryStoreError> {
        SqliteStore::search_memory_in_scope(
            self,
            scope,
            query,
            limit,
            snippet_byte_limit,
            move || interrupted.is_cancelled(),
        )
        .map_err(|e| MemoryStoreError(Box::new(e)))
    }
    fn insert_memory_document(
        &self,
        scope: MemoryScope<'_>,
        d: MemoryWrite<'_>,
    ) -> Result<(), MemoryStoreError> {
        SqliteStore::insert_memory_document(
            self,
            d.document_id,
            scope.owner_id,
            scope.workspace_id,
            scope.session_id,
            d.source_type,
            d.content,
            d.content_digest,
            d.schema_version,
            d.now,
        )
        .map_err(|e| MemoryStoreError(Box::new(e)))
    }
    fn delete_memory_document_in_scope(
        &self,
        scope: MemoryScope<'_>,
        id: &str,
        at: &str,
    ) -> Result<(), MemoryStoreError> {
        SqliteStore::delete_memory_document_in_scope(self, scope, id, at)
            .map_err(|e| MemoryStoreError(Box::new(e)))
    }
}

pub(super) struct ManagedMemoryStore {
    pub store: SqliteStore,
    pub gate: Arc<super::StoreGeneration>,
}
impl ManagedMemoryStore {
    fn active(&self) -> Result<agent_runtime_activity::DetachedWritePermit, MemoryStoreError> {
        self.gate.enter().ok_or_else(|| {
            MemoryStoreError(Box::new(std::io::Error::other(
                "memory store generation unavailable",
            )))
        })
    }
}
impl MemoryStore for ManagedMemoryStore {
    fn search_memory_in_scope(
        &self,
        scope: MemoryScope<'_>,
        query: &str,
        limit: i64,
        snippet_byte_limit: i64,
        interrupted: MemorySearchCancellation,
    ) -> Result<Vec<MemorySearchResult>, MemoryStoreError> {
        let _activity = self.active()?;
        let generation = self.gate.generation.clone();
        let result = SqliteStore::search_memory_in_scope(
            &self.store,
            scope,
            query,
            limit,
            snippet_byte_limit,
            move || generation.is_cancelled() || interrupted.is_cancelled(),
        )
        .map_err(|e| MemoryStoreError(Box::new(e)));
        let _activity = self.active()?;
        result
    }
    fn insert_memory_document(
        &self,
        scope: MemoryScope<'_>,
        d: MemoryWrite<'_>,
    ) -> Result<(), MemoryStoreError> {
        let _activity = self.active()?;
        MemoryStore::insert_memory_document(&self.store, scope, d)
    }
    fn delete_memory_document_in_scope(
        &self,
        scope: MemoryScope<'_>,
        id: &str,
        at: &str,
    ) -> Result<(), MemoryStoreError> {
        let _activity = self.active()?;
        MemoryStore::delete_memory_document_in_scope(&self.store, scope, id, at)
    }
}
