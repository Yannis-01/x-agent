//! session-fork 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::session_fork::ForkError;
use crate::session::{MessageAnchor, SessionResponse};

/// session-fork 的业务接口，提供会话分叉与子会话查询。
pub trait SessionForkApi: Send + Sync {
    /// 从源会话分叉出新会话：流式读取源转录，仅复制可达消息并重写身份（会话 ID、parent 链、溯源），写新转录后同步注册，源会话不受影响。
    /// # 参数
    /// - `session_id`：被分叉的源会话 ID。
    /// - `at_anchor`：分叉目标消息锚点，按消息 ID 或转录 UUID 定位（uuid 优先）；`None` 时在最新消息处分叉，指定时截断到该消息处。
    /// - `custom_title`：新会话的自定义标题，仅透传给新会话元数据登记（fork 不做标题派生）；`None` 时不登记，由 session-meta 域的标题机制补全。
    /// - `full`：`true` 时指示 transcript 跳过死分支剔除、保留完整消息链；`None` 或 `false` 时仅复制可达消息。
    /// - `disable_persistence`：`true` 时新会话只存在于进程内存（不写转录、关闭即消失，只能复制模型
    ///   视图）；`false` 时按原形态落盘。旧端口只有 clone 语义，因此没有分支形态的冲突。
    /// # 返回值
    /// 新建的子会话 ID（已同步注册，可立即使用）。源会话不存在返回 `SessionNotFound`，锚点不存在返回 `AnchorNotFound`，源转录为空或无可达消息返回 `InvalidInput`（不产生分叉文件）。
    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        at_anchor: Option<MessageAnchor>,
        custom_title: Option<String>,
        full: Option<bool>,
        disable_persistence: bool,
    ) -> BoxFuture<'a, Result<SessionId, ForkError>>;

    /// 列出以该会话为父会话的下级会话（`parent_id == session_id`）：含 fork 分叉会话、子 agent 会话及 `/clear` 设置的前身会话。
    /// # 参数
    /// - `session_id`：父会话 ID。
    /// # 返回值
    /// 下级会话列表。父会话不存在时返回 `SessionNotFound`。
    fn list_children<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SessionResponse>, ForkError>>;
}
