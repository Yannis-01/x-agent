//! `session` 插件的核心实现：会话注册表、生命周期、消息读写与修订仲裁、查询与检索。
//!
//! 消费的服务：`TranscriptService`（转录读写与落盘）、`SessionMetaService`（元数据读取）。
//! 发布的事件：`session.created`（**仅新建**登记完成；恢复不重发）、`session.state_restored`
//! （转录恢复后、SessionStart hook 之前）、`session.closed`（dispose 完成）；出口是
//! [`events::SessionEventSink`] 端口，由 Cordis 适配器转发到事件总线。
//! 订阅的事件：`session.activity_started` / `session.activity_stopped`（维护租约计数），
//! 空闲扫描任务按 `SessionConfig::idle_timeout` 回收无租约会话。
//!
//! 设计偏差：D3（`reset_messages` 固定 KeepIdentity）、D4（中段编辑 = 锚定前驱的
//! `RevertBoundary` + 重写后缀）、D5（`rewind_message` 无两阶段标记）。扩展元数据一律经
//! `SessionMetaApi::set_session_meta(session_id, plugin_name, name, value, operation_id, ..)`
//! 写入，写入方插件名随参数显式给出。`impl SessionApi for Session` 保持单张转发表——trait
//! 实现块只能有一处（E0119），各归属模块只提供固有方法。
//!
//! 锁序恒为「会话写锁 → 注册表锁」：注册表守卫绝不跨 `await`；写路径在步骤①和③双重拒绝
//! `disposed` 条目。已知限制：`change_cwd` 不与消息写序列化（只改内存上下文）；
//! `check_cross_project_resume` 在未登记会话上用 `futures_executor::block_on` 读取转录；一次
//! `append_message` 写多条消息时若中途失败，前面的消息已在转录上而视图不变（reopen 会重现）；
//! `create_session` 只在注册表层面拒绝已登记的 ID——为避免每次创建多一次转录读，它不探测
//! 「转录已存在但未登记」的 ID，此时 init 会追加到旧链尾，旧消息在 reopen 后仍可达。

pub mod codec;
pub mod config;
pub mod events;
pub(crate) mod export;
pub mod heartbeat;
pub mod ids;
mod lifecycle;
pub(crate) mod message_api;
pub mod message_log;
pub mod queries;
pub mod registry;
pub mod search;
mod session;

pub use session::{Clock, Random, Session};
