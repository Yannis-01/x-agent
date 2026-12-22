//! 兼容插槽：注册表、列表合并与会话导入。
//!
//! 插槽由外部插件实现 [`TranscriptCompatibleBackend`]，不承接常规读写，只负责转换：把主后端没有的
//! 历史会话接进来。
//!
//! - 每个会话级接口执行前都先看主后端是否持有该会话（`Transcript::backend_for`）；没有时按注册
//!   顺序取第一个能承接的插槽，由它翻译并生成主后端可加载的 v2 会话，之后转录层重新定位到该
//!   会话并像普通会话一样加载；
//! - 导入成功后交接旧数据：主后端能给出转录文件的位置时，让插槽把该会话的旧文件搬进会话数据
//!   目录下的 `compat` 子目录（`Transcript::handover`），之后插槽不再持有该会话，旧文件随 `cd`
//!   的会话目录迁移一起搬走、随会话删除一起清理；不搬运的插槽保持下面的列表合并与删除隐藏；
//! - 存在性检查（`TranscriptApi::session_exists`）走同一条导入路径：主后端不持有的会话由插槽
//!   承接时，先完成翻译生成再按主后端是否加载得到回答「存在」；
//! - 列表取主后端与全部插槽的并集，同一会话以主后端为准，插槽只补充主后端没有的会话；主会话与
//!   子代理会话分别合并；
//! - 删除不触发导入：会话仍被插槽持有时，先让插槽清掉它的旧数据
//!   （`Transcript::delete_legacy_from_compat`）；插槽清不掉时删除报错，主后端上的转录保持原样，
//!   不留任何「已删除」记录。

use std::collections::HashSet;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use context_management_contracts::transcript::transcript::{
    StoreError, SubSessionSummary, TranscriptCompatibleBackend, TranscriptError,
    TranscriptStoreBackend, TranscriptSummary, TranscriptTranslateEnvironment,
};
use core_contracts::SessionId;

use super::{LOG_TARGET, Transcript, registry_poisoned, registry_violation};
use crate::codeagent::session::config::config_home as default_config_home;
use crate::codeagent::session::ids::APP_VERSION;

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

/// 按注册顺序找第一个能承接该会话的插槽，并让它翻译生成主后端可加载的 v2 会话。
async fn translate(
    session_id: &SessionId,
    slots: &[Arc<dyn TranscriptCompatibleBackend>],
    session_data_dir: &std::path::Path,
    environment: &TranscriptTranslateEnvironment,
) -> Result<Option<Arc<dyn TranscriptCompatibleBackend>>, TranscriptError> {
    for slot in slots {
        if !slot.is_compatible(session_id).await {
            continue;
        }
        let started = Instant::now();
        agent_telemetry::event!(
            Info,
            "transcript_compat_translation_started",
            session_id = session_id.as_str(),
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            backend_kind = %slot.kind(),
            "transcript_compat_translation_started"
        );
        let result = slot
            .transcript_translate(session_id, session_data_dir, environment)
            .await;
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Err(error) = &result {
            agent_telemetry::event!(
                Warn,
                "transcript_compat_translation_failed",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                backend_kind = %slot.kind(),
                duration_ms,
                error.type = transcript_error_type(error),
                "transcript_compat_translation_failed"
            );
            return Err(error.clone());
        }
        agent_telemetry::event!(
            Info,
            "transcript_compat_translation_finished",
            session_id = session_id.as_str(),
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            backend_kind = %slot.kind(),
            duration_ms,
            "transcript_compat_translation_finished"
        );
        return Ok(Some(Arc::clone(slot)));
    }
    Ok(None)
}

fn transcript_error_type(error: &TranscriptError) -> &'static str {
    match error {
        TranscriptError::StaleRevision { .. } => "stale_revision",
        TranscriptError::DeleteFenced { .. } => "delete_fenced",
        TranscriptError::BackendUnavailable { .. } => "backend_unavailable",
        TranscriptError::IoError { .. } => "io",
        TranscriptError::BackendError { .. } => "backend",
    }
}

fn translation_environment(
    candidates: &[Arc<dyn TranscriptStoreBackend>],
) -> (std::path::PathBuf, TranscriptTranslateEnvironment) {
    let store = candidates
        .iter()
        .find_map(|backend| backend.translation_store_environment());
    let config_home = store
        .as_ref()
        .map(|env| env.config_home.clone())
        .unwrap_or_else(default_config_home);
    let session_data_dir = store
        .map(|env| env.session_data_dir)
        .unwrap_or_else(|| config_home.join("projects"));
    let environment = TranscriptTranslateEnvironment {
        config_home,
        app_version: APP_VERSION.to_owned(),
        platform: std::env::consts::OS.to_owned(),
        process_cwd: std::env::current_dir().ok(),
    };
    (session_data_dir, environment)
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

    /// 把插槽的子代理会话列表并进 `listed`：主后端已有的子会话不再加入，同一子会话出现在多个插槽里
    /// 时先注册者优先。
    pub(super) async fn merge_compat_sub_listings(
        &self,
        listed: &mut Vec<SubSessionSummary>,
        limit: Option<u32>,
    ) -> Result<(), TranscriptError> {
        let mut seen: HashSet<SessionId> = listed
            .iter()
            .map(|item| item.summary.session_id.clone())
            .collect();
        for slot in self.compat_slots()? {
            for item in slot.list_sub_transcripts(limit).await? {
                if seen.insert(item.summary.session_id.clone()) {
                    listed.push(item);
                }
            }
        }
        Ok(())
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
            for listed in slot.list_sub_transcripts(None).await? {
                ids.push(listed.summary.session_id);
            }
        }
        Ok(())
    }

    /// 主后端都不持有该会话时，由第一个能承接的兼容插槽翻译生成 v2 会话，再从主后端重新定位并
    /// 按正常会话加载。返回定位到的后端；没有插槽承接时返回 `None`。
    pub(super) async fn import_from_compat(
        &self,
        session_id: &SessionId,
        candidates: &[Arc<dyn TranscriptStoreBackend>],
    ) -> Result<Option<Arc<dyn TranscriptStoreBackend>>, TranscriptError> {
        let slots = self.compat_slots()?;
        if candidates.is_empty() || slots.is_empty() {
            return Ok(None);
        }
        let import_lock = self.import_lock(session_id)?;
        let _importing = import_lock.lock().await;
        let import_started = Instant::now();
        // 等锁期间别的调用可能已经完成导入。
        if let Some((index, backend)) = self.find_existing(session_id, candidates).await? {
            self.remember_selection(session_id, index);
            return Ok(Some(backend));
        }
        let (session_data_dir, environment) = translation_environment(candidates);
        let Some(slot) = translate(session_id, &slots, &session_data_dir, &environment).await?
        else {
            return Ok(None);
        };
        let Some((index, backend)) = self.find_existing(session_id, candidates).await? else {
            return Err(TranscriptError::BackendError {
                session_id: session_id.as_str().to_owned(),
                reason: "compatible store did not produce a loadable transcript".to_owned(),
            });
        };
        self.remember_selection(session_id, index);
        self.handover(session_id, &backend, &slot).await;
        agent_telemetry::event!(
            Info,
            "transcript_compat_imported",
            session_id = session_id.as_str(),
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            backend_kind = %slot.kind(),
            duration_ms = u64::try_from(import_started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "transcript_compat_imported"
        );
        Ok(Some(backend))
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
                    agent_telemetry::event!(Warn, "transcript_compat_legacy_delete_failed");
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
            agent_telemetry::event!(Info, "transcript_compat_legacy_deleted");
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
                agent_telemetry::event!(Warn, "transcript_compat_handover_failed");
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
            agent_telemetry::event!(Warn, "transcript_compat_handover_failed");
            tracing::warn!(
                target: LOG_TARGET,
                backend_kind = %slot.kind(),
                "transcript_compat_handover_failed"
            );
            return;
        }
        match slot.handover_transcript(session_id, &directory).await {
            Ok(true) => {
                agent_telemetry::event!(Info, "transcript_compat_handed_over");
                tracing::info!(
                    target: LOG_TARGET,
                    backend_kind = %slot.kind(),
                    "transcript_compat_handed_over"
                )
            }
            Ok(false) => {}
            Err(_) => {
                agent_telemetry::event!(Warn, "transcript_compat_handover_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    backend_kind = %slot.kind(),
                    "transcript_compat_handover_failed"
                )
            }
        }
    }
}
