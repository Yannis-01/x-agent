//! `session-meta-title` 插件：`custom_title` / `ai_title` / `first_prompt` 三个标题字段的
//! schema、显示优先级与 AI 覆盖门控。
//!
//! 标题不是 `SessionHeader` 的字段，经 session-meta 的统一 KV 存取：事实是转录里的
//! `MetadataChanged` 事件，`session_meta` 表只是可重建投影，`session.updated` 由 session-meta
//! 在耐久提交后统一发布一次，本插件不重复推送。
//!
//! - 显示链：`custom_title`（占位降级）> `ai_title` > `first_prompt`，全空时调用方回退到
//!   [`DISPLAY_FALLBACK_TITLE`]。
//! - 占位标题（[`PLACEHOLDER_TITLE_PREFIXES`] 5 个前缀 + 空串/纯空白）跳过落盘，也不阻止
//!   后续 AI 生成。
//! - 用户命名优先：`TitleSource::Auto` 写入被拒绝，`ai_title` 的覆盖写在
//!   `session.meta.change.pre` waterfall 上被拦截；AI 候选在落盘前做终点复查（门控④）。
//!
//! 消费的服务：`SessionMetaService`。
//! 订阅的事件：`session.meta.change.pre`（waterfall，守护 AI 标题）。
//!
//! 待接入（依赖尚未开发的 agentloop 与模型插件）：
//! - 订阅 `session.turn_started` 驱动标题生成，事件点由 agentloop 在轮次开始时发布；
//! - small-fast 小模型调用、1000 字符描述截断（多消息取尾部、单条取头部）、3-7 词提示词与
//!   斜杠命令透传；
//! - pending 生成追踪与 `delete_session` 删除前的 flush（≤5s，超时放弃不阻塞删除）。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod session_meta_title;

pub use session_meta_title::{
    AI_TITLE, CUSTOM_TITLE, DISPLAY_FALLBACK_TITLE, FIRST_PROMPT, GenerationGate,
    PLACEHOLDER_TITLE_PREFIXES, PLUGIN_NAME, SessionMetaTitle, TitleField,
};
