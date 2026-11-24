//! 记忆文档及其 SQLite FTS5 索引。

#![allow(clippy::too_many_arguments)]

use super::*;
use rusqlite::{OptionalExtension, params};

/// 用于校验持久化工作区及会话归属的检索范围。
#[derive(Clone, Copy)]
pub struct MemoryScope<'a> {
    pub owner_id: &'a str,
    pub workspace_id: &'a str,
    pub session_id: Option<&'a str>,
}

impl SqliteStore {
    pub fn insert_memory_document(
        &self,
        document_id: &str,
        owner_id: &str,
        workspace_id: &str,
        session_id: Option<&str>,
        source_type: &str,
        content: &str,
        content_digest: &str,
        schema_version: &str,
        now: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|transaction| {
            require_memory_scope(transaction, MemoryScope { owner_id, workspace_id, session_id })?;
            transaction.execute(
                "INSERT INTO memory_documents(document_id, owner_id, workspace_id, session_id, source_type, content, content_digest, schema_version, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![document_id, owner_id, workspace_id, session_id, source_type, content, content_digest, schema_version, now],
            )?;
            let rowid: i64 = transaction.query_row(
                "SELECT rowid FROM memory_documents WHERE document_id = ?1",
                params![document_id],
                |row| row.get(0),
            )?;
            transaction.execute(
                "INSERT INTO memory_documents_fts(rowid, content) VALUES (?1, ?2)",
                params![rowid, content],
            )?;
            Ok(())
        })
    }

    /// 按主体执行原始 FTS5 查询，供可信存储维护代码使用。
    pub fn search_memory(
        &self,
        owner_id: &str,
        query: &str,
        limit: i64,
    ) -> StorageResult<Vec<MemorySearchResult>> {
        if query.trim().is_empty() || limit <= 0 {
            return Ok(Vec::new());
        }
        self.with_read_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT m.document_id, m.session_id, m.source_type,
                        snippet(memory_documents_fts, 0, '[', ']', '…', 16),
                        bm25(memory_documents_fts)
                 FROM memory_documents_fts
                 JOIN memory_documents AS m ON m.rowid = memory_documents_fts.rowid
                 WHERE memory_documents_fts MATCH ?1
                   AND m.owner_id = ?2
                   AND m.deleted_at IS NULL
                 ORDER BY bm25(memory_documents_fts)
                 LIMIT ?3",
            )?;
            let rows = statement.query_map(params![query, owner_id, limit], memory_result)?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// 在同一读取快照内校验归属，再从可见文档中按相关性去重及取前 N 条。
    pub fn search_memory_in_scope(
        &self,
        scope: MemoryScope<'_>,
        query: &str,
        limit: i64,
        snippet_byte_limit: i64,
        mut interrupted: impl FnMut() -> bool + Send + 'static,
    ) -> StorageResult<Vec<MemorySearchResult>> {
        if interrupted() {
            return Ok(Vec::new());
        }
        self.with_interruptible_read_transaction(interrupted, |transaction| {
            scoped_hits(transaction, scope, query, limit, snippet_byte_limit)
        })
    }

    pub fn delete_memory_document(&self, document_id: &str, deleted_at: &str) -> StorageResult<()> {
        self.with_transaction(|transaction| {
            delete_memory(transaction, None, document_id, deleted_at)
        })
    }

    /// 删除必须使用文档写入时的范围，权限校验和索引变更共享写事务。
    pub fn delete_memory_document_in_scope(
        &self,
        scope: MemoryScope<'_>,
        document_id: &str,
        deleted_at: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|transaction| {
            require_memory_scope(transaction, scope)?;
            delete_memory(transaction, Some(scope), document_id, deleted_at)
        })
    }
}

fn scoped_hits(
    connection: &Connection,
    scope: MemoryScope<'_>,
    query: &str,
    limit: i64,
    snippet_byte_limit: i64,
) -> StorageResult<Vec<MemorySearchResult>> {
    require_memory_scope(connection, scope)?;
    if query.trim().is_empty() || limit <= 0 || snippet_byte_limit <= 0 {
        return Ok(Vec::new());
    }
    // 排序只读元数据，只有最终候选才读取摘要。先按字符限制 SQLite 返回量，插件再按 UTF-8 字节裁剪。
    let mut statement = connection.prepare(
        "WITH matches AS MATERIALIZED (
                    SELECT m.rowid AS document_rowid, m.document_id, m.session_id,
                           m.source_type, m.content_digest,
                           bm25(memory_documents_fts) AS score
                    FROM memory_documents_fts
                    JOIN memory_documents AS m ON m.rowid = memory_documents_fts.rowid
                    WHERE memory_documents_fts MATCH ?1 AND m.owner_id = ?2
                      AND m.workspace_id = ?3 AND (m.session_id IS NULL OR m.session_id = ?4)
                      AND m.deleted_at IS NULL
                 ), ranked AS (
                    SELECT *, ROW_NUMBER() OVER (
                        PARTITION BY content_digest ORDER BY score, document_id
                    ) AS duplicate_rank
                    FROM matches
                 ), chosen AS MATERIALIZED (
                    SELECT document_rowid, document_id, session_id, source_type, score FROM ranked
                    WHERE duplicate_rank = 1 ORDER BY score, document_id LIMIT ?5
                 )
                 SELECT document_id, session_id, source_type, (
                    SELECT substr(snippet(memory_documents_fts, 0, '[', ']', '…', 16), 1, ?6)
                    FROM memory_documents_fts
                    WHERE memory_documents_fts MATCH ?1 AND rowid = chosen.document_rowid
                 ), score FROM chosen ORDER BY score, document_id",
    )?;
    let rows = statement.query_map(
        params![
            query,
            scope.owner_id,
            scope.workspace_id,
            scope.session_id,
            limit,
            snippet_byte_limit,
        ],
        memory_result,
    )?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn memory_result(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemorySearchResult> {
    Ok(MemorySearchResult {
        document_id: row.get(0)?,
        session_id: row.get(1)?,
        source_type: row.get(2)?,
        snippet: row.get(3)?,
        rank: row.get(4)?,
    })
}

fn require_memory_scope(connection: &Connection, scope: MemoryScope<'_>) -> StorageResult<()> {
    let authorized: bool = connection.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM workspaces WHERE owner_id = ?1 AND workspace_id = ?2
              AND (?3 IS NULL OR EXISTS (
                  SELECT 1 FROM sessions WHERE session_id = ?3 AND workspace_id = ?2
              ))
        )",
        params![scope.owner_id, scope.workspace_id, scope.session_id],
        |row| row.get(0),
    )?;
    if !authorized {
        return Err(StorageError::NotFound("memory scope".into()));
    }
    Ok(())
}

fn delete_memory(
    transaction: &rusqlite::Transaction<'_>,
    scope: Option<MemoryScope<'_>>,
    document_id: &str,
    deleted_at: &str,
) -> StorageResult<()> {
    let (rowid, content, already_deleted): (i64, String, bool) = transaction
        .query_row(
            "SELECT rowid, content, deleted_at IS NOT NULL FROM memory_documents
             WHERE document_id = ?1 AND (?2 IS NULL OR (
                 owner_id = ?2 AND workspace_id = ?3 AND session_id IS ?4
             ))",
            params![
                document_id,
                scope.map(|scope| scope.owner_id),
                scope.map(|scope| scope.workspace_id),
                scope.and_then(|scope| scope.session_id),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| StorageError::NotFound(format!("memory document {document_id}")))?;
    if !already_deleted {
        // 外部内容表删除索引词项时需要原文，重试已删除文档时跳过索引操作。
        transaction.execute(
            "INSERT INTO memory_documents_fts(memory_documents_fts, rowid, content)
             VALUES ('delete', ?1, ?2)",
            params![rowid, content],
        )?;
        transaction.execute(
            "UPDATE memory_documents SET deleted_at = ?2, updated_at = ?2 WHERE rowid = ?1",
            params![rowid, deleted_at],
        )?;
    }
    Ok(())
}
