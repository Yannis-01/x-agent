//! `session-meta-tag` 的核心：会话标签的校验、读写、归档通道与保留字门控。
//!
//! 标签不是会话头的字段，一律经 `SessionMetaService` 写入：事实是转录里的 `MetadataChanged`
//! 事件，`session/updated` 由 session-meta 在耐久提交后统一发布一次，本插件不重复推送。
//!
//! - 唯一归属：标签的键固定为 `(session-meta-tag, tag)`。读取有效标签采用与会话查询相同的
//!   口径（全部元数据按字段名展开），所以旧转录投影出的 `("session-archive", tag)` 同样可读；
//!   每次写入或清除都给旧槽位补墓碑，保证有效标签只由自己的键决定。
//! - 校验：[`normalize_tag`] 去掉开头的 `#` 与首尾空白，拒绝控制字符、超过 64 个码点的值与
//!   保留字；规范化后为空的值表示移除。
//! - 归档通道：归档就是把有效标签写成保留字 `archived`，这是该保留字唯一的写入通道；
//!   [`SessionMetaTag::guard_change_pre`] 在 `pre/session-meta-change` waterfall 上拦截其他
//!   写入方的非法值。
//!
//! 标签与归档面向列表里的全部会话，所以写入走 session-meta 的离线写入：会话已在本进程打开时
//! 与普通写入相同，未打开时（服务重启后尚未加载，或已经关闭）照常提交，不要求先打开会话。
//!
//! 消费的服务：`SessionMetaService`。

use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, MetaChangeDecision, MetaChangePayload, MetaChangeSource, MetaError,
    MetaValue, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_tag::{
    ARCHIVED_TAG, RESERVED_TAG_VALUES, SessionMetaTagApi, TAG_MAX_LENGTH, TAG_NAME,
    TAG_PLUGIN_NAME, TagViolation,
};
use core_contracts::SessionId;
use std::sync::Arc;

use crate::codeagent::session_meta::flatten_by_name;
use crate::codeagent::session_meta::projection::ARCHIVE_PLUGIN;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_meta_tag";

/// 会话已归档时改标签的拒绝原因：归档只能经归档通道解除。
const ARCHIVED_REJECTION: &str = "archived sessions cannot be tagged";

/// 规范化并校验一个标签。
///
/// 去掉开头的连续 `#` 与首尾空白后：为空返回 `Ok(None)`（表示移除）；含控制字符、超过
/// [`TAG_MAX_LENGTH`] 个码点或小写比较后等于保留字时返回对应的 [`TagViolation`]；其余返回
/// 规范化后的标签。
pub fn normalize_tag(raw: &str) -> Result<Option<String>, TagViolation> {
    // 先去空白再剥 `#`：`"  ##feat  "` 这类前后带空白的输入也要落到 `feat`。
    let tag = raw.trim().trim_start_matches('#').trim();
    if tag.is_empty() {
        return Ok(None);
    }
    if tag.chars().any(char::is_control) {
        return Err(TagViolation::ControlCharacter);
    }
    if tag.chars().count() > TAG_MAX_LENGTH {
        return Err(TagViolation::TooLong);
    }
    let lowered = tag.to_lowercase();
    match RESERVED_TAG_VALUES
        .iter()
        .copied()
        .find(|reserved| *reserved == lowered)
    {
        Some(reserved) => Err(TagViolation::Reserved(reserved)),
        None => Ok(Some(tag.to_owned())),
    }
}

/// 会话标签的读写与门控。
#[derive(Clone)]
pub struct SessionMetaTag {
    meta: Arc<SessionMetaService>,
}

impl SessionMetaTag {
    /// 建立标签组件；全部读写都经给定的 session-meta 服务。
    pub fn new(meta: Arc<SessionMetaService>) -> Self {
        Self { meta }
    }

    /// `pre/session-meta-change` 上的门控：拦截其他写入方写到 `tag` 的非法值。
    ///
    /// 本组件自己的写入、删除与恢复回填直接放行；其他写入方的新值按 [`normalize_tag`]
    /// 校验，规范化后为空的值同样拒绝——要移除标签应使用删除。
    pub async fn guard_change_pre(&self, payload: &MetaChangePayload) -> MetaChangeDecision {
        if payload.name != TAG_NAME
            || payload.source != MetaChangeSource::Set
            || payload.plugin_name == TAG_PLUGIN_NAME
        {
            return MetaChangeDecision::Allow;
        }
        let decision = match payload.value.as_str() {
            Some(value) => match normalize_tag(value) {
                Ok(Some(_)) => MetaChangeDecision::Allow,
                Ok(None) => reject(TagViolation::Empty.reason()),
                Err(violation) => reject(violation.reason()),
            },
            None => reject("tag must be a string"),
        };
        if let MetaChangeDecision::Reject { reason } = &decision {
            agent_telemetry::event!(
                Debug,
                "session_meta_tag_write_rejected",
                session_id = payload.session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = payload.session_id.as_str(),
                writer = payload.plugin_name.as_str(),
                reason = %reason,
                "session_meta_tag_write_rejected"
            );
        }
        decision
    }

    /// 会话当前的有效标签，口径与会话查询一致。
    async fn effective_tag(&self, session_id: &SessionId) -> Result<Option<String>, MetaError> {
        let snapshot = self.meta.api.get_session_metas(session_id).await?;
        Ok(flatten_by_name(snapshot)
            .get(TAG_NAME)
            .and_then(MetaValue::as_str)
            .map(str::to_owned))
    }

    /// 以本组件身份写入标签值；保留字也经这里写入，归档通道因此不受门控影响。
    ///
    /// 走离线写入：会话未在本进程打开时同样生效。
    async fn write(&self, session_id: &SessionId, value: &str) -> Result<(), MetaError> {
        self.meta
            .api
            .set_session_meta_detached(SetSessionMetaParams {
                session_id: session_id.clone(),
                plugin_name: TAG_PLUGIN_NAME.to_owned(),
                name: TAG_NAME.to_owned(),
                value: MetaValue::String(value.to_owned()),
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .map(|_| ())
    }

    /// 给一个键追加墓碑；键不存在时同样返回回执。走离线写入，口径同 [`Self::write`]。
    async fn tombstone(&self, session_id: &SessionId, plugin_name: &str) -> Result<(), MetaError> {
        self.meta
            .api
            .delete_session_meta_key_detached(DeleteSessionMetaParams {
                session_id: session_id.clone(),
                plugin_name: plugin_name.to_owned(),
                name: TAG_NAME.to_owned(),
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .map(|_| ())
    }

    /// 旧转录的 `tag` 条目被投影到 `("session-archive", tag)`；它有值时追加墓碑。
    async fn clear_legacy(&self, session_id: &SessionId) -> Result<(), MetaError> {
        let legacy = self
            .meta
            .api
            .get_session_meta(session_id, ARCHIVE_PLUGIN, TAG_NAME)
            .await?;
        if legacy.is_some() {
            self.tombstone(session_id, ARCHIVE_PLUGIN).await?;
        }
        Ok(())
    }

    /// 移除标签：清掉自己的键，再给旧槽位补墓碑，旧值不会重新出现。
    async fn remove(&self, session_id: &SessionId) -> Result<(), MetaError> {
        self.tombstone(session_id, TAG_PLUGIN_NAME).await?;
        self.clear_legacy(session_id).await
    }
}

impl SessionMetaTagApi for SessionMetaTag {
    fn get_tag<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<String>, MetaError>> {
        Box::pin(self.effective_tag(session_id))
    }

    fn set_tag<'a>(
        &'a self,
        session_id: &'a SessionId,
        tag: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(async move {
            let Some(raw) = tag else {
                return self.remove(session_id).await;
            };
            let tag = match normalize_tag(raw) {
                Ok(Some(tag)) => tag,
                Ok(None) => return self.remove(session_id).await,
                Err(violation) => return Err(rejected(violation.reason())),
            };
            if self.effective_tag(session_id).await?.as_deref() == Some(ARCHIVED_TAG) {
                return Err(rejected(ARCHIVED_REJECTION));
            }
            // 先写新值再清旧槽位：清理失败时有效标签已经是新值。
            self.write(session_id, &tag).await?;
            self.clear_legacy(session_id).await
        })
    }

    fn set_archived<'a>(
        &'a self,
        session_id: &'a SessionId,
        archived: bool,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(async move {
            let is_archived =
                self.effective_tag(session_id).await?.as_deref() == Some(ARCHIVED_TAG);
            if archived {
                // 已归档时不重复追加事实事件。
                if is_archived {
                    return Ok(());
                }
                return self.write(session_id, ARCHIVED_TAG).await;
            }
            if is_archived {
                return self.remove(session_id).await;
            }
            Ok(())
        })
    }
}

/// 把门控的拒绝原因包装成 waterfall 决策。
fn reject(reason: &str) -> MetaChangeDecision {
    MetaChangeDecision::Reject {
        reason: reason.to_owned(),
    }
}

/// 把校验未通过包装成调用方可见的拒绝。
fn rejected(reason: &str) -> MetaError {
    MetaError::Rejected {
        plugin_name: TAG_PLUGIN_NAME.to_owned(),
        name: TAG_NAME.to_owned(),
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_meta_tag/tests.rs"]
mod tests;
