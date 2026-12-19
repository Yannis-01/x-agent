//! `session-meta` 插件：无 schema 的扩展元数据 KV 与可重建的 projection-cache。
//!
//! 元数据事实由转录里的 `MetadataChanged` 事件保存；`session_meta` 表与每会话内存投影都是
//! cache：读取优先命中内存投影，落后时从 checkpoint 之后补 replay，缺失、版本不兼容或不可信
//! 时从事件日志完整重建。本插件不拥有 `SessionHeader`，不声明标题、cwd、worktree、tag 等
//! 业务字段，也不解析扩展值的语义——字段 schema 归写入方插件，经内部
//! `pre/session-meta-change` hook 表达。
//!
//! 消费的服务：`TranscriptService`（追加 `MetadataChanged`、读取事件）。
//! 对外公共事件：`session/updated`（每次耐久提交后发布一次）。
//! 内部 hook：`session-meta/create` / `pre/session-meta-change` / `post/session-meta-change` /
//! `session-meta/resume`，不作为公共事件协议。
//! 订阅的事件：`session/created`（**仅新建**时触发 create hook）、`session/state-restored`
//! （校验 cache 并补 replay/重建，不重跑初值 hook）、`session/next/closed`（在会话写锁内标记关闭
//! 并清理内存投影）。
//!
//! 已知限制：
//! - `operation_id` 的跨进程幂等取决于转录后端（JSONL 仅进程内幂等，SQLite 经唯一索引跨重启）；
//! - projection-cache 行没有校验和：**可信 cache 命中时不会自动 replay**，所以被外部改写成合法
//!   JSON、但 `transcript_revision` / `projection_version` 未变的行无法被发现；只有在强制失效
//!   （删除缓存行、提升 `projection_version` 或整表重建）后才会从事件日志恢复；
//! - `metadata_projection_revision` 只是辅助水位：并发写入下可能重复或跳跃，不保证严格递增或
//!   与事件一一对应；排序、冲突判定与"是否追平"一律以 transcript 修订为准；
//! - 同一进程内用 per-session 写锁串行化「提交后的投影更新 + 表落盘」，并用事务内水位校验
//!   拒绝较旧的快照；跨进程共享同一个 SQLite 文件只保证「较旧快照不覆盖较新行」，
//!   更高的协调（例如多写者同时重建）仍然不做，缓存最终以事件日志为准。
//! - 关闭标记按会话保留到该会话被重新创建/恢复：关闭清理与提交共用一把锁，但一次提交在
//!   append 与 commit_cache 之间并不持锁，必须靠标记拒绝"关闭后才落锁"的写入，因此标记不能
//!   随锁槽位一起回收。代价是每个曾关闭的会话保留一个极小的槽位。

pub mod config;
pub mod events;
pub mod projection;
pub mod session_info;
#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
pub mod session_meta;
pub mod store;

pub use config::SessionMetaConfig;
pub use events::MetaEventPort;
pub use session_meta::{MetaCheckpoint, SessionMeta};
pub use store::{MetaRow, MetaStore, SqliteMetaStore};

/// 创建会话请求 `metadata` 的通用写入方插件名。
///
/// 按字段名排序展开时位于各业务插件名前，系统写入的同名字段优先于创建请求里的通用元数据。
pub const SESSION_METADATA_PLUGIN: &str = "session";

/// 把 `(plugin_name, name)` 快照按字段名展开：写入方名按字典序展开，同名时后者覆盖前者。
///
/// 会话查询（列表/详情/导出/检索）只需要字段名到值的映射；需要区分写入方的调用方应直接使用
/// `SessionMetaApi::get_session_meta(session_id, plugin_name, name)`。
pub fn flatten_by_name(
    snapshot: context_management_contracts::session::session_meta::MetaSnapshot,
) -> std::collections::HashMap<String, context_management_contracts::session::session_meta::MetaValue>
{
    let mut pairs: Vec<_> = snapshot.into_iter().collect();
    pairs.sort_by(|left, right| left.0.cmp(&right.0));
    pairs
        .into_iter()
        .map(|((_plugin, name), value)| (name, value))
        .collect()
}
