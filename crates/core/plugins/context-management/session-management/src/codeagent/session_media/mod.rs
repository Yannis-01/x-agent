//! `session-media` 组件：会话媒体的落盘、空间策略与内存缓存。
//!
//! - 统一 URI `session-media://<sid>/<type>/<id>`，会话数据目录沿用转录后端布局。
//! - 媒体文件内容就是原始载荷；元数据来自文件名与文件系统元数据。
//! - 空间策略按 `(type, subtype)` 配置上限，跨会话按最旧优先移除。
//! - 内存缓存按 `(type, subtype)` 分桶，`load_media` 入缓存，`load_media_with_cache` 只读缓存。

pub mod cache;
pub mod path;
#[allow(clippy::module_inception, reason = "组件模块与所属子域同名")]
pub mod session_media;
pub mod space;

pub use session_media::{SessionMedia, SessionMediaWriter};

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_media/tests.rs"]
mod tests;
