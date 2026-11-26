//! 可替换记忆与存储能力的公共契约。

use crate::CallContext;
use thiserror::Error;

/// 单次检索返回的候选数和所有候选摘要的 UTF-8 字节预算。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemorySearchLimits {
    pub max_results: usize,
    pub max_snippet_bytes: usize,
}

/// 记忆摘要及其稳定引用，供上下文构建器消费。
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryCandidate {
    pub reference_id: String,
    pub session_id: Option<String>,
    pub source_type: String,
    pub snippet: String,
    pub rank: f64,
}

/// 由可信调用方提交的可检索内容与来源元数据。
pub struct MemoryWrite<'a> {
    pub document_id: &'a str,
    pub source_type: &'a str,
    pub content: &'a str,
    pub content_digest: &'a str,
    pub schema_version: &'a str,
    pub now: &'a str,
}

#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("memory retrieval unavailable")]
    Unavailable,
    #[error("memory operations require a subject and workspace")]
    MissingScope,
    #[error("memory operation was cancelled")]
    Cancelled,
    #[error("memory operation deadline elapsed")]
    DeadlineExceeded,
    #[error(transparent)]
    Storage(#[from] MemoryStoreError),
}

/// 可信内建检索实现。结果须按主体、工作区及当前会话过滤，并遵守候选数量与摘要字节限制。
pub trait MemoryRetrieval: Send + Sync + 'static {
    fn search(
        &self,
        context: &CallContext,
        query: &str,
        limits: MemorySearchLimits,
    ) -> Result<Vec<MemoryCandidate>, MemoryError>;
}

/// 后端无关的存储错误，保留原始错误链供诊断。
#[derive(Debug, Error)]
#[error("memory store operation failed: {0}")]
pub struct MemoryStoreError(pub Box<dyn std::error::Error + Send + Sync>);

#[derive(Clone, Copy)]
pub struct MemoryScope<'a> {
    pub owner_id: &'a str,
    pub workspace_id: &'a str,
    pub session_id: Option<&'a str>,
}

#[derive(Debug)]
pub struct MemorySearchResult {
    pub document_id: String,
    pub session_id: Option<String>,
    pub source_type: String,
    pub snippet: String,
    pub rank: f64,
}

/// Passive cancellation state: evaluating it never invokes caller code.
#[derive(Clone, Debug)]
pub struct MemorySearchCancellation {
    pub token: crate::CancellationToken,
    pub deadline: std::time::Instant,
}
impl MemorySearchCancellation {
    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled() || std::time::Instant::now() >= self.deadline
    }
}

pub trait MemoryStore: Send + Sync + 'static {
    fn search_memory_in_scope(
        &self,
        scope: MemoryScope<'_>,
        query: &str,
        limit: i64,
        snippet_byte_limit: i64,
        interrupted: MemorySearchCancellation,
    ) -> Result<Vec<MemorySearchResult>, MemoryStoreError>;
    fn insert_memory_document(
        &self,
        scope: MemoryScope<'_>,
        document: MemoryWrite<'_>,
    ) -> Result<(), MemoryStoreError>;
    fn delete_memory_document_in_scope(
        &self,
        scope: MemoryScope<'_>,
        document_id: &str,
        deleted_at: &str,
    ) -> Result<(), MemoryStoreError>;
}
