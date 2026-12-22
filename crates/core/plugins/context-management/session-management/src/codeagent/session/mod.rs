//! `session` 插件的核心实现：会话注册表、生命周期、消息读写与修订仲裁、查询与检索。
//!
//! 消费的服务：`TranscriptService`（转录读写与落盘）、`SessionMetaService`（元数据读取）。
//! 发布的事件：`session/created`（**仅新建**登记完成；恢复不重发）、`session/state-restored`
//! （转录恢复后、SessionStart hook 之前）、`session/next/closed`（dispose 完成）、
//! `session/next/deleted`（删除完成）、
//! `message/created`（追加成功的消息，每条一次）与 `message/removed`（被删除或回退移除的
//! 消息，每条一次）；出口是
//! [`events::SessionEventSink`] 端口，由 Cordis 适配器转发到事件总线。登记进注册表的会话
//! 只在显式关闭或销毁时移除，进程不做空闲回收。
//!
//! 设计偏差：D3（`reset_messages` 固定 KeepIdentity）、D4（中段编辑 = 锚定前驱的
//! `RevertBoundary` + 重写后缀）、D5（`rewind_message` 无两阶段标记）。扩展元数据一律经
//! `SessionMetaApi::set_session_meta(session_id, plugin_name, name, value, operation_id, ..)`
//! 写入，写入方插件名随参数显式给出。`impl SessionApi for Session` 保持单张转发表——trait
//! 实现块只能有一处（E0119），各归属模块只提供固有方法。
//!
//! 锁序恒为「会话写锁 → 注册表锁」：注册表守卫绝不跨 `await`；写路径在步骤①和③双重拒绝
//! `disposed` 条目。已知限制：`change_cwd` 不与消息写序列化（只改内存上下文）；
//! `create_session` 接收的 cwd 先解析成真实绝对路径（`~` 展开、符号链接与 `..` 归一、Windows
//! verbatim 前缀去掉）再登记，`open_session` 的 cwd 覆写与 `change_cwd` 不做这一步；
//! `check_cross_project_resume` 在未登记会话上用 `futures_executor::block_on` 读取转录；一次
//! `append_message` 写多条消息时若中途失败，前面的消息已在转录上而视图不变（reopen 会重现）；
//! `create_session` 只在注册表层面拒绝已登记的 ID——为避免每次创建多一次转录读，它不探测
//! 「转录已存在但未登记」的 ID，此时 init 会追加到旧链尾，旧消息在 reopen 后仍可达。

pub mod codec;
pub mod config;
mod create;
pub(crate) mod display;
pub mod events;
mod fork;
pub mod fork_origin;
pub mod ids;
mod lifecycle;
mod list_filter;
pub(crate) mod message_api;
pub(crate) mod message_store;
pub(crate) mod pre_compact;
pub mod queries;
pub mod registry;
pub mod replay;
mod restore;
mod restore_prep;
pub mod search;
mod session;
pub mod view;
pub mod view_log;
mod worktrees;

pub use session::{Clock, Random, Session};
