//! session-meta 的元数据值、键、快照与错误类型。
//!
//! 元数据是无 schema 的扩展 KV：值统一为 `serde_json::Value`，键为 `(plugin_name, name)`，
//! 语义与校验归写入方插件。事实源是 transcript 中的 `MetadataChanged` 事件，本插件的
//! `session_meta` 表只是可重建的 projection-cache。

use std::collections::HashMap;

use crate::transcript::transcript::{MetadataEventSource, OperationId, Revision};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::SessionId;

/// 元数据值的结构由写入插件决定。
pub type MetaValue = Value;

/// 元数据键：`(plugin_name, name)`。同名但写入方不同的两项互不覆盖。
pub type MetaKey = (String, String);

/// 透明 KV 快照：`(plugin_name, name)` 到当前值。
pub type MetaSnapshot = HashMap<MetaKey, MetaValue>;

/// 创建/更新接口写入的用户元数据所属的插件名。
pub const SESSION_METADATA_PLUGIN: &str = "session";

/// 用户元数据 JSON 对象在 session-meta 里的字段名。
pub const SESSION_METADATA_FIELD: &str = "metadata";

/// 当前 projection-cache 的布局版本；缓存行的版本不一致时从事件日志完整重建。
pub const META_PROJECTION_VERSION: u32 = 1;

/// 元数据变更来源。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetaChangeSource {
    /// 运行期写入（`set_session_meta`）。
    Set,
    /// 删除一个键（墓碑）。
    Delete,
    /// 恢复回填。
    Restore,
}

/// 一次已耐久提交的元数据变更。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaChangedEntry {
    /// 写入方插件名。
    pub plugin_name: String,
    /// 字段名。
    pub name: String,
    /// 变更后的值；`None` 表示该键被删除。
    pub value: Option<MetaValue>,
    /// 变更来源。
    pub source: MetadataEventSource,
    /// 该事件所在的 transcript 修订。
    pub transcript_revision: Revision,
    /// 该事件生效后的元数据投影辅助序号。
    ///
    /// 它由写入方在事件落盘前按当时的投影水位估算，**并发下不保证唯一或严格连续**；
    /// 事实先后与排序一律以 [Self::transcript_revision] 为准。仅用于诊断和
    /// expected_metadata_projection_revision 这类 best-effort 乐观校验。
    pub metadata_projection_revision: u64,
}

/// 写入/删除操作的回执。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MetaReceipt {
    pub session_id: SessionId,
    /// 事实事件所在的 transcript 修订。
    pub transcript_revision: Revision,
    /// 本次提交后投影的辅助序号（语义见 [MetaChangedEntry::metadata_projection_revision]）：
    /// 并发下可能与其他提交相同或跳跃，不能用来排序或判断追平，判断追平请用
    /// [Self::transcript_revision]。
    pub metadata_projection_revision: u64,
    /// 本次提交使用的 projection-cache 版本。
    pub projection_version: u32,
    /// 本次提交的变更（`operation_id` 重放时为空）。
    pub changed_entries: Vec<MetaChangedEntry>,
    /// 提交后的完整 KV 快照。
    pub effective_snapshot: MetaSnapshot,
}

/// 写入一项元数据的参数。
#[derive(Clone, Debug)]
pub struct SetSessionMetaParams {
    pub session_id: SessionId,
    /// 写入方插件名，同时是缓存键与按插件清理的依据。
    pub plugin_name: String,
    /// 字段名。
    pub name: String,
    /// 新值；语义由写入方决定。
    pub value: MetaValue,
    /// 幂等键：同一键重试返回原回执，不重复追加事实事件。
    pub operation_id: Option<OperationId>,
    /// 预期 transcript 修订（乐观并发检查），`None` 时不校验。
    pub expected_revision: Option<Revision>,
    /// 预期元数据投影辅助序号，`None` 时不校验。
    ///
    /// 这是 best-effort 的乐观检查：并发写入下两个提交可能基于同一水位估算，校验不能替代
    /// [`Self::expected_revision`] 提供的严格串行化。
    pub expected_metadata_projection_revision: Option<u64>,
}

/// 删除一项元数据的参数。
#[derive(Clone, Debug)]
pub struct DeleteSessionMetaParams {
    pub session_id: SessionId,
    pub plugin_name: String,
    pub name: String,
    pub operation_id: Option<OperationId>,
    pub expected_revision: Option<Revision>,
    pub expected_metadata_projection_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind")]
pub enum MetaError {
    /// `pre/session-meta-change` 的订阅方拦截了本次变更。
    Rejected {
        plugin_name: String,
        name: String,
        reason: String,
    },
    /// 事实事件写入或读取失败。
    Persist { name: String, reason: String },
    /// 调用方给出的预期修订与实际不一致。
    Stale { expected: u64, actual: u64 },
    /// 会话已关闭（或正在关闭）：不再接受元数据写入。
    ///
    /// 许可在追加事实事件之前申请，因此这个错误意味着**没有**写入任何 `MetadataChanged`
    /// 事件；读取不受影响（关闭会话仍可读投影）。
    NotActive { session_id: String },
}
