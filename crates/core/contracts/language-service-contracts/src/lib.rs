//! 语言服务宿主的契约：`LSP` 工具消费的能力接口、启动语言服务器进程的端口，
//! 以及服务器定义的线格式。
//!
//! 与 `mcp-contracts` 同理，这是业务插件契约：提供方（语言服务宿主）和直接
//! 消费方（`tool_lsp`）都在 Core 仓内。两者只依赖这里，互不依赖对方的实现。
//! 启动服务器进程的端口在 `stdio` 模块，由装配层提供实现。

pub mod definition;
pub mod events;
pub mod language;
pub mod stdio;

pub use definition::*;
pub use events::*;
pub use language::*;
pub use stdio::*;
