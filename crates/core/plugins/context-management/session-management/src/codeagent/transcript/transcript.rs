mod compat;

use context_management_contracts::BoxFuture;
use context_management_contracts::session::ListSessionsParams;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, BoxEntryStream, DeleteReport, EntryInput, EntryRecord, EntryType, EntryValue,
    MetadataChangedEntry, OperationId, ReadChunk, ReadDirection, ReadOptions, ReadParams,
    ReadStreamParams, Revision, StoreError, SubSessionSummary, TranscriptApi,
    TranscriptCompatibleBackend, TranscriptError, TranscriptForkReport, TranscriptForkRequest,
    TranscriptMessageInput, TranscriptStoreBackend, TranscriptSummary, TranscriptTarget,
};
use context_management_contracts::transcript::{EntryTypeExt, metadata_change_subtype};
use context_management_contracts::transcript::{
    chunked_entries_stream, empty_entry_stream, error_entry_stream,
};
use core_contracts::SessionId;
use futures_util::StreamExt;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use super::pending::{PendingInit, PendingInits};
use crate::codeagent::session::ids::APP_VERSION;

const LOG_TARGET: &str = "codeagent_transcript";
const REGISTRY_POISONED: &str = "transcript backend registry poisoned";

/// 转录端口：维护进程级候选后端集合与会话级选型表。
///
/// `register_store` 对同类后端去重（按 `kind()`），先注册者生效；唯一的例外是配置指纹相等的幂等
/// 重注册（R35）：两边指纹都是 `Some` 且相等时返回 `Ok(())`，先注册的实例保留——框架因提供方重启
/// 再次 `apply` 后端插件时不会误报冲突，而带着不同配置的重复注册仍以 `AlreadyRegistered` 拒绝。
/// 兼容插槽（`register_compat_store`）不承接常规读写，只负责转换：每个会话级接口执行前都先看主后端
/// 是否持有该会话，没有就由第一个能承接的插槽翻译并生成主后端可加载的 v2 会话，再按正常会话从
/// 主后端定位并加载，见 `compat` 模块。列表以插槽补充主后端没有的主会话与子会话。
/// `create_transcripts` 为会话选型，仅在所选后端初始化成功后登记；其余接口按会话路由到已选后端。
/// 没有注册兼容插槽时不做这项检查：会话尚未登记选型时，若只有一个候选后端则回退到它。
///
/// `create_session` 不建文件：会话在首条 user 消息前以内存 transcript 运行，init 与所有条目
/// 先登记在 [`PendingInits`] 的缓冲里；`read_events` / 流式读取返回内存视图，`append_entry`
/// 在第一条 user 消息写入时把 init、缓冲条目与本次消息按顺序物化，因此 init 恒为转录首条记录。
/// 待落盘会话上的 `flush` / `relocate_transcript` / `delete_transcript` 不建文件；
/// `get_transcript_path` 按登记的落点回答将要落盘的路径，同样不建文件，也不触发插槽导入。
#[derive(Clone, Default)]
pub struct Transcript {
    /// 候选后端，按注册顺序存放。
    candidates: Arc<RwLock<Vec<Arc<dyn TranscriptStoreBackend>>>>,
    /// 兼容插槽，按注册顺序存放；只在主后端都不持有会话时参与。
    compat: Arc<RwLock<Vec<Arc<dyn TranscriptCompatibleBackend>>>>,
    /// 会话级选型表：会话 ID → 候选后端下标。
    selections: Arc<Mutex<HashMap<SessionId, usize>>>,
    /// 同一会话的初始化串行锁；等待者复用首个成功结果。
    init_locks: Arc<Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>>,
    /// 同一会话的兼容导入串行锁；等待者复用首个成功结果。
    import_locks: Arc<Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>>,
    /// 待落盘的会话初始化登记表；与 `Session` 插件、记账元数据插件共享同一份状态。
    pending: PendingInits,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    /// 列出主后端与兼容插槽的转录摘要；`session.list` 的筛选条件透传给兼容插槽以缩小扫描范围，
    /// 主后端仍按 `limit` 截取。
    async fn list_transcripts_inner(
        &self,
        params: &ListSessionsParams,
    ) -> Result<Vec<TranscriptSummary>, TranscriptError> {
        let candidates = self.candidates()?;
        let limit = params
            .limit
            .map(|limit| u32::try_from(limit).unwrap_or(u32::MAX));
        // 每个会话只落在一个后端，列表取全部候选后端的并集，再补上兼容插槽里主后端没有的会话。
        let mut summaries = Vec::new();
        for backend in candidates {
            // 任一后端扫描失败即报告失败，不以部分结果冒充完整列表。
            summaries.extend(backend.list_transcripts(limit).await?);
        }
        self.merge_compat_listings(&mut summaries, params).await?;
        // 跨后端按全局更新时间倒序合并；各后端已按 limit 截取，不会漏掉全局前 limit 条。
        summaries.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| left.session_id.cmp(&right.session_id))
        });
        if let Some(limit) = params.limit {
            summaries.truncate(limit);
        }
        Ok(summaries)
    }

    /// 列出主后端与兼容插槽的子代理会话摘要；语义同 [`Self::list_transcripts_inner`]。
    async fn list_sub_transcripts_inner(
        &self,
        params: &ListSessionsParams,
        parent_session_id: Option<&SessionId>,
    ) -> Result<Vec<SubSessionSummary>, TranscriptError> {
        let candidates = self.candidates()?;
        let limit = params
            .limit
            .map(|limit| u32::try_from(limit).unwrap_or(u32::MAX));
        // 与主转录扫描同一套口径：任一后端失败即整体失败，跨后端按更新时间倒序合并。
        let mut listed = Vec::new();
        for backend in candidates {
            listed.extend(
                backend
                    .list_sub_transcripts(limit, parent_session_id)
                    .await?,
            );
        }
        self.merge_compat_sub_listings(&mut listed, params, parent_session_id)
            .await?;
        listed.sort_by(|left, right| {
            right
                .summary
                .updated_at
                .cmp(&left.summary.updated_at)
                .then_with(|| left.summary.session_id.cmp(&right.summary.session_id))
        });
        if let Some(limit) = params.limit {
            listed.truncate(limit);
        }
        Ok(listed)
    }

    /// 待落盘初始化登记表：装配层把它发布成 Cordis 服务，测试用它构造共享同一份状态的会话服务。
    pub fn pending_inits(&self) -> PendingInits {
        self.pending.clone()
    }

    /// 会话关闭或删除：丢弃该会话的选型、串行锁槽位与待落盘登记。
    ///
    /// 重启或重开同一会话时按磁盘内容重新选型与导入，不依赖这些进程内缓存。
    pub fn forget_session(&self, session_id: &SessionId) {
        self.pending.forget(session_id);
        self.forget_selection(session_id);
        if let Ok(mut locks) = self.init_locks.lock() {
            locks.remove(session_id);
        }
        if let Ok(mut locks) = self.import_locks.lock() {
            locks.remove(session_id);
        }
    }

    fn candidates(&self) -> Result<Vec<Arc<dyn TranscriptStoreBackend>>, TranscriptError> {
        self.candidates
            .read()
            .map(|candidates| candidates.clone())
            .map_err(|_| registry_poisoned(""))
    }

    /// 该会话的初始化串行锁（首次使用时创建）。
    fn init_lock(
        &self,
        session_id: &SessionId,
    ) -> Result<Arc<tokio::sync::Mutex<()>>, TranscriptError> {
        session_lock(&self.init_locks, session_id)
    }

    /// 该会话的兼容导入串行锁（首次使用时创建）。
    fn import_lock(
        &self,
        session_id: &SessionId,
    ) -> Result<Arc<tokio::sync::Mutex<()>>, TranscriptError> {
        session_lock(&self.import_locks, session_id)
    }

    /// 会话在选型表里登记的后端下标。
    fn selected_index(&self, session_id: &SessionId) -> Option<usize> {
        self.selections
            .lock()
            .ok()
            .and_then(|selections| selections.get(session_id).copied())
    }

    /// 登记会话的选型结果。
    fn remember_selection(&self, session_id: &SessionId, index: usize) {
        let _ = self
            .selections
            .lock()
            .map(|mut selections| selections.insert(session_id.clone(), index));
    }

    /// 清除会话的选型登记：主后端上的转录删除后，选型表不能再把该会话当作已持有。
    fn forget_selection(&self, session_id: &SessionId) {
        let _ = self
            .selections
            .lock()
            .map(|mut selections| selections.remove(session_id));
    }

    /// 选型并让后端初始化转录。调用方必须持有该会话的 [`Self::init_lock`]。
    async fn create_selected(
        &self,
        session_id: &SessionId,
        working_directory: &Path,
        parent_session_id: Option<SessionId>,
    ) -> Result<(), TranscriptError> {
        if let Some(index) = self.selected_index(session_id)
            && self.candidates()?.get(index).is_some()
        {
            return Ok(());
        }
        let (backend, index) = self.select_candidate(session_id).await?;
        backend
            .create_transcripts(session_id, working_directory, parent_session_id)
            .await?;
        // 只有初始化成功才登记选型结果。
        self.remember_selection(session_id, index);
        Ok(())
    }

    async fn append_to_backend(
        &self,
        session_id: &SessionId,
        value: EntryValue,
        expected_revision: Option<Revision>,
        operation_id: Option<OperationId>,
    ) -> Result<AppendReceipt, TranscriptError> {
        self.backend_for(session_id)
            .await?
            .append_entry(session_id, value, expected_revision, operation_id)
            .await
    }

    /// 第一条 user 消息把内存侧会话转为持久化：先写 init，再按顺序补写缓存的条目，最后写本次消息。
    ///
    /// 中途失败时保留尚未写入的缓存与 `initialized` 状态，下一次写入从断点继续。
    async fn persist_pending_and_append(
        &self,
        session_id: &SessionId,
        value: EntryValue,
        expected_revision: Option<Revision>,
        operation_id: Option<OperationId>,
    ) -> Result<AppendReceipt, TranscriptError> {
        let Some(pending) = self.pending.get(session_id) else {
            return self
                .append_to_backend(session_id, value, expected_revision, operation_id)
                .await;
        };
        if let Some(expected) = expected_revision
            && expected != pending.next_revision()
        {
            return Err(TranscriptError::StaleRevision {
                expected,
                actual: pending.next_revision(),
            });
        }
        if let Some(operation_id) = operation_id.as_deref()
            && let Some(existing) = pending
                .buffered()
                .iter()
                .find(|entry| entry.operation_id().map(String::as_str) == Some(operation_id))
        {
            return Ok(existing.receipt().clone());
        }
        let backend = if pending.initialized() {
            self.backend_for(session_id).await?
        } else {
            self.create_selected(
                session_id,
                pending.working_directory(),
                pending.parent_session_id().cloned(),
            )
            .await?;
            let backend = self.backend_for(session_id).await?;
            backend
                .append_entry(
                    session_id,
                    with_entry_envelope(session_id, entry_value(pending.entry_clone())),
                    None,
                    None,
                )
                .await?;
            self.pending.mark_initialized(session_id);
            backend
        };
        for buffered in pending.buffered() {
            backend
                .append_entry(
                    session_id,
                    buffered.value().clone(),
                    None,
                    buffered.operation_id().cloned(),
                )
                .await?;
            self.pending.pop_first_buffered(session_id);
        }
        let receipt = backend
            .append_entry(session_id, value, None, operation_id)
            .await?;
        self.pending.forget(session_id);
        Ok(receipt)
    }

    /// `create_transcripts` 的选型：会话已有转录（含刚经兼容插槽导入的）就落在持有它的主后端，
    /// 否则按新会话规则取首个候选后端。
    async fn select_candidate(
        &self,
        session_id: &SessionId,
    ) -> Result<(Arc<dyn TranscriptStoreBackend>, usize), TranscriptError> {
        match self.backend_for(session_id).await {
            Ok(backend) => {
                let index = self.selected_index(session_id).unwrap_or(0);
                Ok((backend, index))
            }
            Err(TranscriptError::BackendUnavailable { .. }) => self.new_session_backend(session_id),
            Err(error) => Err(error),
        }
    }

    /// 新会话的选型：取首个候选后端。
    fn new_session_backend(
        &self,
        session_id: &SessionId,
    ) -> Result<(Arc<dyn TranscriptStoreBackend>, usize), TranscriptError> {
        self.candidates()?
            .first()
            .cloned()
            .map(|backend| (backend, 0))
            .ok_or_else(|| unavailable(session_id))
    }

    /// 定位待落盘会话的落点时使用的后端：选型表已登记则用它，否则取首个候选后端。
    fn pending_backend(
        &self,
        session_id: &SessionId,
    ) -> Result<Arc<dyn TranscriptStoreBackend>, TranscriptError> {
        match self.selected_index(session_id) {
            Some(index) => self
                .candidates()?
                .get(index)
                .cloned()
                .ok_or_else(|| unavailable(session_id)),
            None => self
                .new_session_backend(session_id)
                .map(|(backend, _)| backend),
        }
    }

    /// 在候选后端中查找已存在的会话转录，返回首个命中的后端及其下标。
    async fn find_existing(
        &self,
        session_id: &SessionId,
        candidates: &[Arc<dyn TranscriptStoreBackend>],
    ) -> Result<Option<(usize, Arc<dyn TranscriptStoreBackend>)>, TranscriptError> {
        for (index, backend) in candidates.iter().enumerate() {
            let params = ReadParams {
                limit: Some(1),
                ..ReadParams::default()
            };
            match backend
                .read_events(&TranscriptTarget::Session(session_id.clone()), &params)
                .await
            {
                Ok(records) if !records.is_empty() => {
                    return Ok(Some((index, Arc::clone(backend))));
                }
                Ok(_) | Err(TranscriptError::BackendUnavailable { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    /// 每个会话级接口共用的前置检查：主后端持有该会话就直接路由；否则由第一个能承接的兼容插槽
    /// 翻译生成 v2 会话，再从主后端重新定位并按正常会话路由；主后端与插槽都没有时返回
    /// `BackendUnavailable`。
    ///
    /// 没有注册兼容插槽时不可能发生导入，沿用直接路由，不为检查而探测磁盘。有插槽时先按已有
    /// 转录的实际归属恢复路由，再尝试翻译，主后端已有的会话不会被重复翻译。
    async fn backend_for(
        &self,
        session_id: &SessionId,
    ) -> Result<Arc<dyn TranscriptStoreBackend>, TranscriptError> {
        let candidates = self.candidates()?;
        if let Some(index) = self.selected_index(session_id) {
            return candidates
                .get(index)
                .cloned()
                .ok_or_else(|| unavailable(session_id));
        }
        if self.compat_slots()?.is_empty() {
            return self.fallback_backend(session_id, &candidates).await;
        }
        if let Some((index, backend)) = self.find_existing(session_id, &candidates).await? {
            self.remember_selection(session_id, index);
            return Ok(backend);
        }
        if let Some(backend) = self.import_from_compat(session_id, &candidates).await? {
            return Ok(backend);
        }
        Err(unavailable(session_id))
    }

    /// 没有兼容插槽时的路由：唯一候选后端直接承接（会话是否存在由它自己答复），多个后端按已有
    /// 转录的实际归属恢复路由。
    async fn fallback_backend(
        &self,
        session_id: &SessionId,
        candidates: &[Arc<dyn TranscriptStoreBackend>],
    ) -> Result<Arc<dyn TranscriptStoreBackend>, TranscriptError> {
        if let [only] = candidates {
            return Ok(Arc::clone(only));
        }
        let (index, backend) = self
            .find_existing(session_id, candidates)
            .await?
            .ok_or_else(|| unavailable(session_id))?;
        self.remember_selection(session_id, index);
        Ok(backend)
    }

    /// 主后端里已持有该会话转录的后端，不触发导入；主后端没有时返回 `Ok(None)`。
    ///
    /// 没有兼容插槽时沿用 [`Self::fallback_backend`] 的路由（唯一候选后端直接承接）；有插槽时
    /// 只认选型表登记和主后端上已有的转录。
    async fn existing_backend(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<Arc<dyn TranscriptStoreBackend>>, TranscriptError> {
        let candidates = self.candidates()?;
        if let Some(index) = self.selected_index(session_id) {
            return candidates
                .get(index)
                .cloned()
                .map(Some)
                .ok_or_else(|| unavailable(session_id));
        }
        if self.compat_slots()?.is_empty() {
            return self
                .fallback_backend(session_id, &candidates)
                .await
                .map(Some);
        }
        Ok(self
            .find_existing(session_id, &candidates)
            .await?
            .map(|(_, backend)| backend))
    }

    /// 主后端是否确实持有该会话的转录（选型表已登记，或主后端上已有转录）；不触发插槽导入。
    async fn held_by_backend(
        &self,
        session_id: &SessionId,
        candidates: &[Arc<dyn TranscriptStoreBackend>],
    ) -> Result<bool, TranscriptError> {
        if self.selected_index(session_id).is_some() {
            return Ok(true);
        }
        Ok(self.find_existing(session_id, candidates).await?.is_some())
    }

    /// 会话是否持有转录：待落盘的会话已经创建；主后端持有的会话直接存在；主后端都没有时由
    /// 第一个能承接的兼容插槽翻译并导入，导入完成即存在。
    async fn exists(&self, session_id: &SessionId) -> Result<bool, TranscriptError> {
        if self.pending.is_pending(session_id) {
            return Ok(true);
        }
        let candidates = self.candidates()?;
        if self.held_by_backend(session_id, &candidates).await? {
            return Ok(true);
        }
        self.import_from_compat(session_id, &candidates)
            .await
            .map(|backend| backend.is_some())
    }
}

impl TranscriptApi for Transcript {
    fn register_store(&self, backend: Box<dyn TranscriptStoreBackend>) -> Result<(), StoreError> {
        let kind = backend.kind().to_owned();
        report_conflict(
            &kind,
            compat::register(&self.candidates, Arc::from(backend)),
            "transcript_backend_already_registered",
        )
    }

    fn unregister_store(&self, backend_kind: &str) -> Result<(), StoreError> {
        let Some(index) = compat::unregister(&self.candidates, backend_kind)? else {
            return Ok(());
        };
        // 指向被撤销后端的选型一并移除，其余下标前移。
        let mut selections = self.selections.lock().map_err(|_| registry_violation())?;
        selections.retain(|_, selected| *selected != index);
        for selected in selections.values_mut() {
            if *selected > index {
                *selected -= 1;
            }
        }
        Ok(())
    }

    fn register_compat_store(
        &self,
        backend: Box<dyn TranscriptCompatibleBackend>,
    ) -> Result<(), StoreError> {
        let kind = backend.kind().to_owned();
        report_conflict(
            &kind,
            compat::register(&self.compat, Arc::from(backend)),
            "transcript_compat_store_already_registered",
        )
    }

    fn unregister_compat_store(&self, backend_kind: &str) -> Result<(), StoreError> {
        compat::unregister(&self.compat, backend_kind).map(|_| ())
    }

    fn create_transcripts<'a>(
        &'a self,
        session_id: &'a SessionId,
        working_directory: &'a Path,
        parent_session_id: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(async move {
            // 同一会话的首次初始化串行化：等待者拿到锁后复用已完成的选型。
            let init_lock = self.init_lock(session_id)?;
            let _initializing = init_lock.lock().await;
            self.create_selected(session_id, working_directory, parent_session_id)
                .await
        })
    }

    fn append_entry<'a>(
        &'a self,
        session_id: &'a SessionId,
        entry: EntryInput,
        expected_revision: Option<Revision>,
        operation_id: Option<OperationId>,
    ) -> BoxFuture<'a, Result<AppendReceipt, TranscriptError>> {
        Box::pin(async move {
            // 链字段补全与修订仲裁归后端；本层把调用方条目转成条目 JSON 并补会话归属后透传。
            let user_message = is_user_message_entry(&entry);
            let value = with_entry_envelope(session_id, entry_value(entry));
            if self.pending.is_pending(session_id) {
                let init_lock = self.init_lock(session_id)?;
                let _initializing = init_lock.lock().await;
                if self.pending.is_pending(session_id) {
                    if user_message {
                        return self
                            .persist_pending_and_append(
                                session_id,
                                value,
                                expected_revision,
                                operation_id,
                            )
                            .await;
                    }
                    if let Some(result) = self.pending.buffer_entry(
                        session_id,
                        &value,
                        expected_revision,
                        &operation_id,
                    ) {
                        return result;
                    }
                }
            }
            self.backend_for(session_id)
                .await?
                .append_entry(session_id, value, expected_revision, operation_id)
                .await
        })
    }

    fn read_events<'a>(
        &'a self,
        target: &'a TranscriptTarget,
        params: &'a ReadParams,
    ) -> BoxFuture<'a, Result<Vec<EntryRecord>, TranscriptError>> {
        Box::pin(async move {
            let session_id = match target {
                TranscriptTarget::Session(session_id) => session_id,
                TranscriptTarget::SubSession { session_id, .. } => session_id,
                TranscriptTarget::Agent { session_id, .. } => session_id,
            };
            // 待落盘的主转录读取内存视图：init 与缓存条目按修订序返回。
            if matches!(target, TranscriptTarget::Session(_))
                && let Some(pending) = self.pending.get(session_id)
            {
                return Ok(pending_records(session_id, &pending, params));
            }
            // 读不到历史与确实没有历史必须可区分：路由失败直接报错，不以空列表掩盖。
            self.backend_for(session_id)
                .await?
                .read_events(target, params)
                .await
        })
    }

    /// 流式读取（语义见 trait 文档）：路由规则与 [`Self::read_events`] 一致；拿到后端后把共享句柄交给
    /// 它的流式实现，让后端在自己的读路径上逐段产出。
    ///
    /// 待落盘的主转录按空流回答；路由失败以一个 `Err` 项结束，不以空流掩盖「读不到历史」。
    fn read_events_stream<'a>(
        &'a self,
        target: &'a TranscriptTarget,
        params: ReadStreamParams,
        chunk: ReadChunk,
    ) -> BoxEntryStream<'a> {
        Box::pin(
            futures_util::stream::once(async move {
                let session_id = match target {
                    TranscriptTarget::Session(session_id) => session_id,
                    TranscriptTarget::SubSession { session_id, .. } => session_id,
                    TranscriptTarget::Agent { session_id, .. } => session_id,
                };
                if matches!(target, TranscriptTarget::Session(_))
                    && let Some(pending) = self.pending.get(session_id)
                {
                    let read_params = ReadParams {
                        select: params.select.clone(),
                        key_values: params.key_values.clone(),
                        range: params.range.clone(),
                        limit: params.limit,
                        direction: params.direction,
                        opts: ReadOptions {
                            skip_file_history_snapshots: params.skip_file_history_snapshots,
                            ..ReadOptions::default()
                        },
                    };
                    let records = pending_records(session_id, &pending, &read_params);
                    return chunked_entries_stream(records, params.direction, chunk);
                }
                match self.backend_for(session_id).await {
                    Ok(backend) => backend.read_events_stream(target, params, chunk),
                    Err(error) => error_entry_stream(error),
                }
            })
            .flatten(),
        )
    }

    fn flush<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(async move {
            // 待落盘的会话在磁盘上没有转录：没有需要排空的内容，也不因此把文件建出来。
            if self.pending.is_pending(session_id) {
                return Ok(());
            }
            self.backend_for(session_id).await?.flush(session_id).await
        })
    }

    fn relocate_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        to_working_directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(async move {
            // 待落盘的会话没有文件可搬：只换登记里的落点目录，第一次落盘直接落在新目录。
            if self.pending.relocate(session_id, to_working_directory) {
                return Ok(());
            }
            // 迁移归后端：本层只按会话选型把请求路由到该会话唯一的后端。
            self.backend_for(session_id)
                .await?
                .relocate_transcript(session_id, to_working_directory)
                .await
        })
    }

    fn delete_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        await_deletion: bool,
    ) -> BoxFuture<'a, Result<DeleteReport, TranscriptError>> {
        Box::pin(async move {
            let was_pending = self.pending.forget(session_id);
            let existing = match self.existing_backend(session_id).await {
                Ok(existing) => existing,
                Err(TranscriptError::BackendUnavailable { .. }) => None,
                Err(error) => return Err(error),
            };
            // 删除不触发导入。插槽仍持有该会话时先让它清掉旧数据：清不掉就报错，主后端上的
            // 转录保持原样，不留任何「已删除」记录。
            let only_legacy = self.held_by_compat_slot(session_id).await?;
            if only_legacy {
                self.delete_legacy_from_compat(session_id).await?;
            }
            let report = match existing {
                Some(backend) => {
                    let report = backend
                        .delete_transcript(session_id, await_deletion)
                        .await?;
                    self.forget_selection(session_id);
                    report
                }
                // 从未落盘的会话和只剩插槽旧数据的会话都没有可删的主后端转录：按「没有删除任何
                // 文件」答复。
                None if was_pending || only_legacy => nothing_deleted(session_id, await_deletion),
                None => return Err(unavailable(session_id)),
            };
            Ok(report)
        })
    }

    fn list_transcripts<'a>(
        &'a self,
        params: &'a ListSessionsParams,
    ) -> BoxFuture<'a, Result<Vec<TranscriptSummary>, TranscriptError>> {
        Box::pin(async move { self.list_transcripts_inner(params).await })
    }

    fn list_sub_transcripts<'a>(
        &'a self,
        params: &'a ListSessionsParams,
        parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<SubSessionSummary>, TranscriptError>> {
        Box::pin(async move {
            self.list_sub_transcripts_inner(params, parent_session_id)
                .await
        })
    }

    /// 按源会话选型路由到对应后端；后端不支持派生时透传 `BackendUnavailable`。
    fn fork_transcript(
        &self,
        request: TranscriptForkRequest,
    ) -> BoxFuture<'_, Result<TranscriptForkReport, TranscriptError>> {
        Box::pin(async move {
            let backend = self.backend_for(&request.source_session_id).await?;
            backend.fork_transcript(request).await
        })
    }

    /// 汇总全部候选后端的会话 ID（含子代理形态）与兼容插槽持有的会话，按字母序去重。
    fn list_session_ids(&self) -> BoxFuture<'_, Result<Vec<SessionId>, TranscriptError>> {
        Box::pin(async move {
            let mut ids = Vec::new();
            for backend in self.candidates()? {
                // 子代理形态只存在于支持枚举的后端；不支持的后端按「没有额外会话」处理。
                if let Ok(mut listed) = backend.list_session_ids().await {
                    ids.append(&mut listed);
                }
            }
            self.merge_compat_session_ids(&mut ids).await?;
            ids.sort();
            ids.dedup();
            Ok(ids)
        })
    }

    /// 会话主转录文件的绝对路径（语义见 trait 文档）。先做存在性检查（兼容插槽会话先翻译导入），
    /// 再按主后端定位。
    ///
    /// 待落盘的会话还没有文件：按登记的落点（工作目录、父会话）让后端推导将要落盘的路径，后端取
    /// 选型表已登记的，否则取首个候选后端，与物化待落盘 init 时的落点一致。已落盘会话按主后端
    /// 定位；会话不存在或主后端无法定位时按 `None` 回答。
    fn get_transcript_path<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<PathBuf>, TranscriptError>> {
        Box::pin(async move {
            if let Some(pending) = self.pending.get(session_id) {
                let working_directory = pending.working_directory().to_path_buf();
                let parent_session_id = pending.parent_session_id().cloned();
                let backend = self.pending_backend(session_id)?;
                return backend
                    .transcript_path(
                        session_id,
                        Some(&working_directory),
                        parent_session_id.as_ref(),
                    )
                    .await
                    .map(absolute);
            }
            // 会话级操作先做存在性检查：兼容插槽会话在这里完成翻译导入，再按主后端定位。
            if !self.exists(session_id).await? {
                return Ok(None);
            }
            match self.existing_backend(session_id).await {
                Ok(Some(backend)) => backend
                    .transcript_path(session_id, None, None)
                    .await
                    .map(absolute),
                Ok(None) | Err(TranscriptError::BackendUnavailable { .. }) => Ok(None),
                Err(error) => Err(error),
            }
        })
    }

    /// 会话是否持有转录（语义见 trait 文档）：待落盘或主后端持有的会话存在；只在插槽里的会话
    /// 先翻译生成并从主后端重新定位，定位到即存在；其余回答不存在。
    fn session_exists<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<bool, TranscriptError>> {
        Box::pin(async move { self.exists(session_id).await })
    }
}

/// 主后端上没有可删转录时的答复：没有删除任何文件。
fn nothing_deleted(session_id: &SessionId, await_deletion: bool) -> DeleteReport {
    DeleteReport {
        session_id: session_id.as_str().to_owned(),
        unflushed_count: 0,
        file_removed: Some(false),
        awaited: await_deletion,
    }
}

/// 契约承诺绝对路径：后端给出相对路径时按当前目录补全，补全不了时原样返回。
fn absolute(path: Option<PathBuf>) -> Option<PathBuf> {
    path.map(|path| {
        if path.is_absolute() {
            return path;
        }
        std::path::absolute(&path).unwrap_or(path)
    })
}

fn unavailable(session_id: &SessionId) -> TranscriptError {
    TranscriptError::BackendUnavailable {
        session_id: session_id.as_str().to_string(),
    }
}

fn registry_poisoned(session_id: &str) -> TranscriptError {
    TranscriptError::BackendError {
        session_id: session_id.to_string(),
        reason: REGISTRY_POISONED.to_string(),
    }
}

fn registry_violation() -> StoreError {
    StoreError::ContractViolation {
        reason: REGISTRY_POISONED.to_owned(),
    }
}

fn is_user_message_entry(entry: &EntryInput) -> bool {
    matches!(
        entry,
        EntryInput::TranscriptMessage(message)
            if matches!(message.as_ref(), TranscriptMessageInput::User(_))
    )
}

fn pending_records(
    session_id: &SessionId,
    pending: &PendingInit,
    params: &ReadParams,
) -> Vec<EntryRecord> {
    let mut records = Vec::new();
    records.push(EntryRecord {
        revision: 0,
        entry: with_entry_envelope(session_id, entry_value(pending.entry_clone())),
        operation_id: None,
        created_at: 0,
    });
    records.extend(pending.buffered().iter().map(|entry| EntryRecord {
        revision: entry.receipt().revision,
        entry: entry.value().clone(),
        operation_id: entry.operation_id().cloned(),
        created_at: 0,
    }));
    if let Some(select) = &params.select {
        records.retain(|record| {
            pending_entry_type(&record.entry).is_some_and(|kind| select.contains(&kind))
        });
    }
    if let Some(filter) = &params.key_values {
        records.retain(|record| {
            filter
                .key_values
                .iter()
                .all(|(key, value)| record.entry.get(key) == Some(value))
        });
    }
    if params.opts.skip_file_history_snapshots {
        records.retain(|record| {
            pending_entry_type(&record.entry) != Some(EntryType::FileHistorySnapshot)
        });
    }
    records.retain(|record| {
        record.revision >= params.range.from
            && params.range.to.is_none_or(|to| record.revision <= to)
    });
    if let Some(limit) = params.limit.or(params.range.limit) {
        let limit = limit as usize;
        if records.len() > limit {
            match params.direction {
                ReadDirection::Forward => records.truncate(limit),
                ReadDirection::Backward => {
                    records.drain(..records.len() - limit);
                }
            }
        }
    }
    records
}

fn pending_entry_type(value: &EntryValue) -> Option<EntryType> {
    let disk_type = value.get("type")?.as_str()?;
    let subtype = value.get("subtype").and_then(Value::as_str);
    EntryType::from_disk(disk_type, subtype)
}

/// 从锁表取该会话的串行锁，首次使用时创建。
fn session_lock(
    locks: &Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>,
    session_id: &SessionId,
) -> Result<Arc<tokio::sync::Mutex<()>>, TranscriptError> {
    Ok(locks
        .lock()
        .map_err(|_| registry_poisoned(session_id.as_str()))?
        .entry(session_id.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone())
}

/// 登记结果原样返回；同类冲突记一条告警，说明被拒绝的是哪一类后端或插槽。
fn report_conflict(
    kind: &str,
    result: Result<bool, StoreError>,
    conflict_event: &'static str,
) -> Result<(), StoreError> {
    if matches!(&result, Err(StoreError::AlreadyRegistered { .. })) {
        agent_telemetry::event!(Warn, "transcript_backend_registration_conflict");
        tracing::warn!(target: LOG_TARGET, backend_kind = %kind, "{conflict_event}");
    }
    result.map(|_| ())
}

/// 把调用方条目转换为条目 JSON，即写入后端前的最后一步。磁盘 `type`/`subtype` 判别规则见
/// 文档 3.1.6.5；链字段（uuid/parent）由后端在追加时补齐。测试夹具用它构造与磁盘一致的条目。
pub fn entry_value(input: EntryInput) -> EntryValue {
    match input {
        EntryInput::Summary(message) => tagged_kind(EntryType::Summary, &message),
        EntryInput::CustomTitle(message) => tagged_kind(EntryType::CustomTitle, &message),
        EntryInput::AiTitle(message) => tagged_kind(EntryType::AiTitle, &message),
        EntryInput::LastPrompt(message) => tagged_kind(EntryType::LastPrompt, &message),
        EntryInput::FirstPrompt(message) => tagged_kind(EntryType::FirstPrompt, &message),
        EntryInput::TaskSummary(message) => tagged_kind(EntryType::TaskSummary, &message),
        EntryInput::Tag(message) => tagged_kind(EntryType::Tag, &message),
        EntryInput::AgentName(message) => tagged_kind(EntryType::AgentName, &message),
        EntryInput::AgentColor(message) => tagged_kind(EntryType::AgentColor, &message),
        EntryInput::AgentSetting(message) => tagged_kind(EntryType::AgentSetting, &message),
        EntryInput::PrLink(message) => tagged_kind(EntryType::PrLink, &message),
        EntryInput::FileHistorySnapshot(message) => {
            tagged_kind(EntryType::FileHistorySnapshot, &message)
        }
        EntryInput::AttributionSnapshot(message) => {
            tagged_kind(EntryType::AttributionSnapshot, &message)
        }
        EntryInput::QueueOperation(message) => tagged_kind(EntryType::QueueOperation, &message),
        EntryInput::InferenceMetrics(message) => tagged_kind(EntryType::InferenceMetrics, &message),
        EntryInput::Mode(message) => tagged_kind(EntryType::Mode, &message),
        EntryInput::WorktreeState(message) => tagged_kind(EntryType::WorktreeState, &message),
        EntryInput::ContentReplacement(message) => {
            tagged_kind(EntryType::ContentReplacement, &message)
        }
        EntryInput::ThreadGoal(message) => tagged_kind(EntryType::ThreadGoal, &message),
        EntryInput::PendingGoalReplacement(message) => {
            tagged_kind(EntryType::PendingGoalReplacement, &message)
        }
        EntryInput::MetadataChanged(message) => metadata_change_value(&message),
        EntryInput::SessionMetadata(message) => tagged_kind(EntryType::SessionMetadata, &message),
        EntryInput::SessionTokensAccumulated(message) => {
            tagged_kind(EntryType::SessionTokensAccumulated, &message)
        }
        EntryInput::LegacyProgress(message) => tagged_kind(EntryType::LegacyProgress, &message),
        // 消息条目的落盘形态由契约类型的 serde 给出，这一层只做序列化。
        EntryInput::TranscriptMessage(message) => {
            serde_json::to_value(&*message).unwrap_or(EntryValue::Null)
        }
        // system 二级判别成员：type=system + subtype。
        EntryInput::RevertBoundary(input) => tagged_kind(EntryType::RevertBoundary, &input),
        EntryInput::CompactBoundary(input) => tagged_kind(EntryType::CompactBoundary, &input),
        EntryInput::SessionInit(input) => tagged_kind(EntryType::SessionInit, &input),
    }
}

/// 给条目补上顶层 `sessionId` 与写入端 `version`：每条条目都能自报会话归属与写入端版本。
///
/// 已有同名键时不覆盖（消息条目的 `version` 来自链信息，取值相同）；非对象条目原样返回。
pub fn with_entry_envelope(session_id: &SessionId, mut value: EntryValue) -> EntryValue {
    let Value::Object(fields) = &mut value else {
        return value;
    };
    insert_text(fields, "sessionId", session_id.as_str());
    insert_text(fields, "version", APP_VERSION);
    value
}

/// 顶层键缺失时写入字符串值；空串按缺失处理。
fn insert_text(fields: &mut Map<String, Value>, key: &str, value: &str) {
    let missing = fields
        .get(key)
        .and_then(Value::as_str)
        .is_none_or(str::is_empty);
    if missing {
        fields.insert(key.to_owned(), Value::String(value.to_owned()));
    }
}

fn tagged<T: serde::Serialize>(kind: &str, payload: &T) -> EntryValue {
    let mut value = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
    if let serde_json::Value::Object(map) = &mut value {
        map.insert(
            "type".to_string(),
            serde_json::Value::String(kind.to_string()),
        );
    }
    value
}

fn tagged_kind<T: serde::Serialize>(kind: EntryType, payload: &T) -> EntryValue {
    let (disk_type, subtype) = kind
        .disk_tag()
        .expect("messages use their role as the disk type");
    let mut value = tagged(disk_type, payload);
    if let (Some(subtype), serde_json::Value::Object(map)) = (subtype, &mut value) {
        map.insert(
            "subtype".to_string(),
            serde_json::Value::String(subtype.to_string()),
        );
    }
    value
}

/// 元数据事实的磁盘形态：`type=attachment`、`subtype=metadata-change/{name}`、默认 `isMute=true`；
/// 其余字段保持 `MetadataChangedEntry` 的原有形状。
fn metadata_change_value(message: &MetadataChangedEntry) -> EntryValue {
    let mut value = serde_json::to_value(message).unwrap_or(EntryValue::Null);
    if let Value::Object(fields) = &mut value {
        fields.insert("type".to_owned(), Value::String("attachment".to_owned()));
        fields.insert(
            "subtype".to_owned(),
            Value::String(metadata_change_subtype(&message.name)),
        );
        fields.insert("isMute".to_owned(), Value::Bool(true));
    }
    value
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript/forget.rs"]
mod tests;
