//! `session-archive` 的核心：归档通道、删除编排与过期清理。
//!
//! - 归档是标签语义（AR-SA-01）：经 `session-meta-tag` 的归档通道写入或清除保留字 `archived`，
//!   会话列表默认过滤带这个标签的会话，`include_archived = true` 时可见。归档不复制、不移动、
//!   不删除任何数据。
//! - 删除（AR-SA-03）：校验 ID → 确认会话存在 → 尽力等待在途的标题生成（至多 5 s，让 AI 标题
//!   落地）→ 调用会话删除管线。删除管线负责关闭会话、删除元数据行、经转录层的删除屏障移除
//!   转录并发布 `session/next/deleted`；本组件不另建一套删除路径。
//! - 过期清理（AR-SA-05）：列出全部会话（含归档），删除修改时间早于截止时刻的会话。
//!
//! 消费的服务：`SessionService`、`SessionMetaTagService`；`SessionMetaTitleService` 可选。
//!
//! 已知限制（均以 `TODO(session-archive)` / `TODO(session-meta-tag)` 标出）：未在本进程打开的
//! 会话无法归档；删除报告的代次与未收尾资源清单没有数据来源；过期清理没有配置键与定时触发。

use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::{
    SessionMetaTagService, SessionMetaTitleService, SessionService,
};
use context_management_contracts::session::session::{
    ListSessionsParams, SessionError, SessionScope,
};
use context_management_contracts::session::session_archive::{
    ArchiveError, CleanupResult, DeleteReport, SessionArchiveApi,
};
use context_management_contracts::session::session_meta::MetaError;
use context_management_contracts::validate_session_id;
use core_contracts::SessionId;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 会话未在本进程打开时归档失败的固定原因。
const NOT_ACTIVE: &str = "session is not active";

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_archive";

/// 删除前等待在途标题生成的上限：尽力让 AI 标题落地，超过后照常删除。
const TITLE_FLUSH_TIMEOUT: Duration = Duration::from_secs(5_u64);

/// HTTP 删除端点使用的删除屏障超时。
pub const DELETE_TIMEOUT: Duration = Duration::from_secs(5_u64);

/// 会话的归档、删除与过期清理。
#[derive(Clone)]
pub struct SessionArchive {
    sessions: Arc<SessionService>,
    tags: Arc<SessionMetaTagService>,
    /// 标题插件在场时，删除前等待它在途的标题生成；缺席时不等待。
    titles: Option<Arc<SessionMetaTitleService>>,
}

impl SessionArchive {
    /// 建立归档组件：归档经标签服务，删除与会话查询经会话服务。
    pub fn new(sessions: Arc<SessionService>, tags: Arc<SessionMetaTagService>) -> Self {
        Self {
            sessions,
            tags,
            titles: None,
        }
    }

    /// 接入标题服务：删除前等待在途的标题生成。
    pub fn with_titles(mut self, titles: Arc<SessionMetaTitleService>) -> Self {
        self.titles = Some(titles);
        self
    }

    /// 会话 ID 形状非法时拒绝，且不触碰存储。
    fn check_id(session_id: &SessionId) -> Result<(), ArchiveError> {
        validate_session_id(session_id).map_err(|_| ArchiveError::InvalidSessionId)
    }

    /// 确认会话存在；读取失败按会话不存在处理，调用方不必区分两种读取失败。
    async fn ensure_exists(&self, session_id: &SessionId) -> Result<(), ArchiveError> {
        self.sessions
            .api
            .get_session(session_id)
            .await
            .map(|_| ())
            .map_err(|_| ArchiveError::NotFound)
    }
}

impl SessionArchiveApi for SessionArchive {
    fn archive_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        archived: bool,
    ) -> BoxFuture<'a, Result<(), ArchiveError>> {
        Box::pin(async move {
            Self::check_id(session_id)?;
            self.ensure_exists(session_id).await?;
            self.tags
                .api
                .set_archived(session_id, archived)
                .await
                .map_err(tag_error)
        })
    }

    fn delete_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<DeleteReport, ArchiveError>> {
        Box::pin(async move {
            Self::check_id(session_id)?;
            self.ensure_exists(session_id).await?;
            // 尽力而为：等待超时或没有标题插件都继续删除。
            if let Some(titles) = &self.titles {
                titles
                    .api
                    .wait_pending_title(session_id, timeout.min(TITLE_FLUSH_TIMEOUT))
                    .await;
            }
            self.sessions
                .api
                .delete_session(session_id)
                .await
                .map_err(delete_error)?;
            let transcript_removed = matches!(
                self.sessions.api.get_session(session_id).await,
                Err(SessionError::NotFound)
            );
            Ok(DeleteReport {
                session_id: session_id.clone(),
                // TODO(session-archive): 会话代次没有查询接口；删除同步等到会话关闭完成，没有
                // 「超时后仍未收尾」的资源。目标态的代次仲裁与超时强制推进落地后，这里报告
                // 被删除会话的真实代次与未收尾清单。
                generation: 0_u64,
                transcript_removed,
                unfinished_resources: Vec::new(),
            })
        })
    }

    fn cleanup_expired_sessions<'a>(
        &'a self,
        older_than: Duration,
    ) -> BoxFuture<'a, CleanupResult> {
        Box::pin(async move {
            // TODO(session-archive): 设置里没有 cleanupPeriodDays 配置键，也没有定时触发器。
            // 默认 30 天的自动清理在补上配置键之前不应生效，所以清理只能由调用方按需触发。
            let cutoff = now_millis().saturating_sub(millis_of(older_than));
            let expired = self
                .sessions
                .api
                .list_sessions(ListSessionsParams {
                    include_archived: Some(true),
                    scope: Some(SessionScope::All),
                    ..Default::default()
                })
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|session| {
                    session
                        .info
                        .time
                        .updated
                        .is_some_and(|updated| updated < cutoff)
                })
                .map(|session| session.info.id);
            let mut result = CleanupResult::default();
            for session_id in expired {
                match self.delete_session(&session_id, Duration::ZERO).await {
                    // 列出之后已被别处删除的会话同样算清理完成。
                    Ok(_) | Err(ArchiveError::NotFound) => {
                        result.messages = result.messages.saturating_add(1_u32);
                    }
                    Err(error) => {
                        tracing::warn!(
                            target: LOG_TARGET,
                            session_id = session_id.as_str(),
                            error = ?error,
                            "session_archive_cleanup_failed"
                        );
                        result.errors = result.errors.saturating_add(1_u32);
                    }
                }
            }
            result
        })
    }
}

/// 标签写入失败映射为持久化失败，保留原有原因。
fn tag_error(error: MetaError) -> ArchiveError {
    match error {
        // TODO(session-meta-tag): session-meta 只给活跃会话发写入许可，未在本进程打开的会话
        // 无法归档或改标签。门闩支持按需写入（或能无副作用地打开会话）之前，这类归档只能失败。
        MetaError::NotActive { .. } => ArchiveError::Persistence(NOT_ACTIVE.to_owned()),
        MetaError::Rejected { reason, .. } | MetaError::Persist { reason, .. } => {
            ArchiveError::Persistence(reason)
        }
        MetaError::Stale { expected, actual } => ArchiveError::Persistence(format!(
            "metadata revision is stale: expected {expected}, actual {actual}"
        )),
    }
}

/// 会话删除管线失败：会话已不存在按 `NotFound`，其余按持久化失败。
fn delete_error(error: SessionError) -> ArchiveError {
    match error {
        SessionError::NotFound => ArchiveError::NotFound,
        SessionError::InvalidInput(detail) => ArchiveError::Persistence(detail),
        other => ArchiveError::Persistence(format!("{other:?}")),
    }
}

/// 当前时刻的 epoch 毫秒；时钟早于纪元时取 0。
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(millis_of)
        .unwrap_or(0_u64)
}

/// 时长换算为毫秒；超出 `u64` 时取 `u64::MAX`。
fn millis_of(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
