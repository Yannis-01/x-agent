//! Workflow 子系统：把编排固化成一段受约束的纯 JavaScript 脚本。
//!
//! 本模块承接 Workflow 的静态与运行期能力：脚本发现、合同校验、运行状态与产物、
//! 受理、Boa 执行沙箱、准入配额、控制动作、续跑与查询视图。
//!
//! 与 `goal` 模块并列挂在 `codeagent-plugin-execution-plans` crate 下：
//! 源码在 `execution-and-scheduling/workflow/`，不是独立 crate。

pub mod acceptance;
pub mod admission;
pub mod contract;
pub mod control;
pub mod discovery;
pub mod execute;
pub mod gate;
pub mod http;
pub mod journal;
pub mod layout;
pub mod nested;
pub mod progress;
pub mod resume;
pub mod run;
pub mod runner;
pub mod schema;
pub mod service;
pub mod snapshot;
pub mod subagent_dispatch;
pub mod task_registry;
pub mod tool;
pub mod views;
