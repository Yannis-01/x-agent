//! `session-meta-tag` 插件：会话标签的唯一归属。
//!
//! 标签经 session-meta 的统一 KV 存取：事实是转录里的 `MetadataChanged` 事件，
//! `session/updated` 由 session-meta 在耐久提交后统一发布一次，本插件不重复推送。
//!
//! - 校验：去掉开头的 `#` 与首尾空白，拒绝控制字符、超过 64 个码点的值与保留字
//!   （`archived`、`all`）；规范化后为空的值与 `null` 一样表示移除。
//! - 归档通道：归档就是把有效标签写成保留字 `archived`，这是该保留字唯一的写入通道。
//! - 门控：`pre/session-meta-change` waterfall 上拦截其他写入方写到 `tag` 的非法值。
//!
//! 消费的服务：`SessionMetaService`。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod session_meta_tag;

pub use session_meta_tag::{SessionMetaTag, normalize_tag};
