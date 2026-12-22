//! `session-meta-title` 插件：`custom_title` / `ai_title` / `first_prompt` 三个标题字段的
//! schema、显示优先级、AI 标题生成与 AI 覆盖门控。
//!
//! 标题不是 `SessionHeader` 的字段，经 session-meta 的统一 KV 存取：事实是转录里的
//! `MetadataChanged` 事件，`session_meta` 表只是可重建投影，`session/updated` 由 session-meta
//! 在耐久提交后统一发布一次，本插件不重复推送。
//!
//! - 显示链：`custom_title`（占位降级）> `ai_title` > `first_prompt`，全空时调用方回退到
//!   [`DISPLAY_FALLBACK_TITLE`]。
//! - 占位标题（[`PLACEHOLDER_TITLE_PREFIXES`] 5 个前缀 + 空串/纯空白）跳过落盘，也不阻止
//!   后续 AI 生成。
//! - 用户命名优先：`TitleSource::Auto` 写入被拒绝，`ai_title` 的覆盖写在
//!   `pre/session-meta-change` waterfall 上被拦截；AI 候选在落盘前做终点复查（门控④）。
//! - 三个标题字段各自独立落盘、互不覆盖：`first_prompt` 在首次轮次开始时写一次，
//!   `ai_title` 由生成写入，`custom_title` 由用户命名写入；显示链按 `custom_title`（占位
//!   降级）→ `ai_title` → `first_prompt`（session-meta 元数据）取第一个有效值。
//! - AI 标题生成：描述取自会话消息视图里的对话文本；小模型经选模服务（`ModelSelection`，
//!   `codeagent.model.selection`）按会话/部署选择解析（会话还没有选模记录时退回部署默认），
//!   再用模型目录（`LlmRuntime`，`codeagent.model.catalog`）解析出可调用的 Provider。候选经
//!   门控④复查后写入 `ai_title`；斜杠命令直接取命令名，模型失败、超时或被取消都不落盘。
//!   生成在后台任务里进行，并按会话单飞：同一会话已有生成在途时新的轮次开始直接跳过。
//!
//! 消费的服务：`SessionMetaService`、`SessionService`（读取消息视图）。
//! 可选依赖的服务：`ModelSelector`（选模服务）与 `LlmRuntime`（模型目录），任一缺席时不生成
//! AI 标题。
//! 订阅的事件：`agent-runtime/loop-stage` 的 `TurnStart`（触发标题生成，在后台进行）与
//! `pre/session-meta-change`（waterfall，守护 AI 标题）。

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod session_meta_title;

pub use session_meta_title::{
    AI_TITLE, CUSTOM_TITLE, ConversationText, DISPLAY_FALLBACK_TITLE, FIRST_PROMPT, GenerationGate,
    GenerationGuard, PLACEHOLDER_TITLE_PREFIXES, PLUGIN_NAME, SessionMetaTitle, TitleField,
};
