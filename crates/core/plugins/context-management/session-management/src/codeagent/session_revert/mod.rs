//! `session-revert` 插件的业务模块：回退编排、轮内检查点与两阶段标记。
//!
//! 设计见 `design/CodeAgentDesign/function_spec/内核/Core-Context/会话/详细设计-内核-上下文-会话管理.md`
//! 的 `sr.session-revert.rewind` 与 `sr.session-revert.intra-turn-checkpoint`：
//! - 回退先做 busy 短路：会话在 agent-runtime 里处于 `busy` / `requires_action` 时不做任何编排，
//!   只返回原会话响应；运行时服务缺席时按不忙继续；
//! - `both` / `code` 经 session-history 的 `revert_effects` 编排文件恢复，`conversation` 跳过文件
//!   恢复；回退边界与视图重建经 session 契约的 `rewind_message` 承接；
//! - `summarize` / `summarize_up_to` 转 compact 的区间压缩（`From` / `UpTo`），压缩提交后重新读取
//!   会话组装响应，不执行文件回退与边界写入；
//! - 非 summarize 的回退在返回前把回退前视图的累计用量追加为转录 `session-tokens-accumulated`
//!   条目（失败只 warn）：调用方据此把已花掉的 token 计入会话总量；
//! - 轮内检查点经 `checkpoint::CheckpointManager` 串行化、压缩期门控与截断点解析后转发
//!   session-history 的 `record_checkpoint` 分发各变更服务；engine Stop hook（Loop 的阶段事件）
//!   与 compact 的开始/结束事件由 Cordis 适配器订阅后转入本模块；
//! - `both` / `code` 会把锚点之后派发的子会话产出的文件变更一并回退（范围由
//!   [`SubagentScope`] 按子代理任务的 `created_at` 判定）：子代理跑在独立会话里、自己不会
//!   回退消息，父会话回退到锚点后它们改过的文件必须跟着撤销，否则会留下「上文已消失、
//!   文件已改」的脏工作区；
//! - 事件经 [`RevertEventPort`] 发布，生产侧映射到 Cordis 事件总线，测试可注入记录型实现。
//!
//! # 当前架构下的边界
//!
//! - TODO(session-revert): 两阶段回退（只追加 boundary、内存视图按 pending 标记过滤、下轮 prompt cleanup 才物理截断）
//!   需要 session 插件提供 boundary-only 入口；当前契约只有 `rewind_message`，它直接截断并重建
//!   视图，因此[`session_revert::SessionRevert`]保留 `pending_revert` 标记但物理截断仍由
//!   `rewind_message` 完成。逐条 `message/removed` 也由该视图重建路径发布，本插件不重复发布。
//! - TODO(session-revert): 首轮 `currentSessionTitle` / `FirstPrompt` / `LastPrompt` 的内存缓存清理属会话控制器侧
//!   （AR-SR-12），本插件只提供回退结果。
//! - TODO(session-revert): engine 轮收口排空积压（`awaitQueue`）属 engine 侧语义，检查点侧只保证串行与门控。

mod checkpoint;
mod events;
#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod session_revert;
mod subagents;
mod tokens;

pub use events::RevertEventPort;
pub use session_revert::SessionRevert;
pub use subagents::{ChildSession, MAX_SCOPE_DEPTH, SubagentScope};
