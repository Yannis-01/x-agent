//! 首版可信记忆插件，使用 SQLite FTS5 Unicode61 生成上下文候选。

use crate::retrieval::{check_active, scope_ids};
use core_contracts::CallContext;
use session_management_contracts::memory::{MemoryScope, MemorySearchCancellation, MemoryStore};
use std::sync::Arc;

pub use session_management_contracts::memory::{
    MemoryCandidate, MemoryError, MemorySearchLimits, MemoryWrite,
};

/// 可信内建记忆插件。文档和索引由同一个 Storage 事务维护。
#[derive(Clone)]
pub struct SqliteMemory {
    store: Arc<dyn MemoryStore>,
}

impl SqliteMemory {
    pub fn new(store: impl MemoryStore) -> Self {
        Self {
            store: Arc::new(store),
        }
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
        let hits = self.store.search_memory_in_scope(
            scope,
            &query,
            limit,
            snippet_limit,
            MemorySearchCancellation {
                token: cancellation,
                deadline,
            },
        );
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
        self.store.insert_memory_document(scope, document)?;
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
