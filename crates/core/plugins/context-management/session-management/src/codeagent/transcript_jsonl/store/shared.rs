//! JSONL 后端的共享句柄：一个存储实例同时提供「转录后端」与「fork 能力」两个契约。
//!
//! 契约 trait 定义在外部契约仓，无法直接对 `Arc<JsonlStore>` 实现（孤儿规则），因此用本仓的
//! 新类型 [`SharedJsonlStore`] 承接：它只持有一个 `Arc<JsonlStore>` 并把每个方法委托给内部实例，
//! 写队列、加载缓存与会话登记表因此在各句柄之间共享，两个入口看到的是同一份状态。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use context_management_contracts::BoxFuture;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, BoxEntryStream, DeleteReport, EntryRecord, EntryValue, OperationId, ReadChunk,
    ReadParams, ReadStreamParams, Revision, SubSessionSummary, TranscriptError,
    TranscriptStoreBackend, TranscriptStoreEnvironment, TranscriptSummary, TranscriptTarget,
};
use context_management_contracts::transcript::{TranscriptForkReport, TranscriptForkRequest};
use core_contracts::SessionId;

use super::JsonlStore;

/// 共享同一个 [`JsonlStore`] 的后端句柄；克隆只复制 `Arc`。
#[derive(Clone)]
pub struct SharedJsonlStore {
    store: Arc<JsonlStore>,
}

impl SharedJsonlStore {
    /// 用已构造好的存储实例装配句柄。
    pub fn new(store: Arc<JsonlStore>) -> Self {
        Self { store }
    }
}

impl TranscriptStoreBackend for SharedJsonlStore {
    fn kind(&self) -> &'static str {
        <JsonlStore as TranscriptStoreBackend>::kind(&self.store)
    }

    fn translation_store_environment(&self) -> Option<TranscriptStoreEnvironment> {
        <JsonlStore as TranscriptStoreBackend>::translation_store_environment(&self.store)
    }

    fn config_fingerprint(&self) -> Option<String> {
        <JsonlStore as TranscriptStoreBackend>::config_fingerprint(&self.store)
    }

    fn create_transcripts<'a>(
        &'a self,
        session_id: &'a SessionId,
        working_directory: &'a Path,
        parent_session_id: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::create_transcripts(
            &self.store,
            session_id,
            working_directory,
            parent_session_id,
        )
    }

    fn append_entry<'a>(
        &'a self,
        session_id: &'a SessionId,
        entry: EntryValue,
        expected_revision: Option<Revision>,
        operation_id: Option<OperationId>,
    ) -> BoxFuture<'a, Result<AppendReceipt, TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::append_entry(
            &self.store,
            session_id,
            entry,
            expected_revision,
            operation_id,
        )
    }

    fn read_events<'a>(
        &'a self,
        target: &'a TranscriptTarget,
        params: &'a ReadParams,
    ) -> BoxFuture<'a, Result<Vec<EntryRecord>, TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::read_events(&self.store, target, params)
    }

    fn read_events_stream<'a>(
        self: Arc<Self>,
        target: &'a TranscriptTarget,
        params: ReadStreamParams,
        chunk: ReadChunk,
    ) -> BoxEntryStream<'a> {
        <JsonlStore as TranscriptStoreBackend>::read_events_stream(
            Arc::clone(&self.store),
            target,
            params,
            chunk,
        )
    }

    fn flush<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::flush(&self.store, session_id)
    }

    fn relocate_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        to_working_directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::relocate_transcript(
            &self.store,
            session_id,
            to_working_directory,
        )
    }

    fn delete_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        await_deletion: bool,
    ) -> BoxFuture<'a, Result<DeleteReport, TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::delete_transcript(
            &self.store,
            session_id,
            await_deletion,
        )
    }

    fn list_transcripts(
        &self,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<TranscriptSummary>, TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::list_transcripts(&self.store, limit)
    }

    fn list_sub_transcripts<'a>(
        &'a self,
        limit: Option<u32>,
        parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<SubSessionSummary>, TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::list_sub_transcripts(
            &self.store,
            limit,
            parent_session_id,
        )
    }

    fn fork_transcript(
        &self,
        request: TranscriptForkRequest,
    ) -> BoxFuture<'_, Result<TranscriptForkReport, TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::fork_transcript(&self.store, request)
    }

    fn list_session_ids(&self) -> BoxFuture<'_, Result<Vec<SessionId>, TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::list_session_ids(&self.store)
    }

    fn transcript_path<'a>(
        &'a self,
        session_id: &'a SessionId,
        working_directory: Option<&'a Path>,
        parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Option<PathBuf>, TranscriptError>> {
        <JsonlStore as TranscriptStoreBackend>::transcript_path(
            &self.store,
            session_id,
            working_directory,
            parent_session_id,
        )
    }
}
