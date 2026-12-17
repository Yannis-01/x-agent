//! 执行计划与目标闭环插件：goal 的状态迁移、持久化、用量核算、续推判断与评估。
//!
//! 本 crate 目前交付插件身份、Cordis 适配入口与 [`goal`]：
//!
//! - [`plugin::ExecutionPlansConfig`] 是宿主挂载本插件时需要的配置；插件把两个目标工具注册到
//!   工具授权域的根作用域下，并在代次退出时撤回它们、清空 goal 的进程内状态。
//!
//! - 目标在会话内的状态迁移是一个纯函数（[`goal::state`]）；[`goal::service::GoalService`] 在它
//!   之上提供业务接口，把目标保存在会话元数据里；
//! - [`goal::accounting`] 判断累计用量与预算的关系；[`goal::continuation`] 在一次 Run 结束后判断
//!   是否续推，并把这两件事接到 Runtime 的事件上：每个 Turn 结束后核算用量，每次 Run 结算后
//!   决定是否开启下一次 Run；
//! - [`goal::evaluation`] 是评估器与暂停验证器：模型声明了完成，或者请求了暂停时，由一次旁路的
//!   模型调用给出结论，续推监听器据此更新目标；
//! - [`goal::tools`] 是模型可用的两个工具：查看目标，声明完成或请求暂停；
//! - [`goal::visibility`] 决定这两个工具在哪些会话里对模型可见：子代理会话里，组装模型请求之前把它们从
//!   工具名单里去掉；
//! - [`goal::prompt`]、[`goal::evidence`] 与 [`goal::format`] 是三个只做文本转换的模块：分别生成
//!   续推消息的正文、评估器阅读的证据，以及显示给用户的状态文本；
//! - [`goal::command`] 是 `/goal` 斜杠命令，[`goal::http`] 是目标接口
//!   `POST /api/v2/session/{session_id}/goal`：两条入口做的是同一组操作，都调用
//!   [`goal::service::GoalService`]；创建、确认替换、恢复目标，或者让预算触顶的目标继续时，由业务
//!   接口向 Runtime 提交目标的第一条输入；
//! - [`goal::events`] 在每次目标写入成功之后发布目标更新事件 `session.goal.updated`。
//!
//! goal 的源码在 `execution-and-scheduling/goal/` 目录下，通过模块路径挂进本 crate；它不是
//! 独立的 crate。本插件的测试入口是 `tests/goal_state.rs`、`tests/goal_store.rs`、
//! `tests/goal_service.rs`、`tests/goal_wire.rs`、`tests/goal_prompt.rs`、`tests/goal_evidence.rs`、
//! `tests/goal_format.rs`、`tests/goal_accounting.rs`、`tests/goal_continuation.rs`、
//! `tests/goal_evaluation.rs`、`tests/goal_model_text.rs`、`tests/goal_tools.rs`、
//! `tests/goal_visibility.rs`、`tests/goal_command.rs`、`tests/goal_http.rs` 和 `tests/plugin.rs`。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod descriptor;
#[path = "../../goal/src/mod.rs"]
pub mod goal;
pub mod plugin;
#[path = "../../workflow/src/mod.rs"]
pub mod workflow;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{ExecutionPlansConfig, ExecutionPlansPlugin, Factory, WorkflowAssembly};

/// goal 相关日志的统一 target。
///
/// 该 target 由宿主观测性层识别，日志只记录固定事件名和分类字段，不包含目标文本、证据或模型输出。
pub const LOG_TARGET: &str = "codeagent_execution_goal";
