//! goal（目标闭环）：用户给出目标后，模型被自动续推，直到目标达成、被暂停或预算用完。
//!
//! 本模块是 goal 源码的入口。goal 的源码在 `execution-and-scheduling/goal/` 目录下，
//! 通过模块路径挂进 `codeagent-plugin-execution-plans` crate。

pub mod state;
