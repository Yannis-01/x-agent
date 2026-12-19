//! `context-btw` 组件：单轮无工具旁路提问（`sr.session-btw.side-question`）。
//!
//! 用户在主对话运行中经 `/also`（UI 别名 `/btw`）或 `POST /api/v2/session/{id}/side-question`
//! 发起旁路提问：用主对话的提示前缀缓存作答，回答不进入主对话历史与共享缓存，主对话不被打断。
//!
//! # 分层
//!
//! | 模块 | 职责 |
//! | --- | --- |
//! | `prompt` | 双锚定指令（AR-BTW-03）与问题预处理 |
//! | `request` | 进行中消息剥离（AR-BTW-02）、`AdapterCall` 构造（AR-BTW-04/05）、回复解包与用量映射 |
//! | `runner` | 装配（模型、请求上下文）与一次模型往返的判别 |
//! | `cache` | 会话级旁路缓存（`sideQuestionCache`：同一问题恢复上次结果，不重发请求） |
//! | `use_count` | 命令预处理的 `btwUseCount` 计数（用户级全局配置） |
//!
//! [`ContextBtw`] 在调用时经 Cordis 代次解析服务，因此可以跨 apply 代次长期持有；服务缺席按
//! 能力降级（模型缺席 → 无回复，上下文缺席 → 会话不可用），插件本身照常激活。
//!
//! # 已知差距（不在本次实现范围内，逐项以 TODO 标注）
//!
//! - `TODO(subagent)`：设计稿要求经 subagent 插件 `runForkedAgent` 发送旁路请求，复用主线程
//!   stop-hooks 保存的缓存安全参数快照（`getLastCacheSafeParams`）。本仓 subagent 插件没有该
//!   入口，按用户明确指示先直连 v2 模型服务 `LlmRuntimeService`；subagent 落地后替换
//!   [`ContextBtw`] 的调用边，保留 [`ContextBtwApi`](context_management_contracts::context::context_btw::ContextBtwApi)
//!   边界，调用方与测试不受影响。
//! - `TODO(ar-btw-05)`：设计稿要求 thinkingConfig 继承主线程（它是 API cache key 的一部分），
//!   `RequestContext` 不携带思考配置，本插件不设置 `thinking`，按「不覆盖」处理；宿主默认与
//!   主线程不同时缓存键会失配，届时需要上下文契约补上该字段。
//! - 设计稿的 `sideQuestionCache` 在插件实例内实现为会话级缓存：同一会话的同一问题直接返回上次
//!   结果（对应 `sr.session-btw.side-question.006` 的「组件重挂载恢复响应、不重发请求」），换问题
//!   覆盖该会话条目（对应 `prepare_btw_call` 的「清缓存」）；设计未定义 TTL 与容量，这里不引入。
//! - `prepare_btw_call` 已落契约（`ContextBtwApi`）：计数与清缓存由本插件实现；参数校验受
//!   `BLOCKED(design)` 限制——3.1.6.6 的签名只带 `session_id`，拿不到待校验的提问文本，
//!   空问题判定仍由业务层/端点按 [`prepare_question`] 完成，用法提示常量 [`USAGE_HINT`]
//!   保留给命令层复用。
//! - `TODO(session-activity)`：设计稿在成功往返后 `touchSessionActivity`，`SessionApi` 没有该
//!   端口；旁路不改会话状态，本次不发布 `session/activity-*` 事件。
//! - `TODO(usage)`：`ModelUsage` 不区分缓存写入，契约的 `cache_creation_input_tokens` 恒 0。

pub mod cache;
mod prompt;
mod request;
mod runner;
pub mod use_count;

pub use cache::SideQuestionCache;
pub use prompt::{SIDE_QUESTION_PREAMBLE, USAGE_HINT, anchored_question, prepare_question};
pub use request::{
    QUERY_SOURCE, REPLY_TOOL_ATTEMPT, ReplyExtract, extract_reply, side_question_call,
    strip_in_progress_assistant, to_normalized_token_usage,
};
pub use runner::{BtwFailure, ContextBtw, LOG_TARGET, PLUGIN_NAME, SIDE_QUESTION_TIMEOUT};
pub use use_count::{BtwUseCount, REGISTRANT, USE_COUNT_KEY, use_count_registration};
