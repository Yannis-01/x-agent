//! goal（目标闭环）：用户给出目标后，模型被自动续推，直到目标达成、被暂停或预算用完。
//!
//! 本模块是 goal 源码的入口。goal 的源码在 `execution-and-scheduling/goal/` 目录下，
//! 通过模块路径挂进 `codeagent-plugin-execution-plans` crate。
//!
//! - [`state`]：目标的状态迁移，一个纯函数。
//! - [`clock`]：取“现在”的途径。
//! - [`store`]：目标与待替换记录在会话元数据里的读写。
//! - [`accounting`]：从用量取 token 数，判断累计用量与预算的关系。
//! - [`wire`]：目标的对外格式，以及从目标文本推断检查点策略。
//! - [`service`]：业务接口，负责校验、状态迁移、用量核算和写入。
//! - [`prompt`]：续推消息的正文，以及把目标文本当作不可信数据包装。
//! - [`continuation`]：一次 Run 结束后是否续推的判断，以及接在 Runtime 事件上的两个监听器。
//! - [`evidence`]：把这次 Run 的会话消息渲染成评估器阅读的证据。
//! - [`model_text`]：调用模型服务得到一段文本，供评估器和暂停验证器使用。
//! - [`evaluation`]：评估器与暂停验证器，以及把它们的结论应用到目标上的纯函数。
//! - [`tools`]：模型可用的两个工具，查看目标和声明完成或请求暂停。
//! - [`visibility`]：两个目标工具的可见性。子代理会话里，监听器在组装模型请求之前把它们从工具名单里
//!   去掉。
//! - [`format`]：`/goal` 查询时显示的状态文本，以及替换目标之前的确认提示。

pub mod accounting;
pub mod clock;
pub mod continuation;
pub mod evaluation;
pub mod evidence;
pub mod format;
pub mod model_text;
pub mod prompt;
pub mod service;
pub mod state;
pub mod store;
pub mod tools;
pub mod visibility;
pub mod wire;
