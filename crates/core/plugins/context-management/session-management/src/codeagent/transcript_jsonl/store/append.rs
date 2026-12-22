//! 单条转录追加：目标准备、无 await 的占号入队、锁外回执收口。
//!
//! "解析写入目标 → 占号入队"这一段在会话级迁移锁的读锁内完成（见 [`super::relocate`] 模块文档），
//! 与转录迁移的写锁互斥：迁移搬走文件后，本路径不会再按迁移前解析出的旧路径重建文件。

use std::path::Path;
use std::sync::Mutex;

use context_management_contracts::transcript::transcript::{
    AppendReceipt, EntryValue, OperationId, Revision, TranscriptError,
};
use core_contracts::SessionId;
use serde_json::Value;
use tokio::sync::oneshot;

use super::{
    ChainRuntime, JsonlStore, Target, delete_fenced, initialize, io_error, is_initialized,
};
use crate::codeagent::transcript_jsonl::format::{
    AGENT_ID, FORMAT, FORMAT_VERSION, INTERNAL_MESSAGE_COUNT, INTERNAL_REVISION, IS_SIDECHAIN,
    LEGACY_INTERNAL_REVISION, UUID, encode_line, entry_message_count, normalize_entry,
};
use crate::codeagent::transcript_jsonl::identity::{IdentityOutcome, assign_identity};
use crate::codeagent::transcript_jsonl::time;

/// 占号成功后，重复 uuid 可直接返回；新条目要等写队列回执。
enum Reservation {
    Duplicate(AppendReceipt),
    Queued(QueuedWrite),
}

struct QueuedWrite {
    receiver: oneshot::Receiver<Result<(), String>>,
    receipt: AppendReceipt,
    recorded_uuid: Option<String>,
    /// 这条条目声明了文件格式版本：写失败时由下一条重新声明。
    declared_format: bool,
    /// 这条条目贡献的消息数：写失败时从运行时累积值里扣回。
    message_count_delta: u64,
}

impl JsonlStore {
    pub(super) async fn append_entry_inner(
        &self,
        session_id: &SessionId,
        entry: EntryValue,
        expected_revision: Option<Revision>,
        operation_id: Option<OperationId>,
    ) -> Result<AppendReceipt, TranscriptError> {
        super::validate_session_id(session_id)?;
        if !self.cfg.persistence_enabled {
            return Err(super::unavailable(session_id));
        }
        if self.is_deleted(session_id) {
            return Err(delete_fenced(session_id));
        }
        // 同一 operation_id / 显式 uuid 的并发追加必须共享首个结果，不能各自查空后重复入队。
        let operation_lock = match operation_id.as_ref() {
            Some(operation_id) => Some(self.operation_lock(session_id, operation_id)?),
            None => None,
        };
        let _operation_guard = match operation_lock.as_ref() {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        if let Some(receipt) = operation_id
            .as_deref()
            .and_then(|operation_id| self.lookup_receipt(session_id, operation_id))
        {
            return Ok(receipt);
        }
        let explicit_uuid = entry
            .get(UUID)
            .and_then(Value::as_str)
            .filter(|uuid| !uuid.is_empty())
            .map(str::to_owned);
        let uuid_lock = explicit_uuid
            .as_ref()
            .map(|uuid| self.uuid_lock(uuid))
            .transpose()?;
        let _uuid_guard = match uuid_lock.as_ref() {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        // 迁移互斥：读锁覆盖"解析写入目标 → 占号入队"。迁移的写锁必须等这里入队完成后才能搬文件，
        // 因此不会出现"迁移前解析到旧路径、迁移后又按它重建旧文件"的分裂；迁移完成后本方法拿到的
        // 是新登记项，路径落在新项目目录。入队成功即释放：等写回执只依赖写引擎的单写者队列，
        // 不依赖本锁（也就不存在"迁移等读锁、追加等回执"的环）。
        let relocation = self.relocation_lock(session_id);
        let relocation_guard = relocation.read().await;
        let (target, agent_file_created) = self
            .prepare_append_target(session_id, &entry, explicit_uuid.is_some())
            .await?;
        let file = target.file();
        let runtime = target.runtime();
        let existing_duplicate = match explicit_uuid.as_deref() {
            Some(uuid) => {
                self.find_existing_uuid(session_id, runtime, file, uuid)
                    .await?
            }
            None => None,
        };
        let runtime = target.runtime();
        let reserved = self.reserve_append(
            session_id,
            runtime,
            file,
            entry,
            expected_revision,
            agent_file_created,
            existing_duplicate,
        )?;
        // 已入队（或判定为重复）：此后与迁移无关，锁外等回执。
        drop(relocation_guard);
        match reserved {
            Reservation::Duplicate(receipt) => Ok(receipt),
            Reservation::Queued(write) => {
                self.finish_append(session_id, runtime, file, operation_id, write)
                    .await
            }
        }
    }

    fn operation_lock(
        &self,
        session_id: &SessionId,
        operation_id: &OperationId,
    ) -> Result<std::sync::Arc<tokio::sync::Mutex<()>>, TranscriptError> {
        let mut locks = self
            .operation_locks
            .lock()
            .map_err(|_| TranscriptError::BackendError {
                session_id: session_id.as_str().to_owned(),
                reason: "operation lock table poisoned".to_owned(),
            })?;
        Ok(std::sync::Arc::clone(
            locks
                .entry((session_id.clone(), operation_id.clone()))
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(()))),
        ))
    }

    fn uuid_lock(
        &self,
        uuid: &str,
    ) -> Result<std::sync::Arc<tokio::sync::Mutex<()>>, TranscriptError> {
        let mut locks = self
            .uuid_locks
            .lock()
            .map_err(|_| TranscriptError::BackendError {
                session_id: String::new(),
                reason: "uuid lock table poisoned".to_owned(),
            })?;
        Ok(std::sync::Arc::clone(
            locks
                .entry(uuid.to_owned())
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(()))),
        ))
    }

    /// 子代理 ID 校验在定位与磁盘修复之前；首次访问时从文件重建链与修订。
    async fn prepare_append_target(
        &self,
        session_id: &SessionId,
        entry: &EntryValue,
        need_identity: bool,
    ) -> Result<(Target, bool), TranscriptError> {
        let agent_id = sidechain_agent_id(entry);
        if let Some(agent_id) = agent_id {
            super::validate_agent_id(agent_id)?;
        }
        let state = self.locate_session_for_write(session_id, true).await?;
        let target = match agent_id {
            Some(agent_id) => Target::Agent(state.agent(agent_id)),
            None => Target::Main(state),
        };
        let file = target.file().to_path_buf();
        let runtime = target.runtime();
        let mut agent_file_created = false;
        if !is_initialized(runtime) {
            if matches!(target, Target::Agent(_)) {
                agent_file_created = match super::ensure_transcript_file(file.clone()).await {
                    Ok(created) => created,
                    Err(_) if self.is_deleted(session_id) => return Err(delete_fenced(session_id)),
                    Err(error) => return Err(io_error(session_id, error)),
                };
            }
            // 优先复用完整读路径已经算好的写侧初始化状态；没有或文件已变化时才只扫描
            // 写侧初始化需要的元信息（格式版本、分支基线、最大修订号、uuid 索引）。
            let mut init = match self.take_write_init(&file) {
                Some(init) => init,
                None => super::super::write_init::scan(file.clone()).await,
            };
            if init.read_failed {
                return Err(io_error(
                    session_id,
                    "transcript read failed; refusing to initialize write state",
                ));
            }
            if need_identity && !init.bloom_loaded {
                let scanned = super::super::write_init::scan(file.clone()).await;
                if scanned.read_failed {
                    return Err(io_error(
                        session_id,
                        "transcript read failed while building uuid filter",
                    ));
                }
                init.bloom = scanned.bloom;
                init.bloom_loaded = scanned.bloom_loaded;
            }
            let format = init.format;
            if !initialize(runtime, init) {
                return Err(super::unsupported_format(session_id, format));
            }
        } else if need_identity && !super::bloom_loaded(runtime) {
            let scanned = super::super::write_init::scan(file.clone()).await;
            if scanned.read_failed {
                return Err(io_error(
                    session_id,
                    "transcript read failed while building uuid filter",
                ));
            }
            super::merge_loaded_bloom(runtime, scanned.bloom);
        }
        Ok((target, agent_file_created))
    }

    /// 显式 uuid 的历史去重：优先在进程内增量索引命中；否则 Bloom 预筛，可疑时精确扫描。
    async fn find_existing_uuid(
        &self,
        session_id: &SessionId,
        runtime: &Mutex<ChainRuntime>,
        file: &Path,
        uuid: &str,
    ) -> Result<Option<Revision>, TranscriptError> {
        {
            let rt = runtime.lock().unwrap();
            if let Some(revision) = rt.identity.get(uuid) {
                return Ok(Some(revision));
            }
            if !rt.bloom_loaded || !rt.bloom.may_contain_uuid(uuid) {
                return Ok(None);
            }
        }
        super::super::write_init::find_uuid(file.to_path_buf(), uuid.to_owned())
            .await
            .map_err(|()| TranscriptError::BackendError {
                session_id: session_id.as_str().to_owned(),
                reason: "transcript read failed while scanning for existing uuid".to_owned(),
            })
    }

    /// 同一把锁串行执行删除栅栏复检、修订仲裁与入队，不跨 await。
    fn reserve_append(
        &self,
        session_id: &SessionId,
        runtime: &Mutex<ChainRuntime>,
        file: &Path,
        entry: EntryValue,
        expected_revision: Option<Revision>,
        agent_file_created: bool,
        existing_duplicate: Option<Revision>,
    ) -> Result<Reservation, TranscriptError> {
        let mut rt = runtime.lock().unwrap();
        if self.is_deleted(session_id) {
            drop(rt);
            self.sessions.lock().unwrap().remove(session_id);
            self.path_cache.lock().unwrap().remove(session_id);
            if agent_file_created {
                super::discard_created_agent_file(session_id, file);
            }
            return Err(delete_fenced(session_id));
        }
        if let Some(expected) = expected_revision {
            let actual = rt.revision;
            if expected != actual {
                return Err(TranscriptError::StaleRevision { expected, actual });
            }
        }
        if let Some(revision) = existing_duplicate {
            let uuid = entry
                .get(UUID)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if !uuid.is_empty() {
                rt.identity.insert_first(&uuid, revision);
            }
            return Ok(Reservation::Duplicate(super::receipt_for(
                session_id, revision, uuid,
            )));
        }
        self.enqueue_entry(session_id, &mut rt, file, entry)
    }

    /// 为条目补全 `uuid` / `timestamp`、分配修订，并在持锁期间入队，保持日志序与修订序一致。
    fn enqueue_entry(
        &self,
        session_id: &SessionId,
        rt: &mut ChainRuntime,
        file: &Path,
        entry: EntryValue,
    ) -> Result<Reservation, TranscriptError> {
        let entry_uuid = entry.get(UUID).and_then(Value::as_str).map(str::to_owned);
        let generated_uuid = super::new_uuid();
        let outcome = assign_identity(
            &mut rt.identity,
            entry,
            generated_uuid.clone(),
            &time::now_iso8601(),
        )
        .map_err(|error| match error {
            TranscriptError::BackendError { reason, .. } => TranscriptError::BackendError {
                session_id: session_id.as_str().to_owned(),
                reason,
            },
            error => error,
        })?;
        let value = match outcome {
            IdentityOutcome::Duplicate(revision) => {
                return Ok(Reservation::Duplicate(super::receipt_for(
                    session_id,
                    revision,
                    entry_uuid.unwrap_or(generated_uuid),
                )));
            }
            IdentityOutcome::Write(value) => value,
        };
        let revision = rt.revision;
        // 修订号空间耗尽必须在任何状态变更之前以明确错误拒绝：
        // 既不能让 uuid 索引记下无法续号的值，也不能让游标回绕到 0 后与历史重号。
        let Some(next_revision) = revision.checked_add(1) else {
            return Err(io_error(
                session_id,
                "transcript revision space exhausted; refusing to append",
            ));
        };
        let uuid = value.get(UUID).and_then(Value::as_str).map(str::to_owned);
        if let Some(uuid) = &uuid {
            rt.identity.insert(uuid, revision);
        }
        let mut value = normalize_entry(value);
        let message_count_delta = entry_message_count(&value);
        let message_count = rt.message_count.saturating_add(message_count_delta);
        // 文件的第一条条目声明格式版本：空文件由这次写入补上，之后不再写。
        let declared_format = rt.format_pending;
        if let Value::Object(fields) = &mut value {
            // 写入键固定为 `revision`（!828 起不再写 `_codeagentRevision`）；旧键只在读取侧兼容。
            // 调用方自带的两个内部键都先剥离：读回值与回执必须使用同一个分配值。
            fields.remove(INTERNAL_REVISION);
            fields.remove(LEGACY_INTERNAL_REVISION);
            fields.insert(INTERNAL_REVISION.to_owned(), Value::from(revision));
            fields.insert(
                INTERNAL_MESSAGE_COUNT.to_owned(),
                Value::from(message_count),
            );
            if declared_format {
                fields.insert(FORMAT.to_owned(), Value::from(FORMAT_VERSION));
            }
        }
        let line = encode_line(&value);
        rt.revision = next_revision;
        rt.message_count = message_count;
        rt.format_pending = false;
        let receipt =
            super::receipt_for(session_id, revision, uuid.clone().unwrap_or(generated_uuid));
        let receiver = self.engine.enqueue(file.to_path_buf(), line);
        Ok(Reservation::Queued(QueuedWrite {
            receiver,
            receipt,
            recorded_uuid: uuid,
            declared_format,
            message_count_delta,
        }))
    }

    /// 写成功后更新幂等表与读缓存；写失败仅撤销已记录 uuid，不回退链游标。
    async fn finish_append(
        &self,
        session_id: &SessionId,
        runtime: &Mutex<ChainRuntime>,
        file: &Path,
        operation_id: Option<OperationId>,
        write: QueuedWrite,
    ) -> Result<AppendReceipt, TranscriptError> {
        let QueuedWrite {
            receiver,
            receipt,
            recorded_uuid,
            declared_format,
            message_count_delta,
        } = write;
        match receiver.await {
            Ok(Ok(())) => {
                if let Some(operation_id) = operation_id {
                    self.receipts
                        .lock()
                        .unwrap()
                        .insert((session_id.clone(), operation_id), receipt.clone());
                }
                self.cache.invalidate(file);
                Ok(receipt)
            }
            Ok(Err(reason)) => {
                super::rollback_failed_append(
                    runtime,
                    recorded_uuid.as_deref(),
                    declared_format,
                    message_count_delta,
                );
                if self.is_deleted(session_id) {
                    return Err(delete_fenced(session_id));
                }
                Err(io_error(session_id, reason))
            }
            Err(error) => {
                super::rollback_failed_append(
                    runtime,
                    recorded_uuid.as_deref(),
                    declared_format,
                    message_count_delta,
                );
                Err(io_error(
                    session_id,
                    format!("write receipt dropped: {error}"),
                ))
            }
        }
    }
}

/// 只有带非空 agentId 的侧链条目才使用子代理文件。
fn sidechain_agent_id(entry: &EntryValue) -> Option<&str> {
    (entry.get(IS_SIDECHAIN) == Some(&Value::Bool(true)))
        .then(|| entry.get(AGENT_ID))
        .flatten()
        .and_then(Value::as_str)
        .filter(|agent_id| !agent_id.is_empty())
}
