//! `session-media` 组件：会话媒体的落盘、索引、空间策略与内存缓存。
//!
//! - 统一路径 `//<sid>/<type>/<id>`，会话数据目录沿用转录后端布局。
//! - 每会话 `<session-data-dir>/media/index.json` 记录元数据，丢失时从文件重建。
//! - 空间策略按 `(type, subtype)` 配置上限，跨会话按最旧优先移除。
//! - 内存缓存按 `(type, subtype)` 分桶，`load_media` 入缓存，`load_media_with_cache` 只读缓存。

pub mod cache;
pub mod index;
pub mod path;
#[allow(clippy::module_inception, reason = "组件模块与所属子域同名")]
pub mod session_media;
pub mod space;

pub use session_media::SessionMedia;

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_media/tests.rs"]
mod tests;
