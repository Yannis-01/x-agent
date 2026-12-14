//! 区间压缩插件：`range-compress` 工具、消息 id 标签与 guidance 段。
//!
//! 组成：
//! - `config`：用户设置项与进程级开关（`compressRangeEnabled`）；
//! - `state`：per-session `msg-N` ↔ 消息标识的引用状态；
//! - `message_id`：在模型消息尾部注入 `<message-id>msg-N</message-id>`；
//! - `compress`：`range-compress` 工具，把模型给出的区间一次性替换成摘要消息；
//! - `guidance`：向 `context-prompt` 注册的系统提示词说明段。
//!
//! 挂载时发布 `CompactRangeService`；各项能力都经反向注册（消息适配器登记表、系统提示词段落、
//! 工具运行时）接入，`context` 不依赖本插件。

pub(crate) mod compress;
pub mod config;
pub(crate) mod guidance;
pub(crate) mod message_id;
pub(crate) mod state;

pub(crate) use compress::CompactRange;
pub use config::CompactRangeConfig;
