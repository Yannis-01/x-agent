mod compat;

use context_management_contracts::BoxFuture;
use context_management_contracts::transcript::EntryTypeExt;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, DeleteReport, EntryInput, EntryRecord, EntryType, EntryValue, OperationId,
    ReadParams, Revision, StoreError, SubSessionSummary, TranscriptApi,
    TranscriptCompatibleBackend, TranscriptError, TranscriptForkReport, TranscriptForkRequest,
    TranscriptStoreBackend, TranscriptSummary, TranscriptTarget,
};
use core_contracts::SessionId;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use super::pending::PendingInits;
use crate::codeagent::session::ids::APP_VERSION;

const LOG_TARGET: &str = "codeagent_transcript";
const REGISTRY_POISONED: &str = "transcript backend registry poisoned";

/// 一次登记的三个日志事件：新增、同指纹幂等重注册、同类冲突。
type RegistrationEvents = (&'static str, &'static str, &'static str);
const REGISTRATION_EVENTS: RegistrationEvents = (
    "transcript_backend_registered",
    "transcript_backend_re_registered_with_an_identical_config",
    "transcript_backend_already_registered",
);
const COMPAT_REGISTRATION_EVENTS: RegistrationEvents = (
    "transcript_compat_store_registered",
    "transcript_compat_store_re_registered_with_an_identical_config",
    "transcript_compat_store_already_registered",
);

/// 转录端口：维护进程级候选后端集合与会话级选型表。
///
/// `register_store` 对同类后端去重（按 `kind()`），先注册者生效；唯一的例外是配置指纹相等的幂等
/// 重注册（R35）：两边指纹都是 `Some` 且相等时返回 `Ok(())`，先注册的实例保留——框架因提供方重启
/// 再次 `apply` 后端插件时不会误报冲突，而带着不同配置的重复注册仍以 `AlreadyRegistered` 拒绝。
/// 兼容插槽（`register_compat_store`）不承接写入，只负责转换：每个会话级接口执行前都先看主后端
/// 是否持有该会话，没有就由第一个能承接的插槽翻译并导入主后端（只新增主后端的转录文件，不改动
/// 插槽里的旧数据），再继续主后端流程，见 `compat` 模块。列表另以插槽补充主后端没有的会话。
/// `create_transcripts` 为会话选型，仅在所选后端初始化成功后登记；其余接口按会话路由到已选后端。
/// 没有注册兼容插槽时不做这项检查：会话尚未登记选型时，若只有一个候选后端则回退到它。
///
/// `create_session` 不建文件：init 条目先登记在 [`PendingInits`] 里，`append_entry` 在写入前把
/// 它物化（建转录 + 先写 init），因此 init 恒为转录首条记录。待落盘会话上的 `flush` /
/// `relocate_transcript` / `delete_transcript` / `read_events` 按「磁盘上没有转录」的语义答复，
/// 不会因为查询或收尾就把文件建出来。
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
    /// 导入未完成的会话：主后端上只有半成品，不能当成已有转录。
    incomplete_imports: Arc<Mutex<HashSet<SessionId>>>,
    /// 已删除但插槽里仍有旧数据的会话：列表不再补充，也不再导入。
    dismissed: Arc<Mutex<HashSet<SessionId>>>,
    /// 待落盘的会话初始化登记表；与 `Session` 插件、记账元数据插件共享同一份状态。
    pending: PendingInits,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    /// 待落盘初始化登记表：装配层把它发布成 Cordis 服务，测试用它构造共享同一份状态的会话服务。
    pub fn pending_inits(&self) -> PendingInits {
        self.pending.clone()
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

    /// 把待落盘的 init 条目物化：建转录并先写 init，再交给本次写入。
    ///
    /// 失败时保留登记、原样返回错误，下一次写入重试；成功才丢弃登记。并发写入由会话初始化锁串行，
    /// 后到的写入看到登记已消失就只写自己那一条，init 因此只落一次且总在最前。
    async fn materialize(&self, session_id: &SessionId) -> Result<(), TranscriptError> {
        if !self.pending.is_pending(session_id) {
            return Ok(());
        }
        let init_lock = self.init_lock(session_id)?;
        let _initializing = init_lock.lock().await;
        let Some(pending) = self.pending.get(session_id) else {
            return Ok(());
        };
        let working_directory = pending.working_directory().to_path_buf();
        let parent_session_id = pending.parent_session_id().cloned();
        self.create_selected(session_id, &working_directory, parent_session_id)
            .await?;
        self.backend_for(session_id)
            .await?
            .append_entry(
                session_id,
                with_entry_envelope(session_id, entry_value(pending.entry())),
                None,
                None,
            )
            .await?;
        self.pending.forget(session_id);
        Ok(())
    }

    /// `create_transcripts` 的选型：会话已有转录（含刚经兼容插槽导入的）就落在持有它的主后端，
    /// 否则按新会话规则取首个候选后端。
    async fn select_candidate(
        &self,
        session_id: &SessionId,
    ) -> Result<(Arc<dyn TranscriptStoreBackend>, usize), TranscriptError> {
        let candidates = self.candidates()?;
        match self.backend_for(session_id).await {
            Ok(backend) => {
                let index = self.selected_index(session_id).unwrap_or(0);
                Ok((backend, index))
            }
            Err(TranscriptError::BackendUnavailable { .. }) => candidates
                .first()
                .cloned()
                .map(|backend| (backend, 0))
                .ok_or_else(|| unavailable(session_id)),
            Err(error) => Err(error),
        }
    }

    /// 在多个候选后端中查找已存在的会话转录，返回首个命中的后端及其下标；
    /// 导入未完成的会话在主后端上只有半成品，不算已存在。
    async fn find_existing(
        &self,
        session_id: &SessionId,
        candidates: &[Arc<dyn TranscriptStoreBackend>],
    ) -> Result<Option<(usize, Arc<dyn TranscriptStoreBackend>)>, TranscriptError> {
        if self.import_incomplete(session_id) {
            return Ok(None);
        }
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
    /// 翻译并导入主后端，再路由到主后端；主后端与插槽都没有时返回 `BackendUnavailable`。
    ///
    /// 没有注册兼容插槽时不可能发生导入，沿用直接路由，不为检查而探测磁盘。有插槽时先按已有
    /// 转录的实际归属恢复路由，再尝试导入，主后端已有的会话不会被重复翻译。
    /// 导入未完成的会话，以及已删除只剩插槽旧数据的会话，都不路由。
    async fn backend_for(
        &self,
        session_id: &SessionId,
    ) -> Result<Arc<dyn TranscriptStoreBackend>, TranscriptError> {
        let candidates = self.candidates()?;
        if self.is_dismissed(session_id) {
            return Err(unavailable(session_id));
        }
        if let Some(index) = self.selected_index(session_id) {
            return candidates
                .get(index)
                .cloned()
                .ok_or_else(|| unavailable(session_id));
        }
        if self.compat_slots()?.is_empty() {
            // 插槽已全部撤销时没有可续传的来源：导入未完成的半成品不可路由。
            if self.import_incomplete(session_id) {
                return Err(unavailable(session_id));
            }
            return self.fallback_backend(session_id, &candidates).await;
        }
        // 导入未完成的会话不算已有转录，会走到下面的导入步骤从断点续传。
        if let Some((index, backend)) = self.find_existing(session_id, &candidates).await? {
            self.remember_selection(session_id, index);
            return Ok(backend);
        }
        if self.import_from_compat(session_id, &candidates).await? {
            return candidates
                .first()
                .cloned()
                .ok_or_else(|| unavailable(session_id));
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

    /// 主后端上持有该会话的后端，不触发导入；主后端没有时返回 `None`。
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
}

impl TranscriptApi for Transcript {
    fn register_store(&self, backend: Box<dyn TranscriptStoreBackend>) -> Result<(), StoreError> {
        let kind = backend.kind().to_string();
        report_registration(
            &kind,
            compat::register(&self.candidates, Arc::from(backend)),
            REGISTRATION_EVENTS,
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
        let kind = backend.kind().to_string();
        report_registration(
            &kind,
            compat::register(&self.compat, Arc::from(backend)),
            COMPAT_REGISTRATION_EVENTS,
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
            // 会话第一次真实写入时先把登记的 init 落盘，init 因此恒为首条记录。
            self.materialize(session_id).await?;
            // 链字段补全与修订仲裁归后端；本层把调用方条目转成条目 JSON 并补会话归属后透传。
            let value = with_entry_envelope(session_id, entry_value(entry));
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
            // 待落盘的主转录还没有文件：按空转录答复，不把「还没落盘」说成路由缺失。
            if matches!(target, TranscriptTarget::Session(_)) && self.pending.is_pending(session_id)
            {
                if params.opts.confirmed.is_some() {
                    return Err(TranscriptError::BackendUnavailable {
                        session_id: session_id.as_str().to_owned(),
                    });
                }
                return Ok(Vec::new());
            }
            // 读不到历史与确实没有历史必须可区分：路由失败直接报错，不以空列表掩盖。
            let backend = self.backend_for(session_id).await?;
            if params.opts.confirmed.is_some() && !backend.supports_confirmed_reads() {
                return Err(TranscriptError::BackendUnavailable {
                    session_id: session_id.as_str().to_owned(),
                });
            }
            backend.read_events(target, params).await
        })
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
            // 删除即放弃未完成的导入：主后端上的半成品随后按实际内容删除。
            self.abandon_import(session_id);
            let existing = match self.existing_backend(session_id).await {
                Ok(existing) => existing,
                Err(TranscriptError::BackendUnavailable { .. }) => None,
                Err(error) => return Err(error),
            };
            // 删除不触发导入：插槽里的旧数据永远不删，只把会话记为「已删除」，之后列表不再补充它，
            // 也不会再被导入。
            let slot_holds = self.held_by_compat_slot(session_id).await?;
            let report = match existing {
                Some(backend) => {
                    backend
                        .delete_transcript(session_id, await_deletion)
                        .await?
                }
                // 从未落盘的会话和只剩插槽旧数据的会话都没有可删的转录：按「没有删除任何文件」答复。
                None if was_pending || slot_holds => nothing_deleted(session_id, await_deletion),
                None => return Err(unavailable(session_id)),
            };
            if slot_holds {
                self.dismiss(session_id)?;
            }
            Ok(report)
        })
    }

    fn list_transcripts(
        &self,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<TranscriptSummary>, TranscriptError>> {
        Box::pin(async move {
            let candidates = self.candidates()?;
            // 每个会话只落在一个后端，列表取全部候选后端的并集，再补上兼容插槽里主后端没有的会话。
            let mut summaries = Vec::new();
            for backend in candidates {
                // 任一后端扫描失败即报告失败，不以部分结果冒充完整列表。
                summaries.extend(backend.list_transcripts(limit).await?);
            }
            self.merge_compat_listings(&mut summaries, limit).await?;
            // 跨后端按全局更新时间倒序合并；各后端已按 limit 截取，不会漏掉全局前 limit 条。
            summaries.sort_by(|left, right| {
                right
                    .updated_at
                    .cmp(&left.updated_at)
                    .then_with(|| left.session_id.cmp(&right.session_id))
            });
            if let Some(limit) = limit {
                summaries.truncate(limit as usize);
            }
            Ok(summaries)
        })
    }

    fn list_sub_transcripts(
        &self,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<SubSessionSummary>, TranscriptError>> {
        Box::pin(async move {
            let candidates = self.candidates()?;
            // 与主转录扫描同一套口径：任一后端失败即整体失败，跨后端按更新时间倒序合并。
            let mut listed = Vec::new();
            for backend in candidates {
                listed.extend(backend.list_sub_transcripts(limit).await?);
            }
            listed.sort_by(|left, right| {
                right
                    .summary
                    .updated_at
                    .cmp(&left.summary.updated_at)
                    .then_with(|| left.summary.session_id.cmp(&right.summary.session_id))
            });
            if let Some(limit) = limit {
                listed.truncate(limit as usize);
            }
            Ok(listed)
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

/// 把一次登记结果记进日志并原样返回。
fn report_registration(
    kind: &str,
    result: Result<bool, StoreError>,
    events: RegistrationEvents,
) -> Result<(), StoreError> {
    let (added, re_registered, conflict) = events;
    match result {
        Ok(true) => {
            tracing::info!(target: LOG_TARGET, backend_kind = %kind, "{added}");
            Ok(())
        }
        Ok(false) => {
            tracing::info!(target: LOG_TARGET, backend_kind = %kind, "{re_registered}");
            Ok(())
        }
        Err(error @ StoreError::AlreadyRegistered { .. }) => {
            tracing::warn!(target: LOG_TARGET, backend_kind = %kind, "{conflict}");
            Err(error)
        }
        Err(error) => Err(error),
    }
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
        EntryInput::MetadataChanged(message) => tagged_kind(EntryType::MetadataChanged, &message),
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
