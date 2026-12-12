//! 项目级输入历史：`<config_home>/history.jsonl` 的存储与选取。
//!
//! 本模块不接触 HTTP 与 Cordis 生命周期，只提供 [`PromptHistory`]：
//! [`PromptHistory::record`] 追加一条输入，[`PromptHistory::recent`] 按项目目录取回最近的输入。
//! `session.history` 契约的对内实现见 [`crate::api::history`]。

mod store;

pub use store::{DEFAULT_LIMIT, HistoryEntry, MAX_LIMIT, PromptHistory};
