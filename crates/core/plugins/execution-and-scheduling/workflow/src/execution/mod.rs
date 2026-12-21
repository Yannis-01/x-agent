//! 执行层：Boa 沙箱与脚本原语。
//!
//! - [`sandbox`](execution::sandbox)：上下文、事件循环、`agent`/`parallel`/`phase` 等原语；
//! - [`admission`](execution::admission)：运行级配额与并发；
//! - [`schema`](execution::schema)：结构化返回的最小 Schema 校验；
//! - [`nested`](execution::nested)：文件型 `subWorkflow` 端口。

pub mod admission;
pub mod nested;
pub mod sandbox;
pub mod schema;
