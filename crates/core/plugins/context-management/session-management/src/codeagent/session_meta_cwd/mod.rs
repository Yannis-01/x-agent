//! `session-meta-cwd` 插件：切换会话的工作目录（`cd`）。
//!
//! 只提供切换工作目录的能力（AR-CW-06）：工作目录是 session 自身的属性，当前值读写经 session 的
//! `get_cwd` / `change_cwd`，本插件不保存它；session-meta 里保留一份工作目录记录（`session-meta-cwd`
//! 的 `cwd` 字段），会话创建时与 `cd` 成功后写入。
//!
//! - `cd`：per-session 串行排队 → 目录校验（纯盘符规范化、同目录幂等）→ 信任判断（AR-CW-04：
//!   显式 `trust=false` 且未受信任时返回 `NotTrusted`，`trust=true` 登记信任，缺省不拦截）→
//!   转录 flush 与迁移 →
//!   `change_cwd` → 写入 session-meta → 改绑事件作用域 → 发 `session/cwd_change`；迁移失败保持
//!   原目录；写入 session-meta 失败或作用域改绑失败时回滚目录、转录与元数据并让 `cd` 返回错误。
//!
//! 消费的服务：`SessionService`、`TranscriptService`、`SessionMetaService`；目标目录的信任读写
//! 取自 `workspace_management` 的 `WorkspaceService`（经
//! [`DirectoryTrust`](crate::codeagent::workspace_trust::DirectoryTrust) 端口使用），它缺席或查询
//! 失败时按未受信任处理。
//! 发布的事件：`session/cwd_change`（`SessionCwdChangeEvent`，载荷
//! `{session_id, kind, previous_directory, directory, trusted}`，`kind` 区分 `cd` 的真实会话目录变化
//! 与 Worktree 的运行时目录变化）。事件只陈述"工作目录已切换"，不针对任何
//! 消费方，由需要响应的插件自行订阅；需要返回前完成的业务方订阅同步的
//! `session/cwd_change_sync`（`SessionCwdChangeSyncEvent`），由 `cd` 以 `parallel` 等待。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod session_meta_cwd;

pub use session_meta_cwd::{
    CWD_FIELD, CwdClock, CwdEventSink, CwdScopeSwitch, PLUGIN_NAME, SessionMetaCwd, SystemClock,
};
