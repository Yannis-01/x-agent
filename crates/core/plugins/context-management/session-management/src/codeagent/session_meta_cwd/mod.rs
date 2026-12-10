//! `session-meta-cwd` 插件：切换会话的工作目录（`cd`）。
//!
//! 只提供切换工作目录的能力（AR-CW-06）：工作目录是 session 自身的属性，当前值读写经 session 的
//! `get_cwd` / `change_cwd`，本插件不保存它；session-meta 里保留一份工作目录记录（`session-meta-cwd`
//! 的 `cwd` 字段），会话创建时与 `cd` 成功后写入。
//!
//! - `cd`：per-session 串行排队 → 目录校验（纯盘符规范化、同目录幂等）→ 转录 flush 与迁移 →
//!   `change_cwd` → 写入 session-meta → 发 `session/cwd_change`；迁移失败保持原目录。信任判断尚未
//!   接入，见 `TODO(trust-check)`。
//!
//! 消费的服务：`SessionService`、`TranscriptService`、`SessionMetaService`。
//! 发布的事件：`session/cwd_change`（`SessionCwdChangeEvent`，载荷
//! `{session_id, previous_directory, directory, trusted}`）。事件只陈述"工作目录已切换"，不针对任何
//! 消费方，由需要响应的插件自行订阅。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod session_meta_cwd;

pub use session_meta_cwd::{CwdClock, CwdEventSink, SessionMetaCwd, SystemClock};
