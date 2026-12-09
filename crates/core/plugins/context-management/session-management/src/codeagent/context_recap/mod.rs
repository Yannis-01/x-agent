//! `context-recap` 插件：`/recap` 会话回顾与自动离场摘要。
//!
//! 组件职责与设计口径见 `context_recap` 模块文档；对外暴露两部分：
//!
//! - 业务实现 [`ContextRecap`]：它实现 `ContextRecapApi`（`generate_recap`），并另外提供离场摘要
//!   处理器 [`ContextRecap::on_session_stop`]，以及 HTTP 层用的按会话单飞凭证
//!   [`ContextRecap::try_begin_recap`]（同会话同时仅一个回顾在途）；
//! - 配置端口 [`config`]：`autoRecapEnabled` 的字段声明与读取（含 [`config::AutoRecapGate`]）。
//!
//! # 未接线部分（如实记录）
//!
//! - `TODO(subagent)`：快路径与磁盘回退本应经 subagent 插件的单轮接口执行以复用主线程 prompt
//!   cache；本仓没有 subagent 插件，当前直连 `LlmRuntime`。
//! - `TODO(config-language)`：全局 language 在仓内没有对应配置契约字段，语言只能由调用方经
//!   `language_override` 给出（缺省中文），见 [`config`] 模块文档。

pub mod config;
#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod context_recap;

pub use config::{AutoRecapGate, FixedAutoRecap, WorkspaceAutoRecap};
pub use context_recap::{
    ContextRecap, NO_ENOUGH_MESSAGE, NO_TOOLS_PREAMBLE, NO_TOOLS_TRAILER, NOTHING_TO_RECAP,
    PLUGIN_NAME, PromptLanguage, RecapGuard, build_recap_messages,
};
