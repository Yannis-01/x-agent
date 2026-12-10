//! 执行计划与目标闭环插件：goal 的状态迁移、持久化、用量核算、续推判断与评估。
//!
//! 本 crate 目前交付插件身份、Cordis 适配入口与 [`goal::state`]：目标在会话内的状态迁移是一个
//! 纯函数，输入当前目标和一个操作，输出新的目标或一个拒绝理由。持久化、续推判断、评估与两个
//! 模型工具随后续模块加入。
//!
//! goal 的源码在 `execution-and-scheduling/goal/` 目录下，通过模块路径挂进本 crate；它不是
//! 独立的 crate。本插件的测试入口是 `tests/goal_state.rs`。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod descriptor;
#[path = "../../goal/src/mod.rs"]
pub mod goal;
pub mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{ExecutionPlansPlugin, Factory};
