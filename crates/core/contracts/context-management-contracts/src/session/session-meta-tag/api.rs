//! session-meta-tag 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::session_meta::MetaError;

/// 标签通过 session-meta 存取与写入，保留字门控经 pre/session-meta-change 执行。
pub trait SessionMetaTagApi: Send + Sync {
    /// 读取会话当前的有效标签。
    ///
    /// 口径与会话查询一致：全部元数据按字段名展开后取 `tag`，因此旧转录投影出的标签同样可读。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// # 返回值
    /// 标签文本；没有标签时返回 `None`，投影不可读且无法重建时返回 `MetaError::Persist`。
    fn get_tag<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<String>, MetaError>>;

    /// 设置或移除会话的自定义标签。
    ///
    /// 写入前规范化并校验：去掉开头的 `#` 与首尾空白，拒绝空值、控制字符、超过 64 个码点的值
    /// 以及保留字。会话已归档时拒绝写入，归档只能经 [`Self::set_archived`] 解除。传入 `None`
    /// 或校验后为空的值表示移除标签。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `tag`：新的标签文本；`None` 表示移除。
    /// # 返回值
    /// 成功返回 `Ok(())`；校验未通过或会话已归档返回 `Rejected`，事实事件写入失败返回
    /// `Persist`，会话未打开或正在关闭返回 `NotActive`。
    fn set_tag<'a>(
        &'a self,
        session_id: &'a SessionId,
        tag: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), MetaError>>;

    /// 归档或取消归档会话。
    ///
    /// 归档把有效标签写成保留字 `archived`，这是该保留字唯一的写入通道；取消归档只在有效
    /// 标签为 `archived` 时清除标签，否则不做任何事。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `archived`：`true` 归档，`false` 取消归档。
    /// # 返回值
    /// 成功返回 `Ok(())`；事实事件写入失败返回 `Persist`，会话未打开或正在关闭返回
    /// `NotActive`。
    fn set_archived<'a>(
        &'a self,
        session_id: &'a SessionId,
        archived: bool,
    ) -> BoxFuture<'a, Result<(), MetaError>>;
}
