//! 兼容插槽：注册表、列表合并与会话导入。
//!
//! 插槽由外部插件实现 [`TranscriptCompatibleBackend`]，不承接写入，只负责转换：把主后端没有的历史
//! 会话接进来。
//!
//! - 每个会话级接口执行前都先看主后端是否持有该会话（`Transcript::backend_for`）；没有时按注册
//!   顺序取第一个能承接的插槽，经 `transcript_translate` 翻译后导入首个候选后端，之后该会话由
//!   主后端承接。转换只经主后端的正常写入路径新增转录文件，插槽没有写入接口；
//! - 导入成功后交接旧数据：主后端能给出转录文件的位置时，让插槽把该会话的旧文件搬进会话数据
//!   目录下的 `compat` 子目录（`Transcript::handover`），之后插槽不再持有该会话，旧文件随 `cd`
//!   的会话目录迁移一起搬走、随会话删除一起清理；不搬运的插槽保持下面的列表合并与删除隐藏；
//! - 存在性检查（`TranscriptApi::session_exists`）走同一条导入路径：主后端不持有的会话由插槽
//!   承接时，先完成翻译与导入再回答「存在」；
//! - 列表取主后端与全部插槽的并集，同一会话以主后端为准，插槽只补充主后端没有的会话；
//! - 删除不触发导入：会话仍被插槽持有时，先让插槽清掉它的旧数据
//!   （`Transcript::delete_legacy_from_compat`）；插槽清不掉时删除报错，主后端上的转录保持原样，
//!   不留任何「已删除」记录；
//! - 导入的每条条目带固定的幂等键：中途失败后主后端上只有半成品，这类会话登记为「导入未完成」，
//!   不会被当成已有转录，下次访问从断点续传而不是重复写入。

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use context_management_contracts::transcript::transcript::{
    OperationId, StoreError, TranscriptCompatibleBackend, TranscriptError, TranscriptStoreBackend,
    TranscriptSummary, TranslatedTranscript,
};
use core_contracts::SessionId;

use super::{LOG_TARGET, Transcript, registry_poisoned, registry_violation, with_entry_envelope};

/// 导入条目的幂等键前缀；同一条目重放时返回原回执而不重复写入。
const IMPORT_OPERATION_PREFIX: &str = "transcript-compat-import:";

/// 导入后插槽旧数据的交接目录：会话数据目录下的子目录，避免与主后端的会话目录内容冲突。
const HANDOVER_DIR: &str = "compat";

/// 注册表的同类去重与撤销对主后端和兼容插槽是同一套规则，这里只要求类别与配置指纹。
pub(super) trait Slot: Send + Sync {
    fn kind(&self) -> &'static str;
    fn config_fingerprint(&self) -> Option<String>;
}

impl Slot for dyn TranscriptStoreBackend {
    fn kind(&self) -> &'static str {
        TranscriptStoreBackend::kind(self)
    }

    fn config_fingerprint(&self) -> Option<String> {
        TranscriptStoreBackend::config_fingerprint(self)
    }
}

impl Slot for dyn TranscriptCompatibleBackend {
    fn kind(&self) -> &'static str {
        TranscriptCompatibleBackend::kind(self)
    }

    fn config_fingerprint(&self) -> Option<String> {
        TranscriptCompatibleBackend::config_fingerprint(self)
    }
}

/// 登记一个插槽并返回是否真正新增。同类已在位时，只有两边都给出且相等的配置指纹才算幂等重注册
/// （先注册者保留），否则以 `AlreadyRegistered` 拒绝。
pub(super) fn register<T: Slot + ?Sized>(
    slots: &RwLock<Vec<Arc<T>>>,
    slot: Arc<T>,
) -> Result<bool, StoreError> {
    let kind = slot.kind().to_owned();
    let fingerprint = slot.config_fingerprint();
    let mut slots = slots.write().map_err(|_| registry_violation())?;
    if let Some(registered) = slots.iter().find(|candidate| candidate.kind() == kind) {
        return match (registered.config_fingerprint(), fingerprint) {
            (Some(registered), Some(incoming)) if registered == incoming => Ok(false),
            _ => Err(StoreError::AlreadyRegistered { backend_kind: kind }),
        };
    }
    slots.push(slot);
    Ok(true)
}

/// 撤销某类别的插槽并返回它原来的下标；该类别不存在时返回 `None`。
pub(super) fn unregister<T: Slot + ?Sized>(
    slots: &RwLock<Vec<Arc<T>>>,
    kind: &str,
) -> Result<Option<usize>, StoreError> {
    let mut slots = slots.write().map_err(|_| registry_violation())?;
    let Some(index) = slots.iter().position(|candidate| candidate.kind() == kind) else {
        return Ok(None);
    };
    slots.remove(index);
    Ok(Some(index))
}

/// 按注册顺序找第一个能承接该会话的插槽并让它翻译。
async fn translate(
    session_id: &SessionId,
    slots: &[Arc<dyn TranscriptCompatibleBackend>],
) -> Result<Option<(Arc<dyn TranscriptCompatibleBackend>, TranslatedTranscript)>, TranscriptError> {
    for slot in slots {
        if !slot.is_compatible(session_id).await {
            continue;
        }
        let translated = slot.transcript_translate(session_id).await?;
        return Ok(Some((Arc::clone(slot), translated)));
    }
    Ok(None)
}

fn import_operation_id(index: usize) -> OperationId {
    format!("{IMPORT_OPERATION_PREFIX}{index}")
}

impl Transcript {
    /// 已注册的兼容插槽快照，按注册顺序。
    pub(super) fn compat_slots(
        &self,
    ) -> Result<Vec<Arc<dyn TranscriptCompatibleBackend>>, TranscriptError> {
        self.compat
            .read()
            .map(|slots| slots.clone())
            .map_err(|_| registry_poisoned(""))
    }

    /// 把插槽的列表并进 `summaries`：主后端已有的会话不再加入，同一会话出现在多个插槽里时
    /// 先注册者优先；已删除的会话不再补充。
    pub(super) async fn merge_compat_listings(
        &self,
        summaries: &mut Vec<TranscriptSummary>,
        limit: Option<u32>,
    ) -> Result<(), TranscriptError> {
        let mut seen: HashSet<SessionId> = summaries
            .iter()
            .map(|summary| summary.session_id.clone())
            .collect();
        for slot in self.compat_slots()? {
            // 与主后端同一套口径：任一插槽扫描失败即整体失败，不以部分结果冒充完整列表。
            for summary in slot.list_transcript(limit).await? {
                if seen.insert(summary.session_id.clone()) {
                    summaries.push(summary);
                }
            }
        }
        Ok(())
    }

    /// 该会话的导入尚未完成：主后端上只有半成品，不能当成已有转录。
    pub(super) fn import_incomplete(&self, session_id: &SessionId) -> bool {
        self.incomplete_imports
            .lock()
            .is_ok_and(|incomplete| incomplete.contains(session_id))
    }

    /// 登记或清除会话的「导入未完成」标记。
    fn mark_import(&self, session_id: &SessionId, incomplete: bool) -> Result<(), TranscriptError> {
        self.incomplete_imports
            .lock()
            .map(|mut sessions| {
                if incomplete {
                    sessions.insert(session_id.clone());
                } else {
                    sessions.remove(session_id);
                }
            })
            .map_err(|_| registry_poisoned(session_id.as_str()))
    }

    /// 放弃一次未完成的导入：删除会话时调用，之后该会话按主后端上的实际内容路由。
    pub(super) fn abandon_import(&self, session_id: &SessionId) {
        let _ = self.mark_import(session_id, false);
    }

    /// 是否有插槽仍持有该会话的旧数据。
    pub(super) async fn held_by_compat_slot(
        &self,
        session_id: &SessionId,
    ) -> Result<bool, TranscriptError> {
        for slot in self.compat_slots()? {
            if slot.is_compatible(session_id).await {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 把插槽持有的会话 ID 并进 `ids`；排序去重由调用方完成。
    pub(super) async fn merge_compat_session_ids(
        &self,
        ids: &mut Vec<SessionId>,
    ) -> Result<(), TranscriptError> {
        for slot in self.compat_slots()? {
            for summary in slot.list_transcript(None).await? {
                ids.push(summary.session_id);
            }
        }
        Ok(())
    }

    /// 主后端都不持有该会话时，由第一个能承接的兼容插槽翻译并导入首个候选后端。
    /// 返回是否已有插槽承接（含等锁期间由别的调用完成的导入）；没有插槽承接时返回 `false`。
    pub(super) async fn import_from_compat(
        &self,
        session_id: &SessionId,
        candidates: &[Arc<dyn TranscriptStoreBackend>],
    ) -> Result<bool, TranscriptError> {
        let slots = self.compat_slots()?;
        let Some(target) = candidates.first() else {
            return Ok(false);
        };
        if slots.is_empty() {
            return Ok(false);
        }
        let import_lock = self.import_lock(session_id)?;
        let _importing = import_lock.lock().await;
        // 等锁期间别的调用可能已经完成导入。
        if self.selected_index(session_id).is_some() {
            return Ok(true);
        }
        let Some((slot, translated)) = translate(session_id, &slots).await? else {
            return Ok(false);
        };
        self.mark_import(session_id, true)?;
        self.replay(session_id, target, translated).await?;
        self.mark_import(session_id, false)?;
        self.remember_selection(session_id, 0);
        self.handover(session_id, target, &slot).await;
        tracing::info!(
            target: LOG_TARGET,
            backend_kind = %slot.kind(),
            "transcript_compat_imported"
        );
        Ok(true)
    }

    /// 让仍持有该会话的插槽清掉它的旧数据。插槽清除失败时返回它的错误；插槽持有该会话却不清除时
    /// 返回 `BackendError`：删除要么真的删掉旧数据，要么报错，不留下任何记录。
    pub(super) async fn delete_legacy_from_compat(
        &self,
        session_id: &SessionId,
    ) -> Result<(), TranscriptError> {
        let (mut removed, mut refused) = (false, false);
        for slot in self.compat_slots()? {
            if !slot.is_compatible(session_id).await {
                continue;
            }
            match slot.delete_transcript(session_id).await {
                Ok(true) => removed = true,
                Ok(false) => refused = true,
                Err(error) => {
                    tracing::warn!(
                        target: LOG_TARGET,
                        backend_kind = %slot.kind(),
                        "transcript_compat_legacy_delete_failed"
                    );
                    return Err(error);
                }
            }
        }
        if removed {
            tracing::info!(target: LOG_TARGET, "transcript_compat_legacy_deleted");
        }
        match refused {
            false => Ok(()),
            true => Err(TranscriptError::BackendError {
                session_id: session_id.as_str().to_owned(),
                reason: "compatible store did not remove the session's legacy data".to_owned(),
            }),
        }
    }

    /// 导入成功后的交接：主后端能给出转录文件的位置时，会话数据目录就是它旁边的 `<会话 ID>` 目录
    /// （切换工作目录时随转录一起迁移），让插槽把旧数据搬进其下的 [`HANDOVER_DIR`] 子目录。
    ///
    /// 交接不是导入的一部分：主后端定位不到文件、插槽不搬运或搬运失败时，转录已经在主后端上，
    /// 该会话按仍被插槽持有处理（列表合并、删除后隐藏）。
    async fn handover(
        &self,
        session_id: &SessionId,
        target: &Arc<dyn TranscriptStoreBackend>,
        slot: &Arc<dyn TranscriptCompatibleBackend>,
    ) {
        let directory = match target.transcript_path(session_id, None, None).await {
            Ok(Some(path)) => path
                .parent()
                .map(|project| project.join(session_id.as_str()).join(HANDOVER_DIR)),
            Ok(None) => None,
            Err(_) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    backend_kind = %slot.kind(),
                    "transcript_compat_handover_failed"
                );
                return;
            }
        };
        let Some(directory) = directory else {
            return;
        };
        if std::fs::create_dir_all(&directory).is_err() {
            tracing::warn!(
                target: LOG_TARGET,
                backend_kind = %slot.kind(),
                "transcript_compat_handover_failed"
            );
            return;
        }
        match slot.handover_transcript(session_id, &directory).await {
            Ok(true) => tracing::info!(
                target: LOG_TARGET,
                backend_kind = %slot.kind(),
                "transcript_compat_handed_over"
            ),
            Ok(false) => {}
            Err(_) => tracing::warn!(
                target: LOG_TARGET,
                backend_kind = %slot.kind(),
                "transcript_compat_handover_failed"
            ),
        }
    }

    /// 把翻译结果逐条写入主后端；每条带固定的幂等键，重试时已写入的条目返回原回执而不重复写入。
    async fn replay(
        &self,
        session_id: &SessionId,
        target: &Arc<dyn TranscriptStoreBackend>,
        translated: TranslatedTranscript,
    ) -> Result<(), TranscriptError> {
        if translated.entries.is_empty() {
            return Err(TranscriptError::BackendError {
                session_id: session_id.as_str().to_owned(),
                reason: "compatible store translated an empty transcript".to_owned(),
            });
        }
        target
            .create_transcripts(
                session_id,
                &translated.working_directory,
                translated.parent_session_id,
            )
            .await?;
        for (index, entry) in translated.entries.into_iter().enumerate() {
            let entry = with_entry_envelope(session_id, entry);
            target
                .append_entry(session_id, entry, None, Some(import_operation_id(index)))
                .await?;
        }
        Ok(())
    }
}
