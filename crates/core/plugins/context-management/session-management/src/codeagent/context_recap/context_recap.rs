//! `context-recap` 的核心：手动会话回顾（`/recap`）与自动离场摘要。
//!
//! 两条链路共用同一套门控、消息窗口与模型调用：
//! - [`ContextRecapApi::generate_recap`]（手动回顾，AR-RECAP-01..05）：内存消息非空时走快路径，
//!   内存消息缺失或为空时走磁盘回退加载转录；两条路径的语言都只切换提示词文案，输出恒为中文。
//! - [`ContextRecap::on_session_stop`]（自动离场摘要，AR-AWAY-01..03）：窗口走同一份
//!   [`build_recap_messages`]，前置 Session memory 块，生成 1-2 句、≤60 字、无 markdown 的回顾。
//!
//! # 提示词
//!
//! 提示词是 4 个硬编码常量（快路径/磁盘 × ZH/EN，[`RECAP_PROMPT_ZH`] 等），都以外层
//! [`NO_TOOLS_PREAMBLE`] 开头、[`NO_TOOLS_TRAILER`] 结尾：目标是单轮、无工具、纯文本回复。
//! 单元测试校验 4 个常量的首尾包裹，防止两处常量漂移。
//!
//! # 开关（`autoRecapEnabled`）
//!
//! 自动离场摘要的开关经 [`AutoRecapGate`] 端口读取（实现见 `super::config`）：配置服务在场时按
//! 会话 cwd 绑定工作区、逐层读 `autoRecapEnabled`；服务缺席、读取失败或类型不符回退默认（启用）
//! 并记 debug。`false` 时**只**跳过生成：事件照收，直接返回 `None` 并记 `recap.skipped`
//! （reason `auto_recap_disabled`）。手动回顾不受该开关影响。
//!
//! # 按会话单飞
//!
//! 设计稿 DOF 要求「同会话同时仅一个回顾在途」。凭证由 [`ContextRecap::try_begin_recap`] 领取，
//! 生成结束、失败或任务被丢弃时由 Drop 释放；HTTP 端点拿不到凭证时返回 409，自动路径拿不到时
//! 记 debug 并跳过本次触发。手动与自动共用同一份在途集合，因此两条链路也不会重叠。
//!
//! # token 计量降级链
//!
//! 窗口扩轮计数按固定顺序取第一个可用来源：
//!
//! 1. 注入的 `context-token-meter`（`ContextTokenMeterApi::estimate_messages`，模型取模型目录的
//!    有效默认模型：`effective_default()`，缺失时 `default_model()`）；
//! 2. meter 缺席、模型无法解析或计量失败 → 回退「字符数 / 4」粗估（[`estimate_tokens`]），
//!    并记 debug `recap_meter_fallback`。
//!
//! 降级只影响扩轮边界，不改变窗口的语义（仍是完整轮次向前截取 + `slice(-30)` 异常兜底）。
//!
//! # 附件噪声集合
//!
//! 窗口剔除「提醒/计量/团队状态」类附件（AR-RECAP-02 的「剔 system-reminder」）：按
//! 附件消息的 `subtype`（提供方类型）判定，命中
//! [`NOISE_ATTACHMENT_TYPES`] 即剔除；[`CONTENT_ATTACHMENT_TYPES`] 里的会话内容附件保留。
//! 未知类型的兜底是旧口径：载荷文本里含 `system-reminder` 标记时也剔除。
//!
//! # 埋点（AR-RECAP-05）
//!
//! 设计稿事件经 observability 端口发布；本组件当前以 `tracing` 结构化事件落地，事件名与设计名
//! 一一对应（`.` → `_`）：
//!
//! | 设计事件名 | tracing 事件名 |
//! | --- | --- |
//! | `recap.generation_started` | `recap_generation_started` |
//! | `recap.generation_finished` | `recap_generation_finished` |
//! | `recap.skipped` | `recap_skipped` |
//!
//! 属性只记 `session_id` / `operation_id` / `trigger` / `reason` / `result` / `elapsed_ms` /
//! `text_chars`：不记回顾文本，也不记消息内容。
//!
//! # 已知差距（实现范围之外）
//!
//! - `TODO(subagent)`：设计稿要求快路径经 subagent 插件 `runForkedAgent`（`maxTurns=1`、
//!   `skipTranscript`/`skipCacheWrite`、`canUseTool` deny-all、deny reason `"away_summary"`）
//!   复用主线程 prompt cache，磁盘回退经 subagent 的 `queryModelWithoutStreaming`。本仓当前
//!   **没有 subagent 插件**，因此直连 `LlmRuntime`（`codeagent.model.catalog`）：窗口作为一次
//!   系统提示 + 一条用户消息发出，命中不了主线程前缀缓存。
//! - NOTE(config-language)：偏好语言键 `language` 已由本插件注册（配置总表 L169：全局偏好语言，
//!   影响回复与语音听写、注入 system prompt 语言段）；回顾只借用它选择提示词文案，解析优先级为
//!   调用方 override > 偏好语言 > 缺省中文；详见 `super::config`。
//! - `TODO(decision: memory 前置块来源，用户暂缓决定)`：离场摘要的 Session memory 前置块依赖
//!   memory 提供方。旧检索端口已随旧记忆实现移除，仓内当前只有文档读写端口
//!   （`MemoryStoreService`），没有「按会话取记忆内容」的端口；**待用户决定**：
//!   用检索结果充当 broader context，还是等记忆域新增会话记忆端口。
//! - 降级说明（非缺口）：转录服务是可选依赖，缺席时磁盘回退不可用，按「转录文件缺失」返回
//!   磁盘版 no-turn——这是设计稿三分支之一的正常语义。

//! # 提示词语言
//!
//! 语言优先级（[`PromptLanguage::resolve`]）：调用方 `language_override` > 偏好语言
//! `language`（配置总表 L169 的全局键，本插件登记并读取，见 `super::config`）> 缺省中文。偏好语言经
//! [`GlobalLanguageGate`] 端口读取，配置服务缺席或未设置时回退中文。

use context_management_contracts::session::MessageExt;
use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use context_management_contracts::BoxFuture;
use context_management_contracts::context::context_recap::{
    ContextRecapApi, Language, RecapError, RecapTrigger,
};
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{AttachmentMessage, Message, MessageBlock};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::{
    OperationId, ReadParams, TranscriptError, TranscriptTarget,
};
use core_contracts::{
    CallContext, CancellationToken, KernelMessage, KernelModelProvider, KernelModelRequest,
    ModelAction, ModelRef, ModelRole, PluginId, RequestId, SessionId, SubjectId, TraceId,
};
use model_access_contracts::services::LlmRuntime;
use model_selection_contracts::services::ModelSelector;
use serde_json::Value;

use crate::codeagent::session::codec::{HOOK_RESULT_SUBTYPE, Projected, project};
use crate::codeagent::session::replay::{ReplayOptions, replay_view};

use super::config::{AutoRecapGate, FixedAutoRecap, FixedGlobalLanguage, GlobalLanguageGate};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_context_recap";

/// 模型调用上下文里的调用主体插件名。
pub const PLUGIN_NAME: &str = "context-recap";

/// `/recap` 的最少对话轮次门控（AR-RECAP-01，硬编码不可配）。
///
/// 一轮是一次模型回复或一次用户输入；两个计数之和不足这个数时不生成回顾。只数模型回复时，
/// 工具调用多的会话要聊很多轮才够数，而用户每发一条消息本身就是一轮对话。
pub const MIN_TURNS_FOR_RECAP: usize = 5_usize;

/// 消息窗口的 token 扩轮阈值（AR-RECAP-02，硬编码不可配）。
pub const MIN_TOKENS_FOR_RECAP: usize = 10_000_usize;

/// 窗口构建异常时的降级窗口长度，即设计稿的 `slice(-30)`。
const RECAP_FALLBACK_MESSAGES: usize = 30_usize;

/// 提醒/计量/团队状态类附件的 `subtype`。
///
/// 这些附件是主循环的状态噪声：既不是用户说的话，也不承载任务内容，进窗口只会稀释回顾。
pub const NOISE_ATTACHMENT_TYPES: [&str; 9] = [
    "plan_mode",
    "todo_reminder",
    "verify_plan_reminder",
    "token_usage",
    "output_token_usage",
    "budget_used",
    "date_change",
    "teammate_heartbeat_status",
    "deferred_tools_delta",
];

/// 承载会话内容的附件 `subtype`：命中即保留。
///
/// 两张表之外的提供方类型，内容文本里带 `system-reminder` 标记的同样按噪声处理
/// （见 [`is_system_reminder`]），其余保留。
const CONTENT_ATTACHMENT_TYPES: [&str; 22] = [
    "file",
    "pdf_reference",
    "already_read_file",
    "mcp_resource",
    "agent_mention",
    "ultrathink_effort",
    "changed_files",
    "nested_memory",
    "relevant_memories",
    "relevant_experiences",
    "dynamic_skill",
    "skill_listing",
    "teammate_mailbox",
    "team_context",
    "selected_lines_in_ide",
    "opened_file_in_ide",
    "output_style",
    "diagnostics",
    "image",
    "document",
    "queued_command",
    "steer",
];

/// 单条工具结果在窗口里保留的前缀长度（AR-RECAP-02 的「截 tool_result」）。
const TOOL_RESULT_PREVIEW_CHARS: usize = 200_usize;

/// 回顾生成的输出 token 上限：1-2 句、≤60 字。
const RECAP_OUTPUT_MAX_TOKENS: u64 = 256_u64;

/// 单次回顾生成的时限。
const RECAP_CALL_TIMEOUT: Duration = Duration::from_secs(30_u64);

/// token 粗估的字符除数，与 `context-token-meter` 的 `bytes_per_token` 默认值同口径。
const CHARS_PER_TOKEN: usize = 4_usize;

/// 轮次不足时的提示文案（设计稿原文，AR-RECAP-01）。
pub const NO_ENOUGH_MESSAGE: &str = "No enough message to recap — send more message.";

/// 磁盘回退路径没有可回顾内容时的提示文案（设计稿原文）。
pub const NOTHING_TO_RECAP: &str = "Nothing to recap yet — send a message first.";

/// 设计稿的 `no_session_id_disk`：磁盘回退路径没有会话 ID。
const SKIP_NO_SESSION_ID_DISK: &str = "no_session_id_disk";
/// 设计稿的 `session_file_not_found`：转录文件缺失或转录服务未接入。
const SKIP_SESSION_FILE_NOT_FOUND: &str = "session_file_not_found";
/// 设计稿的 `empty_transcript_disk`：转录存在但没有消息。
const SKIP_EMPTY_TRANSCRIPT_DISK: &str = "empty_transcript_disk";
/// 设计稿的 `insufficient_llm_turns`：快路径轮次不足。
const SKIP_INSUFFICIENT_LLM_TURNS: &str = "insufficient_llm_turns";
/// 离场摘要的空消息跳过。
const SKIP_EMPTY_MESSAGES: &str = "empty_messages";
/// 配置门控（`autoRecapEnabled=false`）的跳过原因。
const SKIP_AUTO_RECAP_DISABLED: &str = "auto_recap_disabled";
/// 模型目录或模型不可用：没有发起调用。
const SKIP_MODEL_UNAVAILABLE: &str = "model_unavailable";

/// 防工具调用提示词的开头（AR-RECAP-03 原文，含结尾换行）。
pub const NO_TOOLS_PREAMBLE: &str = "CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.\n\
- Do NOT use Read, Bash, Grep, Glob, Edit, Write, or ANY other tool.\n\
- You already have all the context you need in the conversation above.\n\
- Tool calls will be REJECTED and will waste your only turn — you will fail the task.\n\
- Your entire response must be plain text: 1-2 sentences, no markdown.\n";

/// 防工具调用提示词的结尾（AR-RECAP-03 原文）。
pub const NO_TOOLS_TRAILER: &str = "\n\nREMINDER: Do NOT call any tools. Respond with plain text \
    only — 1-2 sentences. Tool calls will be rejected and you will fail the task.";

/// 快路径中文提示词：核心句照设计稿原文。
pub const RECAP_PROMPT_ZH: &str = "CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.\n\
- Do NOT use Read, Bash, Grep, Glob, Edit, Write, or ANY other tool.\n\
- You already have all the context you need in the conversation above.\n\
- Tool calls will be REJECTED and will waste your only turn — you will fail the task.\n\
- Your entire response must be plain text: 1-2 sentences, no markdown.\n\
用户离开后回来了。用中文写 1-2 句话，不超过 60 字，无 markdown。先说明高层目标和当前任务，再说明下一步操作。跳过根因分析和次要待办。不要写状态报告或提交总结。\n\
\n\
REMINDER: Do NOT call any tools. Respond with plain text only — 1-2 sentences. Tool calls will be rejected and you will fail the task.";

/// 快路径英文提示词：文案是英文，输出同样要求中文。
pub const RECAP_PROMPT_EN: &str = "CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.\n\
- Do NOT use Read, Bash, Grep, Glob, Edit, Write, or ANY other tool.\n\
- You already have all the context you need in the conversation above.\n\
- Tool calls will be REJECTED and will waste your only turn — you will fail the task.\n\
- Your entire response must be plain text: 1-2 sentences, no markdown.\n\
The user left and came back. Write 1-2 sentences in Chinese, no more than 60 characters, without \
markdown. State the high-level goal and the current task first, then the next step. Skip root-cause \
analysis and minor todos. Do not write status reports or commit summaries.\n\
\n\
REMINDER: Do NOT call any tools. Respond with plain text only — 1-2 sentences. Tool calls will be rejected and you will fail the task.";

/// 磁盘回退中文提示词：在快路径核心句后追加分叉句。
pub const RECAP_PROMPT_DISK_ZH: &str = "CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.\n\
- Do NOT use Read, Bash, Grep, Glob, Edit, Write, or ANY other tool.\n\
- You already have all the context you need in the conversation above.\n\
- Tool calls will be REJECTED and will waste your only turn — you will fail the task.\n\
- Your entire response must be plain text: 1-2 sentences, no markdown.\n\
用户离开后回来了。用中文写 1-2 句话，不超过 60 字，无 markdown。先说明高层目标和当前任务，再说明下一步操作。跳过根因分析和次要待办。不要写状态报告或提交总结。以上是用户最近几轮的会话内容，如果内容不足以推断用户的任务与目标，解释之前的任务没有清晰的任务与目录，而不是盲目臆想。\n\
\n\
REMINDER: Do NOT call any tools. Respond with plain text only — 1-2 sentences. Tool calls will be rejected and you will fail the task.";

/// 磁盘回退英文提示词：在快路径英文句后追加分叉句。
pub const RECAP_PROMPT_DISK_EN: &str = "CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.\n\
- Do NOT use Read, Bash, Grep, Glob, Edit, Write, or ANY other tool.\n\
- You already have all the context you need in the conversation above.\n\
- Tool calls will be REJECTED and will waste your only turn — you will fail the task.\n\
- Your entire response must be plain text: 1-2 sentences, no markdown.\n\
The user left and came back. Write 1-2 sentences in Chinese, no more than 60 characters, without \
markdown. State the high-level goal and the current task first, then the next step. Skip root-cause \
analysis and minor todos. Do not write status reports or commit summaries. The conversation above \
is the user's most recent turns: if it is not enough to infer the user's task and goals, explain \
that the earlier task had no clear task or directory instead of guessing.\n\
\n\
REMINDER: Do NOT call any tools. Respond with plain text only — 1-2 sentences. Tool calls will be rejected and you will fail the task.";

/// 离场摘要中文提示词（AR-AWAY-02：1-2 句、≤60 字、无 markdown）。
pub const AWAY_PROMPT_ZH: &str = "CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.\n\
- Do NOT use Read, Bash, Grep, Glob, Edit, Write, or ANY other tool.\n\
- You already have all the context you need in the conversation above.\n\
- Tool calls will be REJECTED and will waste your only turn — you will fail the task.\n\
- Your entire response must be plain text: 1-2 sentences, no markdown.\n\
用户离开后回来了。用中文写 1-2 句话，不超过 60 字，无 markdown。先说明高层目标和当前任务，再说明下一步操作。\n\
\n\
REMINDER: Do NOT call any tools. Respond with plain text only — 1-2 sentences. Tool calls will be rejected and you will fail the task.";

/// 离场摘要英文提示词：文案是英文，输出同样要求中文。
pub const AWAY_PROMPT_EN: &str = "CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.\n\
- Do NOT use Read, Bash, Grep, Glob, Edit, Write, or ANY other tool.\n\
- You already have all the context you need in the conversation above.\n\
- Tool calls will be REJECTED and will waste your only turn — you will fail the task.\n\
- Your entire response must be plain text: 1-2 sentences, no markdown.\n\
The user left and came back. Write 1-2 sentences in Chinese, no more than 60 characters, without \
markdown. State the high-level goal and the current task first, then the next step.\n\
\n\
REMINDER: Do NOT call any tools. Respond with plain text only — 1-2 sentences. Tool calls will be rejected and you will fail the task.";

/// 提示词语言：只切换文案语言，输出恒为中文。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromptLanguage {
    /// 中文文案，要求中文输出。
    Chinese,
    /// 英文文案，仍然要求中文输出。
    English,
}

/// 提示词所属的生成路径：快路径与磁盘回退的语言文案不同。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PromptPath {
    /// 主循环跑过 ≥1 轮、内存消息可用。
    Fast,
    /// 内存消息缺失，从转录加载。
    Disk,
}

impl PromptLanguage {
    /// 语言判定（AR-AWAY-01）：`zh` / `zh-cn` / `chinese` / 未设置 → 中文，其余英文；
    /// 空串按未设置处理。解析异常兜底中文——Rust 侧没有抛错分支，缺省分支就是中文。
    ///
    /// 优先级：调用方覆写（HTTP body 的 `language`）> 偏好语言 `language` > 缺省中文。偏好语言
    /// 由 `GlobalLanguageGate` 读出后传入；`None` 表示配置服务缺席、未设置或读不到。
    pub fn resolve(
        override_language: Option<&Language>,
        global_language: Option<&Language>,
    ) -> Self {
        match override_language.or(global_language) {
            Some(raw) => Self::parse(raw),
            None => Self::Chinese,
        }
    }

    /// 把配置/覆写里的语言串归一成两种文案语言。
    fn parse(raw: &Language) -> Self {
        match raw.0.trim().to_lowercase().as_str() {
            "" | "zh" | "zh-cn" | "chinese" => Self::Chinese,
            _ => Self::English,
        }
    }

    /// 回顾生成的提示词（AR-RECAP-03 的 4 个硬编码常量）。
    fn recap_prompt(self, path: PromptPath) -> &'static str {
        match (self, path) {
            (Self::Chinese, PromptPath::Fast) => RECAP_PROMPT_ZH,
            (Self::English, PromptPath::Fast) => RECAP_PROMPT_EN,
            (Self::Chinese, PromptPath::Disk) => RECAP_PROMPT_DISK_ZH,
            (Self::English, PromptPath::Disk) => RECAP_PROMPT_DISK_EN,
        }
    }

    /// 离场摘要的提示词（AR-AWAY-01 的 `PROMPT_ZH` / `PROMPT_EN`）。
    fn away_prompt(self) -> &'static str {
        match self {
            Self::Chinese => AWAY_PROMPT_ZH,
            Self::English => AWAY_PROMPT_EN,
        }
    }
}

/// `context-recap` 的业务实现：会话回顾与离场摘要。
///
/// 持有的都是服务句柄：会话消息视图必选，转录与模型目录可选——缺席时对应路径返回
/// [`RecapError::NoTurn`] / [`RecapError::Failed`]，插件照常激活。
#[derive(Clone)]
pub struct ContextRecap {
    /// 会话消息视图（`codeagent.context.session`）。
    session: Arc<SessionService>,
    /// 转录服务（`codeagent.transcript`）；缺席时磁盘回退不可用。
    transcripts: Option<Arc<TranscriptService>>,
    /// 模型目录（`codeagent.model.catalog`）；缺席时不生成回顾。
    catalog: Option<Arc<LlmRuntime>>,
    /// token 计量服务（`codeagent.context.token-meter`）；缺席时回退字符粗估。
    meter: Option<Arc<ContextTokenMeterService>>,
    /// 选模服务（`codeagent.model.selection`）：按会话解析主循环模型。
    selector: Option<Arc<ModelSelector>>,
    /// 离场摘要开关（`autoRecapEnabled`）的读取端口。
    auto_recap: Arc<dyn AutoRecapGate>,
    /// 全局提示词语言（`language`）的读取端口；未设置时解析回退中文。
    global_language: Arc<dyn GlobalLanguageGate>,
    /// 正在生成回顾的会话：同一会话同时只有一次回顾在途。
    in_flight: Arc<Mutex<BTreeSet<SessionId>>>,
    /// 单次模型调用的时限。
    call_timeout: Duration,
}

/// 一次回顾生成的独占凭证：drop 时把会话从在途集合里移除。
///
/// 凭证与生成同生命周期，因此成功、失败、取消与任务被丢弃都会释放它，不会留下卡住的会话。
pub struct RecapGuard {
    session_id: SessionId,
    in_flight: Arc<Mutex<BTreeSet<SessionId>>>,
}

impl Drop for RecapGuard {
    fn drop(&mut self) {
        lock_in_flight(&self.in_flight).remove(&self.session_id);
    }
}

/// 在途集合的互斥锁：中毒时取回内部数据，避免一次 panic 永久挡住后续回顾。
fn lock_in_flight(
    in_flight: &Mutex<BTreeSet<SessionId>>,
) -> std::sync::MutexGuard<'_, BTreeSet<SessionId>> {
    in_flight
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl ContextRecap {
    /// 用会话、可选转录与可选模型目录构造；离场摘要缺省启用。
    pub fn new(
        session: Arc<SessionService>,
        transcripts: Option<Arc<TranscriptService>>,
        catalog: Option<Arc<LlmRuntime>>,
    ) -> Self {
        Self {
            session,
            transcripts,
            catalog,
            meter: None,
            selector: None,
            auto_recap: Arc::new(FixedAutoRecap::new(true)),
            global_language: Arc::new(FixedGlobalLanguage::default()),
            in_flight: Arc::default(),
            call_timeout: RECAP_CALL_TIMEOUT,
        }
    }

    /// 只接入会话服务、不接入模型目录：回顾生成以 `Failed` 结束（没有可用模型）。
    pub fn without_catalog(
        session: Arc<SessionService>,
        transcripts: Option<Arc<TranscriptService>>,
    ) -> Self {
        Self::new(session, transcripts, None)
    }

    /// 不接入转录服务：内存消息为空时磁盘回退返回磁盘版 no-turn。
    pub fn without_transcripts(
        session: Arc<SessionService>,
        catalog: Option<Arc<LlmRuntime>>,
    ) -> Self {
        Self::new(session, None, catalog)
    }

    /// 设定离场摘要开关（`autoRecapEnabled`）；`false` 时 [`Self::on_session_stop`] 直接返回
    /// `None`，既不读消息也不调用模型。
    pub fn with_auto_recap(mut self, enabled: bool) -> Self {
        self.auto_recap = Arc::new(FixedAutoRecap::new(enabled));
        self
    }

    /// 换上一个开关读取端口（配置服务、测试替身）；缺省是固定启用。
    pub fn with_auto_recap_gate(mut self, gate: Arc<dyn AutoRecapGate>) -> Self {
        self.auto_recap = gate;
        self
    }

    /// 换上一个偏好语言读取端口（配置服务、测试替身）；缺省是「未设置」（回退中文）。
    pub fn with_global_language_gate(mut self, gate: Arc<dyn GlobalLanguageGate>) -> Self {
        self.global_language = gate;
        self
    }

    /// 解析本次生成实际使用的提示词语言：调用方覆写 > 偏好语言 > 缺省中文。
    ///
    /// HTTP 端点要在生成结束前就知道语言（响应里回带 `language`），因此单独暴露解析入口，
    /// 与生成内部走同一条优先级。
    pub async fn resolve_language(
        &self,
        session_id: &SessionId,
        override_language: Option<&Language>,
    ) -> PromptLanguage {
        let global = self.global_language.language(session_id).await;
        PromptLanguage::resolve(override_language, global.as_ref())
    }

    /// 注入选模服务：回顾生成按会话当前主循环模型解析（设计稿的 `getMainLoopModel`），
    /// 而不是固定的部署默认模型。
    pub fn with_model_selector(mut self, selector: Arc<ModelSelector>) -> Self {
        self.selector = Some(selector);
        self
    }

    /// 一次生成用的模型：优先按会话解析主循环模型，选模服务缺席或失败时回退目录默认模型。
    ///
    /// 选模失败属于可降级的运维失败，记 debug 后继续用默认模型，不中断回顾生成。
    fn resolve_model(&self, session_id: &SessionId, catalog: &LlmRuntime) -> ModelRef {
        if let Some(selector) = self.selector.as_ref() {
            match selector.resolve_role_for_session(session_id.as_str(), ModelRole::Main) {
                Ok(model) => return model,
                Err(_) => {
                    agent_telemetry::event!(
                        Debug,
                        "recap_session_model_unavailable",
                        session_id = session_id.as_str(),
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        "error.type" = "model_selection",
                        "recap_session_model_unavailable"
                    );
                }
            }
        }
        catalog
            .effective_default()
            .unwrap_or_else(|| catalog.default_model().clone())
    }

    /// 接入 token 计量服务：窗口扩轮计数优先用它，缺席或失败时回退字符粗估。
    pub fn with_meter(mut self, meter: Option<Arc<ContextTokenMeterService>>) -> Self {
        self.meter = meter;
        self
    }

    /// 领取一次回顾生成的独占凭证；同一会话已有回顾在途时返回 `None`。
    ///
    /// 调用方在生成之前领取，凭证随生成一起存活；HTTP 端点拿不到凭证时返回 409，自动路径拿不到
    /// 时跳过本次触发。
    pub fn try_begin_recap(&self, session_id: &SessionId) -> Option<RecapGuard> {
        let mut in_flight = lock_in_flight(&self.in_flight);
        if !in_flight.insert(session_id.clone()) {
            return None;
        }
        Some(RecapGuard {
            session_id: session_id.clone(),
            in_flight: Arc::clone(&self.in_flight),
        })
    }

    /// 回顾生成的完整流程（AR-RECAP-01/02/04）：先判定内存消息，非空走快路径、缺失或为空走
    /// 磁盘回退。
    async fn generate(
        &self,
        session_id: &SessionId,
        trigger: Option<RecapTrigger>,
        signal: CancellationToken,
        op_id: OperationId,
        language_override: Option<Language>,
    ) -> Result<String, RecapError> {
        let trigger = trigger.unwrap_or(RecapTrigger::Manual);
        let language = self
            .resolve_language(session_id, language_override.as_ref())
            .await;
        let messages = self.session_messages(session_id);
        if messages.is_empty() {
            // 内存消息缺失：转磁盘回退（AR-RECAP-04）。这是关键分支，单独留痕。
            agent_telemetry::event!(
                Info,
                "recap_disk_fallback",
                session_id = session_id.as_str()
            );
            tracing::info!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                trigger = trigger_name(trigger),
                "recap_disk_fallback"
            );
            return self
                .generate_from_disk(session_id, trigger, &op_id, language, &signal)
                .await;
        }
        let turns = count_recap_turns(&messages);
        if turns < MIN_TURNS_FOR_RECAP {
            // 轮次与消息条数不是一回事：一次回复按内容块拆成多条消息，工具结果另算。
            // 把各类计数都留下，便于对照消息接口的返回定位「no turn」。
            agent_telemetry::event!(
                Debug,
                "recap_insufficient_turns",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                turns,
                llm_turns = count_llm_turns(&messages),
                user_turns = count_user_turns(&messages),
                messages = messages.len(),
                required_turns = MIN_TURNS_FOR_RECAP,
                "recap_insufficient_turns"
            );
            log_skipped(session_id, trigger, SKIP_INSUFFICIENT_LLM_TURNS);
            return Err(RecapError::NoTurn(NO_ENOUGH_MESSAGE.to_owned()));
        }
        let window = self.window(session_id, &messages, trigger);
        let prompt = language.recap_prompt(PromptPath::Fast);
        self.run_generation(session_id, trigger, &op_id, prompt, &window, &signal)
            .await
    }

    /// 磁盘回退路径（AR-RECAP-04）：三个独立跳过分支 + 转录投影后生成。
    async fn generate_from_disk(
        &self,
        session_id: &SessionId,
        trigger: RecapTrigger,
        op_id: &str,
        language: PromptLanguage,
        signal: &CancellationToken,
    ) -> Result<String, RecapError> {
        let Some(transcripts) = self.transcripts.as_ref() else {
            // 转录服务是可选依赖：缺席时磁盘回退不可用，按「转录文件缺失」返回磁盘版 no-turn
            // （设计稿三分支之一的正常语义）；装配完整时这条分支只出现在畸形装配里。
            log_skipped(session_id, trigger, SKIP_SESSION_FILE_NOT_FOUND);
            return Err(RecapError::NoTurn(NOTHING_TO_RECAP.to_owned()));
        };
        if session_id.as_str().trim().is_empty() {
            log_skipped(session_id, trigger, SKIP_NO_SESSION_ID_DISK);
            return Err(RecapError::NoTurn(NOTHING_TO_RECAP.to_owned()));
        }
        let target = TranscriptTarget::Session(session_id.clone());
        let params = ReadParams::default();
        let records = match transcripts.api.read_events(&target, &params).await {
            Ok(records) => replay_view(&records, &ReplayOptions::default()),
            Err(TranscriptError::BackendUnavailable { .. }) => {
                log_skipped(session_id, trigger, SKIP_SESSION_FILE_NOT_FOUND);
                return Err(RecapError::NoTurn(NOTHING_TO_RECAP.to_owned()));
            }
            Err(_) => {
                // 设计稿：磁盘回退加载 IO 异常映射 `Failed`。
                agent_telemetry::event!(
                    Warn,
                    "recap_transcript_read_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = "transcript_read",
                    "recap_transcript_read_failed"
                );
                return Err(RecapError::Failed);
            }
        };
        let messages = records
            .iter()
            .filter_map(|record| match project(&record.entry) {
                Projected::Message(message) => Some(message),
                Projected::Init(_) | Projected::Other => None,
            })
            .collect::<Vec<_>>();
        if messages.is_empty() {
            log_skipped(session_id, trigger, SKIP_EMPTY_TRANSCRIPT_DISK);
            return Err(RecapError::NoTurn(NOTHING_TO_RECAP.to_owned()));
        }
        agent_telemetry::event!(
            Debug,
            "recap_disk_transcript_loaded",
            session_id = session_id.as_str(),
        );
        tracing::debug!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            transcript_messages = messages.len(),
            "recap_disk_transcript_loaded"
        );
        let window = self.window(session_id, &messages, trigger);
        let prompt = language.recap_prompt(PromptPath::Disk);
        self.run_generation(session_id, trigger, op_id, prompt, &window, signal)
            .await
    }

    /// 构建窗口：异常时降级 `slice(-30)`（AR-RECAP-02 的 fallback）；窗口为空按 `Failed` 处理。
    fn window(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        trigger: RecapTrigger,
    ) -> Vec<Message> {
        let meter = self.meter_and_model(session_id);
        let window = build_window(
            messages,
            meter.as_ref().map(|(service, model)| (*service, model)),
        );
        if window.is_empty() {
            log_skipped(session_id, trigger, SKIP_EMPTY_MESSAGES);
        }
        window
    }

    /// 窗口计量的来源：计量服务与模型都在场时返回两者，否则 `None`（回退字符粗估）。
    ///
    /// 模型取模型目录的有效默认模型（`effective_default()`，缺失时 `default_model()`），与
    /// [`Self::ask_model`] 选择的是同一个——计量和生成必须看同一个模型族。
    fn meter_and_model(
        &self,
        session_id: &SessionId,
    ) -> Option<(&ContextTokenMeterService, ModelRef)> {
        let meter = self.meter.as_deref()?;
        let catalog = self.catalog.as_deref()?;
        let model = self.resolve_model(session_id, catalog);
        Some((meter, model))
    }

    /// 一次生成的可观测闭合：开始埋点、模型调用、结果埋点。
    async fn run_generation(
        &self,
        session_id: &SessionId,
        trigger: RecapTrigger,
        op_id: &str,
        prompt: &str,
        window: &[Message],
        signal: &CancellationToken,
    ) -> Result<String, RecapError> {
        log_started(session_id, trigger, op_id);
        let started = Instant::now();
        let result = if window.is_empty() {
            Err(RecapError::Failed)
        } else {
            self.ask_model(session_id, trigger, prompt, window, signal)
                .await
        };
        log_outcome(session_id, op_id, started.elapsed(), &result);
        result
    }

    /// 单轮模型调用（AR-RECAP-03/04 的生成步骤）。
    ///
    /// `TODO(subagent)`：设计稿经 subagent 插件 `runForkedAgent` /
    /// `queryModelWithoutStreaming` 单轮执行且不写转录与缓存；本仓没有 subagent 插件，这里直连
    /// 模型目录取主循环模型（`effective_default()`，缺失时 `default_model()`）并单次调用。
    async fn ask_model(
        &self,
        session_id: &SessionId,
        trigger: RecapTrigger,
        prompt: &str,
        window: &[Message],
        signal: &CancellationToken,
    ) -> Result<String, RecapError> {
        let Some(catalog) = self.catalog.as_ref() else {
            log_skipped(session_id, trigger, SKIP_MODEL_UNAVAILABLE);
            return Err(RecapError::Failed);
        };
        let model = self.resolve_model(session_id, catalog);
        let Some(provider) = catalog.resolve(&model) else {
            log_skipped(session_id, trigger, SKIP_MODEL_UNAVAILABLE);
            return Err(RecapError::Failed);
        };
        let request = KernelModelRequest {
            messages: &[
                KernelMessage::System(prompt.to_owned()),
                KernelMessage::User(render_window(window)),
            ],
            remaining_tokens: RECAP_OUTPUT_MAX_TOKENS,
            remaining_cost_micros: 0,
        };
        // 取消优先于模型回复：已取消时不再发起或立即中止调用。
        let reply = tokio::select! {
            biased;
            _ = signal.cancelled() => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "recap_generation_cancelled"
                );
                return Err(RecapError::Aborted);
            }
            reply = tokio::time::timeout(
                self.call_timeout,
                provider.complete(request, self.call_context(session_id, signal)),
            ) => reply,
        };
        let action = match reply {
            Ok(Ok(reply)) => reply.action,
            Ok(Err(failure)) => {
                agent_telemetry::event!(
                    Warn,
                    "recap_model_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    model = %model.model_id,
                    category = ?failure.category,
                    "recap_model_failed"
                );
                return Err(RecapError::Api(format!(
                    "recap generation failed: {:?}",
                    failure.category
                )));
            }
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "recap_model_timed_out",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    model = %model.model_id,
                    "recap_model_timed_out"
                );
                return Err(RecapError::Api("recap generation timed out".to_owned()));
            }
        };
        reply_text(action).inspect_err(|_| {
            agent_telemetry::event!(
                Warn,
                "recap_reply_unusable",
                session_id = session_id.as_str()
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                model = %model.model_id,
                "recap_reply_unusable"
            );
        })
    }

    /// 回顾调用的上下文：以本插件为调用主体，不属于任何轮次，只尝试一次，并带上会话标识与
    /// 本轮取消令牌。
    fn call_context(&self, session_id: &SessionId, signal: &CancellationToken) -> CallContext {
        let id = uuid::Uuid::new_v4().to_string();
        let mut context = CallContext::new(
            RequestId::new(id.clone()),
            TraceId::new(id),
            Instant::now() + self.call_timeout,
            SubjectId::from(PLUGIN_NAME),
        );
        context.session_id = Some(session_id.clone());
        context.plugin_id = Some(PluginId::from(PLUGIN_NAME));
        context.cancellation_token = signal.clone();
        context.enforce_model_single_shot();
        context.set_model_max_attempts(NonZeroU32::MIN);
        context
    }

    /// 会话消息视图；读取失败按「内存消息缺失」处理，交给磁盘回退（AR-RECAP-04）。
    fn session_messages(&self, session_id: &SessionId) -> Vec<Message> {
        match self.session.api.get_session_messages(session_id, None) {
            Ok(view) => view.messages,
            Err(error) => {
                agent_telemetry::event!(
                    Debug,
                    "recap_session_messages_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = crate::diagnostics::session_error_type(&error),
                    "recap_session_messages_unavailable"
                );
                Vec::new()
            }
        }
    }

    /// 自动离场摘要（AR-AWAY-01/02/03）：与手动回顾共用窗口构建，前置 Session memory 块。
    ///
    /// 空消息、配置关闭、模型 API 失败、中止与任何异常一律返回 `None`（设计稿异常表：一律
    /// `null` + `recap.skipped`），不向事件发布方外溢错误。
    ///
    /// 订阅侧（`plugin::codeagent::context_recap`）在 `session/next/closed` 上无条件注册，
    /// **门控留在这里**：`autoRecapEnabled=false` 时事件照收、直接返回 `None` 并记
    /// `recap.skipped`（reason `auto_recap_disabled`）。这样配置热更新不需要重挂订阅。
    pub async fn on_session_stop(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        trigger: Option<RecapTrigger>,
    ) -> Option<String> {
        let trigger = trigger.unwrap_or(RecapTrigger::Auto);
        if !self.auto_recap.enabled(session_id).await {
            log_skipped(session_id, trigger, SKIP_AUTO_RECAP_DISABLED);
            return None;
        }
        if messages.is_empty() {
            log_skipped(session_id, trigger, SKIP_EMPTY_MESSAGES);
            return None;
        }
        let window = self.window(session_id, messages, trigger);
        if window.is_empty() {
            return None;
        }
        // 偏好语言 > 缺省中文：自动路径没有调用方覆写。
        let language = self.resolve_language(session_id, None).await;
        let prompt = away_prompt_with_memory(language.away_prompt(), session_memory());
        let op_id = format!("recap-away-{}", uuid::Uuid::new_v4());
        let signal = CancellationToken::new();
        // 单飞：自动路径拿不到凭证说明同会话已有回顾在途，本次跳过即可（不重试、不排队）。
        let Some(_guard) = self.try_begin_recap(session_id) else {
            agent_telemetry::event!(
                Debug,
                "recap_generation_in_flight",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "recap_generation_in_flight"
            );
            return None;
        };
        log_started(session_id, trigger, &op_id);
        let started = Instant::now();
        let result = self
            .ask_model(session_id, trigger, &prompt, &window, &signal)
            .await;
        log_outcome(session_id, &op_id, started.elapsed(), &result);
        result.ok()
    }
}

impl ContextRecapApi for ContextRecap {
    fn generate_recap<'a>(
        &'a self,
        session_id: &'a SessionId,
        trigger: Option<RecapTrigger>,
        signal: Option<CancellationToken>,
        op_id: OperationId,
        language_override: Option<Language>,
        directory: Option<String>,
    ) -> BoxFuture<'a, Result<String, RecapError>> {
        // HTTP 端点是 `plugin::codeagent::context_recap_http`（v2 唯一）。`directory` 是工作目录
        // 覆写：设计稿的 fork 生成用它定位主线程 prompt cache 快照，直连模型路径不需要它，因此
        // 这里只保留形参、不改变生成行为。
        let _ = directory;
        Box::pin(self.generate(
            session_id,
            trigger,
            signal.unwrap_or_default(),
            op_id,
            language_override,
        ))
    }
}

/// LLM 轮次计数（AR-RECAP-01）：按 `message.id`（API response ID）去重、排除 `is_api_error`，
/// 只算 assistant 消息。
///
/// 一次模型回复会按内容块拆成多条 assistant 消息（思考、正文、每个工具调用各一条），它们
/// 共用同一个回复 ID，因此只算一轮；工具结果另写成 role 为 tool 的消息，不计入。会话里的
/// 消息条数明显多于轮次是正常现象。
///
/// 空 `id` 的 assistant 消息会各自去重为同一轮——正常写入路径不会出现这种消息，与源码
/// `countLlmTurns` 的口径一致。
pub fn count_llm_turns(messages: &[Message]) -> usize {
    let mut seen = BTreeSet::new();
    messages
        .iter()
        .filter(|message| matches!(message, Message::Assistant(body) if !body.is_api_error))
        .filter(|message| seen.insert(&message.head().id))
        .count()
}

/// 回顾门控用的对话轮次：模型回复轮次（[`count_llm_turns`]）加上用户输入轮次
/// （[`count_user_turns`]）。
pub fn count_recap_turns(messages: &[Message]) -> usize {
    count_llm_turns(messages).saturating_add(count_user_turns(messages))
}

/// 用户输入轮次：用户发起的对话或命令消息（见 [`is_turn_start`]），每条计一轮。
///
/// 附件、钩子结果与压缩、回退边界虽然也以 user 角色存储，但不是用户发的话，不计入。
pub fn count_user_turns(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|message| is_turn_start(message))
        .count()
}

/// 构建回顾的消息窗口（AR-RECAP-02）。
///
/// 步骤：
/// 1. 剔除 system-reminder 类附件与结构边界（压缩/回退边界不是会话内容）；
/// 2. 截断工具结果，只保留前缀；
/// 3. 按完整轮次从尾部向前扩轮，累计 token 达到 `MIN_TOKENS_FOR_RECAP` 后停在轮次边界上。
///
/// 轮次配对断裂（没有用户轮次起点）等异常按设计稿降级为 `slice(-30)`，不阻断生成。
pub fn build_recap_messages(messages: &[Message]) -> Vec<Message> {
    build_window(messages, None)
}

/// 带计量来源的窗口构建：`meter` 为 `Some` 时扩轮计数经 `context-token-meter`，否则字符粗估。
///
/// 计量降级链（meter 缺席 → 模型无法解析 → 计量失败 → 粗估）见模块文档；降级只影响扩轮边界。
pub fn build_window(
    messages: &[Message],
    meter: Option<(&ContextTokenMeterService, &ModelRef)>,
) -> Vec<Message> {
    match try_build_recap_messages(messages, meter) {
        Some(window) => window,
        None => {
            agent_telemetry::event!(Debug, "recap_window_fallback");
            tracing::debug!(
                target: LOG_TARGET,
                input_messages = messages.len(),
                fallback_messages = RECAP_FALLBACK_MESSAGES,
                "recap_window_fallback"
            );
            fallback_window(messages)
        }
    }
}

/// 窗口构建的主体；轮次配对断裂时返回 `None`，由 [`build_recap_messages`] 降级。
fn try_build_recap_messages(
    messages: &[Message],
    meter: Option<(&ContextTokenMeterService, &ModelRef)>,
) -> Option<Vec<Message>> {
    let candidates = messages
        .iter()
        .filter(|message| is_window_message(message))
        .map(sanitize_message)
        .collect::<Vec<_>>();
    let starts = candidates
        .iter()
        .enumerate()
        .filter(|(_, message)| is_turn_start(message))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let tail = *starts.last()?;
    let mut begin = tail;
    let mut tokens = 0;
    for (position, start) in starts.iter().enumerate().rev() {
        let end = starts
            .get(position + 1)
            .copied()
            .unwrap_or(candidates.len());
        tokens += measured_tokens(meter, &candidates[*start..end]);
        begin = *start;
        if tokens >= MIN_TOKENS_FOR_RECAP {
            break;
        }
    }
    Some(candidates[begin..].to_vec())
}

/// 异常降级窗口：清洗后取最后 [`RECAP_FALLBACK_MESSAGES`] 条，即 `slice(-30)`。
fn fallback_window(messages: &[Message]) -> Vec<Message> {
    let mut window = messages
        .iter()
        .filter(|message| is_window_message(message))
        .map(sanitize_message)
        .collect::<Vec<_>>();
    let keep = window.len().saturating_sub(RECAP_FALLBACK_MESSAGES);
    window.drain(..keep);
    window
}

/// 消息是否进入窗口：剔除 system-reminder 类附件与结构边界。
fn is_window_message(message: &Message) -> bool {
    if is_system_reminder(message) {
        return false;
    }
    !matches!(
        message,
        Message::CompactBoundary(_) | Message::RevertBoundary(_)
    )
}

/// 附件按窗口语义的分类。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AttachmentClass {
    /// 提醒/计量/团队状态：状态噪声，剔除。
    Noise,
    /// 会话内容：保留。
    Content,
    /// 契约里没有的未知类型：交给文本标记兜底。
    Unknown,
}

/// system-reminder 类附件（AR-RECAP-02「剔 system-reminder」）。
///
/// 判定顺序：
/// 1. 附件的 `subtype` 命中 [`NOISE_ATTACHMENT_TYPES`] → 剔除；
/// 2. `subtype` 属于 [`CONTENT_ATTACHMENT_TYPES`] 里的会话内容 → 保留；
/// 3. 其余（未登记的类型）走兜底：元数据文本里含 `system-reminder` 标记时仍然剔除。兜底保留
///    旧口径的原因：提供方可以登记新的 `subtype`，新类型可能没有专属文案；旧口径按标记识别，
///    宁可少收上下文也不要让状态噪声进窗口。
fn is_system_reminder(message: &Message) -> bool {
    let (Message::Attachment(body) | Message::Extension(body)) = message else {
        return false;
    };
    match classify_attachment_type(&body.subtype) {
        AttachmentClass::Noise => true,
        AttachmentClass::Content => false,
        AttachmentClass::Unknown => content_text(&body.content).contains("system-reminder"),
    }
}

/// 按附件的 `subtype` 分类。
fn classify_attachment_type(attachment_type: &str) -> AttachmentClass {
    if NOISE_ATTACHMENT_TYPES.contains(&attachment_type) {
        AttachmentClass::Noise
    } else if CONTENT_ATTACHMENT_TYPES.contains(&attachment_type) {
        AttachmentClass::Content
    } else {
        AttachmentClass::Unknown
    }
}

/// 一个轮次的起点：用户发起的对话或命令消息；hook 结果不是用户发起的轮次。
fn is_turn_start(message: &Message) -> bool {
    matches!(message, Message::User(body) if body.subtype.as_deref() != Some(HOOK_RESULT_SUBTYPE))
}

/// 清洗一条消息：工具结果只保留前缀；附件与扩展消息没有内容块，原样保留。
///
/// 设计稿的单条工具结果截断失败容错（`catch` 跳过）在 Rust 没有对应的失败点：截断是纯函数，
/// 不会抛错。
fn sanitize_message(message: &Message) -> Message {
    let mut sanitized = message.clone();
    if let Some(body) = sanitized.conversation_mut() {
        body.content = body.content.iter().map(sanitize_block).collect();
    }
    sanitized
}
/// 截断工具结果块；其余块原样保留。
fn sanitize_block(block: &MessageBlock) -> MessageBlock {
    match block {
        MessageBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => MessageBlock::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: Value::String(truncate_chars(
                &content_text(content),
                TOOL_RESULT_PREVIEW_CHARS,
            )),
            is_error: *is_error,
        },
        other => other.clone(),
    }
}

/// 内容块对外的文本表示：字符串原样，其他 JSON 值序列化。
fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// 取前 `max` 个字符；超出时追加省略号，从长度就能看出被截断。
fn truncate_chars(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let prefix = chars.by_ref().take(max).collect::<String>();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

/// 窗口扩轮计量的降级链入口：meter 与模型在场时经 `estimate_messages` 计量，否则粗估。
///
/// 顺序固定（见模块文档）：`context-token-meter` → 「字符数 / 4」；计量失败只降级、不外溢——窗口
/// 构建是纯函数，不能因计量服务不可用而让回顾失败。
fn measured_tokens(
    meter: Option<(&ContextTokenMeterService, &ModelRef)>,
    messages: &[Message],
) -> usize {
    let Some((meter, model)) = meter else {
        return estimate_tokens(messages);
    };
    match meter.api.estimate_messages(messages, model) {
        Ok(tokens) => usize::try_from(tokens).unwrap_or(usize::MAX),
        Err(_) => {
            agent_telemetry::event!(Debug, "recap_meter_fallback");
            tracing::debug!(
                target: LOG_TARGET,
                messages = messages.len(),
                "error.type" = "token_estimate",
                "recap_meter_fallback"
            );
            estimate_tokens(messages)
        }
    }
}

/// 窗口的 token 粗估：字符数 / 4，向上取整。
///
/// 计量服务缺席或计量失败时的兜底口径，与 `context-token-meter` 的 `bytes_per_token` 默认值同源。
pub fn estimate_tokens(messages: &[Message]) -> usize {
    let chars = messages.iter().map(message_chars).sum::<usize>();
    chars.div_ceil(CHARS_PER_TOKEN)
}

/// 一条消息的字符数：内容块逐块计数，附件与扩展消息另按元数据的文本计数。
fn message_chars(message: &Message) -> usize {
    let blocks = message.blocks().iter().map(block_chars).sum::<usize>();
    message.provider().map_or(blocks, |body| {
        blocks + content_text(&body.content).chars().count()
    })
}

/// 一个内容块的字符数：与渲染进提示词的形态一致。
fn block_chars(block: &MessageBlock) -> usize {
    match block {
        MessageBlock::Text { text } | MessageBlock::Thinking { thinking: text } => {
            text.chars().count()
        }
        MessageBlock::ToolUse { name, input, .. } => {
            name.chars().count() + input.to_string().chars().count()
        }
        MessageBlock::ToolResult { content, .. } => content_text(content).chars().count(),
        MessageBlock::Image { value } | MessageBlock::Document { value } => {
            value.to_string().chars().count()
        }
    }
}

/// 把窗口渲染成送给模型的一段文本：每条消息一行角色前缀，思考块不参与。
fn render_window(window: &[Message]) -> String {
    window
        .iter()
        .filter_map(render_message)
        .collect::<Vec<_>>()
        .join("\n")
}

/// 一条消息的渲染；没有任何可读内容时不出现在提示词里。进入窗口的附件都是会话内容附件
/// （噪声附件在收集时已剔除）：字符串内容就是正文，照实渲染，其余附件只留标记；扩展消息不参与。
fn render_message(message: &Message) -> Option<String> {
    let lines: Vec<String> = match message {
        Message::Extension(_) => Vec::new(),
        Message::Attachment(AttachmentMessage {
            content: Value::String(text),
            ..
        }) => vec![text.clone()],
        Message::Attachment(_) => vec!["[attachment]".to_owned()],
        message => message.blocks().iter().filter_map(render_block).collect(),
    };
    let body = lines.join("\n");
    let body = body.trim();
    (!body.is_empty()).then(|| format!("{}: {body}", role_label(message)))
}

/// 一个内容块的渲染；思考块不参与。
fn render_block(block: &MessageBlock) -> Option<String> {
    match block {
        MessageBlock::Text { text } => {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        }
        MessageBlock::Thinking { thinking: _ } => None,
        MessageBlock::ToolUse { name, .. } => Some(format!("→ {name}")),
        MessageBlock::ToolResult {
            content, is_error, ..
        } => Some(format!(
            "← {}{}",
            content_text(content),
            if *is_error { " (error)" } else { "" }
        )),
        MessageBlock::Image { value: _ } => Some("[image]".to_owned()),
        MessageBlock::Document { value: _ } => Some("[document]".to_owned()),
    }
}

/// 消息类型的显示名；附件与扩展按用户侧内容显示。
fn role_label(message: &Message) -> &'static str {
    match message {
        Message::System(_) | Message::CompactBoundary(_) | Message::RevertBoundary(_) => "system",
        Message::User(_) | Message::Attachment(_) | Message::Extension(_) => "user",
        Message::Assistant(_) => "assistant",
        Message::Tool(_) => "tool",
    }
}
/// 从回复里取首个文本块：模型可能先给出非文本块（工具调用），或给出空白文本。
fn reply_text(action: ModelAction) -> Result<String, RecapError> {
    let ModelAction::Final(text) = action else {
        return Err(RecapError::Failed);
    };
    let text = text.trim();
    if text.is_empty() {
        return Err(RecapError::Failed);
    }
    Ok(text.to_owned())
}

/// Session memory 前置块的内容（AR-AWAY-01）。
///
/// `TODO(decision: memory 前置块来源，用户暂缓决定)`：记忆由 memory 提供方维护，本插件尚未接入
/// 服务句柄，因此当前恒为空、前置块不拼接。仓内没有「按会话取记忆内容」的契约，当前只有
/// `MemoryStoreService`（文档读写）；接入方式待用户决定。
fn session_memory() -> Option<String> {
    None
}

/// 把非空的 Session memory 块拼在提示词之前：
/// `Session memory (broader context):\n{memory}\n\n{prompt}`（AR-AWAY-01 原文）。
fn away_prompt_with_memory(prompt: &str, memory: Option<String>) -> String {
    match memory
        .map(|memory| memory.trim().to_owned())
        .filter(|memory| !memory.is_empty())
    {
        Some(memory) => format!("Session memory (broader context):\n{memory}\n\n{prompt}"),
        None => prompt.to_owned(),
    }
}

/// 触发来源的名称，用于遥测属性。
fn trigger_name(trigger: RecapTrigger) -> &'static str {
    match trigger {
        RecapTrigger::Manual => "manual",
        RecapTrigger::Auto => "auto",
    }
}

/// 设计事件 `recap.generation_started` → tracing 事件 `recap_generation_started`（AR-RECAP-05）。
///
/// 埋点实现是 tracing 结构化事件（见模块文档的映射表），只记会话、触发来源与操作 ID，不记
/// 回顾内容。
fn log_started(session_id: &SessionId, trigger: RecapTrigger, operation_id: &str) {
    agent_telemetry::event!(
        Info,
        "recap_generation_started",
        session_id = session_id.as_str()
    );
    tracing::info!(
        target: LOG_TARGET,
        session_id = session_id.as_str(),
        trigger = trigger_name(trigger),
        operation_id,
        "recap_generation_started"
    );
}

/// 设计事件 `recap.skipped` → tracing 事件 `recap_skipped`（AR-RECAP-05）：只记原因码。
///
/// 配置门控跳过（`auto_recap_disabled`）、轮次不足、磁盘路径的三个跳过分支与空消息都走这里。
fn log_skipped(session_id: &SessionId, trigger: RecapTrigger, reason: &str) {
    agent_telemetry::event!(Info, "recap_skipped", session_id = session_id.as_str());
    tracing::info!(
        target: LOG_TARGET,
        session_id = session_id.as_str(),
        trigger = trigger_name(trigger),
        reason,
        "recap_skipped"
    );
}

/// 设计事件 `recap.generation_finished` → tracing 事件 `recap_generation_finished`（AR-RECAP-05）：
/// 只记结果、耗时与文本长度，不记回顾文本。
fn log_outcome(
    session_id: &SessionId,
    operation_id: &str,
    elapsed: Duration,
    result: &Result<String, RecapError>,
) {
    let session_id = session_id.as_str();
    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    match result {
        Ok(text) => {
            agent_telemetry::event!(Info, "recap_generation_finished", session_id = &session_id);
            tracing::info!(
                target: LOG_TARGET,
                session_id,
                operation_id,
                elapsed_ms,
                text_chars = text.chars().count(),
                result = "ok",
                "recap_generation_finished"
            )
        }
        // 中止不计失败，按设计稿发 skipped。
        Err(RecapError::Aborted) => {
            agent_telemetry::event!(Info, "recap_skipped", session_id = &session_id);
            tracing::info!(
                target: LOG_TARGET,
                session_id,
                operation_id,
                elapsed_ms,
                reason = "aborted",
                "recap_skipped"
            )
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "recap_generation_finished", session_id = &session_id);
            tracing::warn!(
                target: LOG_TARGET,
                session_id,
                operation_id,
                elapsed_ms,
                result = error_result(error),
                "recap_generation_finished"
            )
        }
    }
}

/// 失败结果的名称，用于遥测属性。
fn error_result(error: &RecapError) -> &'static str {
    match error {
        RecapError::Api(_) => "api-error",
        RecapError::NoTurn(_) => "no-turn",
        RecapError::Aborted => "aborted",
        RecapError::Failed => "failed",
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_recap/tests.rs"]
mod tests;
