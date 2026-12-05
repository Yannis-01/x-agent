//! session-meta 的 hook 载荷、决策与对外通知载荷。
//!
//! `session-meta/create`、`pre/session-meta-change`、`post/session-meta-change`、
//! `session-meta/resume` 都是**内部** hook，不作为公共事件协议；对外只发布一次
//! [`SessionMetaUpdatedPayload`]（公共事件 `session/updated`）。

use crate::SessionId;
use serde::{Deserialize, Serialize};

use super::{MetaChangedEntry, MetaKey, MetaValue};

/// 元数据变更前通过 `waterfall` 发布 `pre/session-meta-change`。
/// 元数据生效后通过 `emit` 发布 `post/session-meta-change`。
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

/// `pre/session-meta-change` 的订阅方返回值。Modify 传给下一个订阅方，Reject 终止本次变更。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MetaChangeDecision {
    Allow,
    Modify { value: MetaValue },
    Reject { reason: String },
}

/// 收到 `session/created` 后通过 `waterfall` 发布 `session-meta/create`，等待各插件写入初值。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaCreatePayload {
    pub session_id: SessionId,
}

/// `session-meta/create` 等待全部订阅方的返回值。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MetaCreateDecision {
    Allow,
    Reject { reason: String },
}

/// 元数据投影恢复结束后通过 `emit` 发布 `session-meta/resume`（内部 hook）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaResumePayload {
    pub session_id: SessionId,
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

/// 对外发布的元数据变更通知（公共事件 `session/updated`）。
///
/// `session-meta-title`、`session-worktree` 等领域插件不再各自发送公共 `session/updated`，
/// 统一由 session-meta 在事件耐久提交并刷新 projection-cache 之后发布一次。并发中被更晚的
/// 提交越过时不再补发（避免用旧修订发通知），订阅方以 transcript 修订读取事实。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionMetaUpdatedPayload {
    pub session_id: SessionId,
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
