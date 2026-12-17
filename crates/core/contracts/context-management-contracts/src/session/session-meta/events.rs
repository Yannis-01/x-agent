//! session-meta 的 hook 载荷、决策与对外通知载荷。
//!
//! `session-management/session-meta/create`、`pre/session-meta-change`、`post/session-meta-change`、
//! `session-management/session-meta/resume` 都是**内部** hook，不作为公共事件协议；对外只发布一次
//! [`SessionMetaUpdatedPayload`]（公共事件 `session-management/session/updated`）。
//!
//! 除 waterfall 的 `pre/session-meta-change` 仍带 `session_id` 外，通知事件的业务属性都不带会话标识，
//! 会话归属写在 `EventEnvelope` 外层。

use crate::SessionId;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{MetaChangedEntry, MetaKey, MetaValue};

/// 元数据变更前通过 `waterfall` 发布 `session-management/pre/session-meta-change`；waterfall 不使用统一外层，载荷带 `session_id`。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaChangePayload {
    pub session_id: SessionId,
    pub name: String,
    pub plugin_name: String,
    /// 新增、删除或恢复回填时缺省。
    pub old_value: Option<MetaValue>,
    /// pre 传递当前值，post 传递最终值；删除时 pre/post 都带被删除前的值。
    pub value: MetaValue,
    pub source: super::MetaChangeSource,
}

/// `session-management/post/session-meta-change` 的业务属性：元数据生效后的最终值，会话归属在外层。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaChangeAppliedPayload {
    pub name: String,
    pub plugin_name: String,
    /// 新增、删除或恢复回填时缺省。
    pub old_value: Option<MetaValue>,
    /// 最终值；删除时带被删除前的值。
    pub value: MetaValue,
    pub source: super::MetaChangeSource,
}

impl From<MetaChangePayload> for MetaChangeAppliedPayload {
    fn from(payload: MetaChangePayload) -> Self {
        Self {
            name: payload.name,
            plugin_name: payload.plugin_name,
            old_value: payload.old_value,
            value: payload.value,
            source: payload.source,
        }
    }
}

/// `pre/session-meta-change` 的订阅方返回值。Modify 传给下一个订阅方，Reject 终止本次变更。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MetaChangeDecision {
    Allow,
    Modify { value: MetaValue },
    Reject { reason: String },
}

/// `session-management/session-meta/create` 的业务属性：收到 `session-management/session/created` 后把创建会话的请求参数转交给各插件；会话归属在外层。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaCreatePayload {
    /// 创建会话的请求参数（例如 `title`），键是请求里的字段名。
    pub params: BTreeMap<String, serde_json::Value>,
}

/// `session-management/session-meta/resume` 的业务属性：元数据投影恢复结束后通过 `emit` 发布（内部 hook）；会话归属在外层。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaResumePayload {
    /// 本次可用投影覆盖的键。
    pub applied: Vec<MetaKey>,
    /// 本次恢复失败的项。
    pub failed: Vec<MetaResumeFailure>,
    /// 是否从事件日志完整重建（否则是复用缓存或补齐尾部）。
    pub rebuilt: bool,
    /// 恢复后的 transcript 水位。
    pub transcript_revision: u64,
    /// 恢复后的元数据投影辅助序号（并发下可能重复；排序用 `transcript_revision`）。
    pub metadata_projection_revision: u64,
    /// 恢复使用的 projection-cache 版本。
    pub projection_version: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaResumeFailure {
    pub plugin_name: String,
    pub name: String,
    pub reason: String,
}

/// `session-management/session/updated` 的业务属性：对外发布的元数据变更通知；会话归属在外层。
///
/// `session-meta-title`、`session-worktree` 等领域插件不再各自发送公共 `session/updated`，
/// 统一由 session-meta 在事件耐久提交并刷新 projection-cache 之后发布一次。并发中被更晚的
/// 提交越过时不再补发（避免用旧修订发通知），订阅方以 transcript 修订读取事实。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionMetaUpdatedPayload {
    /// 事实事件所在的 transcript 修订。
    pub transcript_revision: u64,
    /// 本次提交后投影的辅助序号；并发下可能重复或跳跃，先后与"是否追平"一律看
    /// `transcript_revision`。
    pub metadata_projection_revision: u64,
    /// projection-cache 版本。
    pub projection_version: u32,
    /// 本次提交的变更项。
    pub changed_entries: Vec<MetaChangedEntry>,
    /// 本次变更后会话的显示标题（按会话查询使用的标题回退链解析）。
    ///
    /// 供对外通知随变更一并告知客户端，订阅方不必为此回读元数据。
    pub title: String,
}
