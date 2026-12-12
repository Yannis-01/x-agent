//! mcp 插件的契约：MCP 服务器的配置、状态、工具，以及进程内 Service 槽。
//!
//! 这里回答“有哪些 MCP 服务器、它们连接了没有、提供了哪些工具、怎样调用
//! 一个工具”。配置的加载与合并、连接的建立与回收、把工具登记进工具运行时，
//! 都由 mcp 插件提供。
//!
//! 与 `subagent-management-contracts` 同理，这是业务插件契约：提供方和直接
//! 消费方都在 Core 仓内，因此放在 Core 仓、紧邻插件。HTTP 使用的传输 DTO
//! 不在这里，见 `extension-management-contracts` 的 `mcp` 模块。启动 stdio
//! 服务器的端口在 `stdio` 模块，由宿主在装配时提供实现。供声明式 Hook 使用的挂点在
//! `hooks` 模块，对外发布的问询事件在 `events` 模块。

pub mod config;
pub mod error;
pub mod events;
pub mod hooks;
pub mod services;
pub mod status;
pub mod stdio;

pub use config::*;
pub use error::{McpError, McpErrorKind};
pub use events::*;
pub use hooks::*;
pub use services::*;
pub use status::*;
pub use stdio::*;
