//! 首版可信记忆插件，使用 SQLite FTS5 Unicode61 生成上下文候选。

use crate::retrieval::{check_active, scope_ids};
use agent_contracts::CallContext;
use agent_storage_sqlite::{MemoryScope, SqliteStore, StorageError};
use std::time::Instant;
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
    Storage(#[from] StorageError),
}

/// 可信内建记忆插件。文档和索引由同一个 Storage 事务维护。
#[derive(Clone)]
pub struct SqliteMemory {
    store: SqliteStore,
}

impl SqliteMemory {
    pub fn new(store: SqliteStore) -> Self {
        Self { store }
    }

    /// 检索当前工作区的共享记忆及当前会话的私有记忆。
    pub fn search(
        &self,
        context: &CallContext,
        query: &str,
        limits: MemorySearchLimits,
    ) -> Result<Vec<MemoryCandidate>, MemoryError> {
        let scope = scope(context)?;
        let query = literal_query(query);
        let max_hits = limits.max_results.min(limits.max_snippet_bytes);
        let limit = i64::try_from(max_hits).unwrap_or(i64::MAX);
        let snippet_limit = i64::try_from(limits.max_snippet_bytes).unwrap_or(i64::MAX);
        let cancellation = context.cancellation_token.clone();
        let deadline = context.deadline;
        let hits =
            self.store
                .search_memory_in_scope(scope, &query, limit, snippet_limit, move || {
                    cancellation.is_cancelled() || Instant::now() >= deadline
                });
        check_active(context)?;

        let mut candidates = Vec::new();
        let mut remaining = limits.max_snippet_bytes;
        for hit in hits? {
            // 摘要裁剪保留 UTF-8 字符边界和原有相关性顺序。
            let mut snippet = hit.snippet;
            if snippet.len() > remaining {
                snippet.truncate(snippet.floor_char_boundary(remaining));
            }
            if snippet.is_empty() {
                break;
            }
            remaining -= snippet.len();
            candidates.push(MemoryCandidate {
                reference_id: hit.document_id,
                session_id: hit.session_id,
                source_type: hit.source_type,
                snippet,
                rank: hit.rank,
            });
        }
        Ok(candidates)
    }

    pub fn insert(
        &self,
        context: &CallContext,
        document: MemoryWrite<'_>,
    ) -> Result<(), MemoryError> {
        let scope = scope(context)?;
        self.store.insert_memory_document(
            document.document_id,
            scope.owner_id,
            scope.workspace_id,
            scope.session_id,
            document.source_type,
            document.content,
            document.content_digest,
            document.schema_version,
            document.now,
        )?;
        Ok(())
    }

    pub fn delete(
        &self,
        context: &CallContext,
        document_id: &str,
        deleted_at: &str,
    ) -> Result<(), MemoryError> {
        self.store
            .delete_memory_document_in_scope(scope(context)?, document_id, deleted_at)?;
        Ok(())
    }
}

fn scope(context: &CallContext) -> Result<MemoryScope<'_>, MemoryError> {
    let (owner_id, workspace_id) = scope_ids(context)?;
    Ok(MemoryScope {
        owner_id,
        workspace_id,
        session_id: context.session_id.as_ref().map(|id| id.as_str()),
    })
}

fn literal_query(query: &str) -> String {
    // 对自然语言片段作 FTS5 引号转义，具体 Unicode 分词交给 SQLite。
    let mut literal = String::new();
    for term in query
        .split(|character: char| character.is_whitespace() || character == '\0')
        .filter(|term| !term.is_empty())
    {
        if !literal.is_empty() {
            literal.push_str(" OR ");
        }
        literal.push('"');
        for character in term.chars() {
            literal.push(character);
            if character == '"' {
                literal.push('"');
            }
        }
        literal.push('"');
    }
    literal
}
