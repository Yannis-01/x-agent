//! 文件型子代理定义插件。
//!
//! 本插件只负责子代理的**定义**：发现、解析、合并、查询，以及对本地定义文件的
//! 创建、修改和删除。它发布 `codeagent.subagent.catalog`，回答“有哪些子代理、
//! 每个子代理的定义是什么”。
//!
//! 派发和执行子代理、按定义裁剪工具、应用权限模式与模型覆盖、嵌套与并发控制、
//! 任务状态与恢复，都不在本插件内。这些由消费定义的 agent 循环侧负责；依赖
//! 方向是单向的，本插件不依赖 agent 运行时，也不注册工具或触碰会话。

mod analyze_details;
mod builtin;
mod catalog;
mod definition;
mod edit;
mod env_access;
mod http;
mod plugin;
mod reload;

pub use builtin::{BuiltinAgentProvider, BuiltinConfig};
pub use catalog::{AgentCatalog, FileSystemAgentProvider, SubagentConfig};
pub use http::HTTP_ROUTES;
pub use plugin::SubagentManagementPlugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
