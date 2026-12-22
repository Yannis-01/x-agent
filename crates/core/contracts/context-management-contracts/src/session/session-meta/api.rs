//! session-meta 的业务 trait 接口。
//!
//! 写入以 `MetadataChanged` 事件为事实：先经内部 `pre/session-meta-change` hook 放行/改写，
//! 再调用 `transcript.append_entry` 追加事件；事件耐久提交后才刷新 projection-cache，并发布
//! 一次对外 `session/updated`。读取优先使用内存投影，projection-cache 落后时从事件日志补
//! replay，失效时完整重建。
//!
//! 并发语义：同一会话内「提交后的投影更新 + projection-cache 落盘」是串行的，并且只按
//! transcript 修订顺序叠加；被更晚提交越过的写入不会把旧值写回投影，也不会补发
//! `session/updated`。`metadata_projection_revision` 只是辅助水位（并发下允许重复），
//! 事实先后一律以 `transcript_revision` 为准。

use std::collections::HashMap;

use super::{
    DeleteSessionMetaParams, MetaError, MetaReceipt, MetaSnapshot, MetaValue, SetSessionMetaParams,
};
use crate::BoxFuture;
use crate::SessionId;
use crate::transcript::transcript::Revision;

/// session-meta 的业务接口，提供扩展元数据 KV 的读写与 projection-cache 重建。
pub trait SessionMetaApi: Send + Sync {
    /// 写入一项会话元数据。
    ///
    /// 流程固定为：读取当前投影取得旧值 → 内部 `pre/session-meta-change`（Allow/Modify/Reject）
    /// → 以最终值追加 `MetadataChanged` → 事件耐久提交成功 → 更新内存 cache 与 `session_meta`
    /// projection-cache → 内部 `change.post` → 对外发布一次 `session/updated`。
    /// # 参数
    /// - `params`：目标会话、写入方、字段名、值、幂等键与预期修订。
    /// # 返回值
    /// 成功返回 `MetaReceipt`；被 hook 拦截返回 `Rejected`（不落盘、不更新 cache、不发
    /// change.post / session.updated）；预期修订不符返回 `Stale`；事件提交失败返回 `Persist`；
    /// 会话已关闭或正在关闭返回 `NotActive`（许可在追加事实之前申请，因此没有落任何事件）。
    fn set_session_meta<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>>;

    /// 写入一项会话元数据，会话未在本进程打开时同样生效。
    ///
    /// 标签、归档这类编辑面向列表里的全部会话，其中包括服务重启后尚未加载的会话。这样的
    /// 会话没有活跃登记，[`Self::set_session_meta`] 会返回 `NotActive`；本方法改为不经活跃
    /// 登记直接提交：事实照常追加到转录、`change.pre` / `change.post` 照常触发、
    /// projection-cache 照常刷新，只是不在内存里保留该会话的投影。会话已打开时行为与
    /// [`Self::set_session_meta`] 完全相同。
    ///
    /// # 参数
    /// - `params`：同 [`Self::set_session_meta`]。
    /// # 返回值
    /// 成功返回 `MetaReceipt`；被 hook 拦截返回 `Rejected`；预期修订不符返回 `Stale`；事件
    /// 提交失败返回 `Persist`；会话正在关闭返回 `NotActive`（没有落任何事件）。
    ///
    /// 调用方须先确认会话存在。会话在本进程被删除后，转录层的删除屏障会拒绝后续追加，
    /// 已删除的会话不会因为一次离线写入重新出现。
    ///
    /// 默认实现等同于 [`Self::set_session_meta`]：不支持离线写入的实现保持只许活跃会话。
    fn set_session_meta_detached<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        self.set_session_meta(params)
    }

    /// 读取一项会话元数据。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `plugin_name`：写入方插件名。
    /// - `name`：字段名。
    /// # 返回值
    /// `Ok(Some(..))`：当前值；`Ok(None)`：字段不存在（未曾写入或被墓碑删除）；
    /// `Err(MetaError::Persist)`：投影不可读且无法从事件日志重建。
    ///
    /// 读取**不要求**会话活跃：已关闭的会话与从未在本进程打开过的会话都走只读路径，
    /// 返回持久化的投影值，但不安装内存投影、不写回 projection-cache。
    fn get_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
        plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>>;

    /// 读取会话的透明 KV 快照：`(plugin_name, name)` → 当前值。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// # 返回值
    /// `Ok`：完整快照，没有记录时为空映射；`Err(MetaError::Persist)`：投影不可读且无法重建。
    fn get_session_metas<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>>;

    /// 列出场景的批量读取：只返回 projection-cache 明确为干净的会话快照。
    ///
    /// 缓存正在落盘/重建、带未完成标记、行不存在或版本不可信时，该会话不出现在结果里，调用方
    /// 应按单会话 [`Self::get_session_metas`] 回退完整 reconcile；默认实现返回空映射，等价于全部回退。
    fn get_session_metas_cached_batch<'a>(
        &'a self,
        sessions: &'a [(SessionId, Revision)],
    ) -> BoxFuture<'a, Result<HashMap<SessionId, MetaSnapshot>, MetaError>> {
        let _ = sessions;
        Box::pin(async { Ok(HashMap::new()) })
    }

    /// 删除一项会话元数据：追加带删除标记的 `MetadataChanged` 墓碑事件并刷新 projection-cache。
    /// # 参数
    /// - `params`：目标会话、写入方、字段名、幂等键与预期修订。
    /// # 返回值
    /// 成功返回 `MetaReceipt`（`changed_entries` 里 `value` 为 `None`）；未命中时同样返回回执；
    /// 被 hook 拦截返回 `Rejected`，事件提交失败返回 `Persist`。
    /// 会话已关闭或正在关闭返回 `NotActive`（不追加墓碑事件）。
    fn delete_session_meta_key<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>>;

    /// 删除一项会话元数据，会话未在本进程打开时同样生效；口径同
    /// [`Self::set_session_meta_detached`]。
    ///
    /// 默认实现等同于 [`Self::delete_session_meta_key`]。
    fn delete_session_meta_key_detached<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        self.delete_session_meta_key(params)
    }

    /// 删除会话的全部元数据行与缓存。由 `session-archive` 在转录删除屏障之后协调调用；
    /// 本方法不追加墓碑事件（整会话删除的事实是转录本身）。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// # 返回值
    /// 成功返回 `Ok(())`；投影缓存删除失败返回 `Persist`。
    fn delete_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>>;
}
