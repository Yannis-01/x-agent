//! session-meta-title 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::session_meta::MetaError;
use crate::session::session_meta_title::TitleSource;
use std::path::PathBuf;

/// 标题通过 session-meta 存取与写入，门控经 pre/session-meta-change 执行。
pub trait SessionMetaTitleApi: Send + Sync {
    /// 读取会话标题。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// # 返回值
    /// 标题文本；未设置时返回 `None`，读取失败时返回 `MetaError`。
    fn get_title<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<String>, MetaError>>;

    /// 保存会话的自定义标题并记录修改来源：经 session-meta 的 `set_session_meta` 写入 `custom_title`，生效与 `session/updated` 推送在 change.post 处理器内完成。占位标题（如 "New session"、"untitled:"、空串）跳过落盘、仅更新缓存，且不阻止后续 AI 生成。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `title`：自定义标题。
    /// - `source`：修改来源：`User` 为 CLI/HTTP 手动设置，生效后后续 AI 生成被四重门控阻止覆盖；`Auto` 为系统自动生成，受门控检查，已有有效非占位标题时被拒绝。
    /// - `full_path`：跨会话写入时的转录文件路径覆写；`None` 时写入目标会话自身的转录。
    /// # 返回值
    /// 成功返回 `Ok(())`；被门控（change.pre waterfall）拒绝返回 `Rejected`，落盘失败返回 `Persist`。
    fn save_custom_title<'a>(
        &'a self,
        session_id: &'a SessionId,
        title: &'a str,
        source: TitleSource,
        full_path: Option<PathBuf>,
    ) -> BoxFuture<'a, Result<(), MetaError>>;

    /// 等待这个会话在途的标题生成结束，最多等待 `timeout`。
    ///
    /// 默认实现不等待，供不在后台生成标题的实现使用；后台生成的实现在生成结束时唤醒等待者。
    /// 到时限直接返回：只等待，不取消也不触发生成。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `timeout`：最长等待时限。
    fn wait_pending_title<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _timeout: std::time::Duration,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}
