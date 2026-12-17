//! skill、command 和 slash-command 三个业务插件的契约。
//!
//! 分为两组，每组再拆成领域部分（纯类型和 trait，不依赖 Cordis）和
//! Service 槽（其他插件查找的类型）：
//!
//! | 组 | 领域 | Service 槽 |
//! |---|---|---|
//! | 技能与命令 | [`extensions`] | [`extensions_services`] |
//! | 斜杠命令 | [`slash_command`] | [`slash_command_services`] |
//!
//! 这些是业务插件契约：只有 `tools-and-extensions/` 下的 skill、command、
//! slash 插件以及对外暴露它们的 bootstrap handler 提供或消费它们，因此放在
//! Core 仓、紧邻各自的插件，而不进入 CodeAgentContracts 仓。

pub mod extensions;
pub mod extensions_services;
pub mod slash_command;
pub mod slash_command_services;
pub mod turn_submission;

pub use extensions::*;
pub use extensions_services::*;
pub use slash_command::*;
pub use slash_command_services::*;
pub use turn_submission::*;

/// 命令定义的钩子接入点：挂点两侧的类型，以及把钩子返回的清单解释成修改的规则。
pub mod command_hooks;

/// 技能和命令的文件头里的钩子：整理成登记，并登记到加载它的会话上。
pub mod frontmatter_hooks;

/// 技能和命令正文里的内联命令：找出命令、执行并替换为输出。
pub mod inline_shell;

/// `context: fork`：把正文交给子代理执行，并把结果送回会话。
pub mod subtask;
/// 技能和命令执行期间对模型的工具限制，对应文件头的 `disallowed-tools`。
pub mod tool_policy;

pub use command_hooks::*;
pub use frontmatter_hooks::*;
pub use inline_shell::*;
pub use subtask::*;
pub use tool_policy::*;
