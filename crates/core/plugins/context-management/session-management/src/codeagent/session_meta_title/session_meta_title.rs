//! `session-meta-title` 的核心：`custom_title` / `ai_title` / `first_prompt` 三个标题字段的
//! 写入规则、显示优先级与 AI 覆盖门控。
//!
//! 字段不是 `SessionHeader` 的一部分，一律经 `SessionMetaService` 写入：事实是转录里的
//! `MetadataChanged` 事件，`session_meta` 表只是可重建的投影，`session/updated` 由 session-meta
//! 在耐久提交后统一发布一次，本插件不重复推送。
//!
//! 两条规则都以**数据表**表达，控制流只有一份遍历实现：
//! - 显示链 [`TitleField::DISPLAY_ORDER`]（AR-ST-06）：顺序即优先级，占位/空值降级规则挂在
//!   每个字段上；
//! - 生成门控 [`GenerationGate::PRE_WRITE`]（AR-ST-04）：①/② 在本架构同源，合并为
//!   `CustomTitlePresent`；④ 是写入前对同一张表的重跑。
//!
//! 实现范围（本模块已落地）：显示链、占位标题过滤（5 前缀 + 空串/纯空白）、用户命名优先
//! （`Auto` 被拒 + `ai_title` 覆盖写在 `pre/session-meta-change` 上被拦截 + 写前终点复查），
//! 以及轮次开始时经模型目录生成 AI 标题（[`SessionMetaTitle::on_turn_started`] /
//! [`SessionMetaTitle::generate_title`]）：描述从会话消息视图抽取（[`ConversationText`]），
//! 斜杠命令透传，取消信号发出时中止模型调用，每次生成记一条结果日志。
//!
//! 生成按会话单飞：调用方在触发点用 [`SessionMetaTitle::try_begin_generation`] 领取
//! [`GenerationGuard`]，同一会话已有生成在途时领取失败、直接跳过本次触发；凭证在生成结束时
//! （含取消与失败）随 drop 释放。
//!
//! 模型调用失败按会话退避 [`TITLE_RETRY_BACKOFF`]：失败不落盘，`AiTitlePresent` 门控不会跳过，
//! 没有退避时每个轮次都会重发一次注定失败的调用。标题调用经 [`ThinkingControl`] 先关闭模型
//! 思考：思考 token 同样占用输出预算，不关思考会把预算花在推理上、正文为空导致生成失败。
//!
//! 候选要过 [`title_candidate`] 的格式关：空串、超长、带 markdown 标记与照抄对话描述本身的回复
//! 都不算标题（模型在作答或复述，落盘后看起来就像没有生成标题），这时补一次带更硬约束的请求，
//! 仍不合格则按失败处理并退避。
//!
//! 删除会话不等待进行中的标题生成：与删除并发的那次生成写不进去，按会话不再活动处理。

use context_management_contracts::session::MessageExt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use agent_runtime_contracts::TurnAdmissionScope;
use context_management_contracts::BoxFuture;
use context_management_contracts::context::context_recap::Language;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{
    MetaChangeDecision, MetaChangePayload, MetaChangeSource, MetaError, MetaValue,
    SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_title::{SessionMetaTitleApi, TitleSource};
use context_management_contracts::session::{Message, MessageBlock};
use core_contracts::CancellationToken;
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelProvider, KernelModelRequest,
    ModelAction, ModelRef, ModelRole, PluginId, RequestId, SessionId, SubjectId, TraceId,
};
use model_access_contracts::services::{LlmRuntime, ModelProviderService};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError};
use model_selection_contracts::services::ModelSelector;
use tracing::Level;

use crate::codeagent::context_recap::config::GlobalLanguageGate;
use crate::codeagent::model_thinking::ThinkingControl;
use crate::codeagent::session_meta::projection::TITLE_PLUGIN_NAME;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_meta_title";

/// 写入方插件名：与 session-meta 旧条目投影共用同一常量，避免两处字面量漂移。
pub const PLUGIN_NAME: &str = TITLE_PLUGIN_NAME;

/// 用户（或系统自动）显式命名的标题字段。
pub const CUSTOM_TITLE: &str = "custom_title";

/// 小模型生成的标题字段。
pub const AI_TITLE: &str = "ai_title";

/// 首条用户提示：显示链的最后回退。
///
/// 字段名同时是 `session.children` 读 `firstPrompt` 的元数据键，取值来自契约常量。
pub const FIRST_PROMPT: &str =
    context_management_contracts::session::session_meta_title::FIRST_PROMPT;

/// 三种标题字段都缺失时调用方使用的占位标题（AR-ST-06 回退链末端）。
pub const DISPLAY_FALLBACK_TITLE: &str = "(session)";

/// 占位标题前缀（AR-ST-05）：无业务语义，不落盘、不阻止 AI 生成。
pub const PLACEHOLDER_TITLE_PREFIXES: [&str; 5] = [
    "TUI session:",
    "TUI:",
    "opentui:",
    "New session",
    "untitled:",
];

/// 标题生成的系统提示词：3-7 词、贴合用户的主要请求。
///
/// 只写「生成标题」时模型会把用户消息当成待回答的提问：短消息被原样抄成标题、长消息被写成一段
/// 解答，落盘后看起来就像「没有生成标题」。因此这里明确禁止照抄与作答，并要求输出 JSON 对象。
const TITLE_PROMPT: &str = "You will generate a short title (3-7 words) for the provided \
    conversation. Ensure it is concise, relevant, and reflects the user's primary request.";

/// 标题生成要求的输出格式：一个只带 `title` 字段的 JSON 对象。
const TITLE_OUTPUT_FORMAT: &str = " Output a single JSON object like {\"title\": \"...\"} and \
    nothing else: one line, no markdown, no explanation, never repeat or quote the user's message \
    verbatim, and never answer the user's question.";

/// 没有偏好语言时的语言约束：与用户使用同一种语言。
const TITLE_LANGUAGE_FOLLOW_USER: &str = " Use the same language as the user.";

/// 候选被判定不可用时，第二次请求追加在描述后面的补充约束。
const TITLE_RETRY_REMINDER: &str = "\n\n(Reminder: output only a single-line JSON object like \
    {\"title\": \"3-7 word title\"} in the requested language. Do not repeat or quote the user's \
    message, do not answer it, no explanations, no markdown.)";

/// 送给模型的描述上限（字符数）：超出时多条消息取尾部，单条消息取头部。
const TITLE_INPUT_MAX_CHARS: usize = 1000;

/// 标题生成的输出 token 上限。
///
/// 上限要留出思考的余量：`baidu/deepseek-v4.1-flash` 这类默认思考的模型把推理 token 也算进
/// 这个预算，取 64 时推理会用完全部预算，正文为空、`finish_reason=length`，每次生成都失败。
/// 同一模型对 1000 字符的描述实测推理约 130~220 token，因此取值大于它；正常路径由
/// [`ThinkingControl`] 先关闭思考，实际只花十余个 token。
const TITLE_OUTPUT_MAX_TOKENS: u64 = 512;

/// 模型调用失败后的退避时长：同一会话在这段时间内不再触发标题生成。
///
/// 失败不落盘，`AiTitlePresent` 门控不会跳过，没有退避时每个轮次都会重发一次注定失败的调用。
const TITLE_RETRY_BACKOFF: Duration = Duration::from_secs(300);

/// 标题候选的字符上限：3-7 个词的标题远小于它，超出说明模型在解释而不是在给标题。
const TITLE_CANDIDATE_MAX_CHARS: usize = 64;

/// 标题候选里不允许出现的内容：markdown 强调、标题符号与代码围栏都说明回复是解释而不是标题。
const TITLE_CANDIDATE_FORBIDDEN: [char; 3] = ['*', '#', '`'];

/// 单次标题生成的时限：超时按没有候选处理，不阻塞调用方。
const TITLE_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// 显示链上的一个标题字段（AR-ST-06）。字段名与降级规则都挂在本枚举上。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TitleField {
    /// 用户（或系统自动）显式命名；占位标题按缺失降级。
    Custom,
    /// 小模型生成。
    Ai,
    /// 首条用户提示。
    FirstPrompt,
}

impl TitleField {
    /// 显示优先级：顺序即显示链，`(session)` 回退由调用方负责。
    pub const DISPLAY_ORDER: [TitleField; 3] = [Self::Custom, Self::Ai, Self::FirstPrompt];

    /// 元数据字段名。
    fn name(self) -> &'static str {
        match self {
            Self::Custom => CUSTOM_TITLE,
            Self::Ai => AI_TITLE,
            Self::FirstPrompt => FIRST_PROMPT,
        }
    }

    /// 字段值是否可参与显示：占位标题与空串都按缺失降级。
    fn accept(self, raw: String) -> Option<String> {
        match self {
            Self::Custom => (!is_placeholder_title(&raw)).then_some(raw),
            Self::Ai | Self::FirstPrompt => (!raw.is_empty()).then_some(raw),
        }
    }
}

/// AI 标题生成的前置门控（AR-ST-04）。
///
/// 设计稿的门控①（内存当前标题）与②（落盘 `custom-title`）在本架构是同一份事实，合并为
/// [`Self::CustomTitlePresent`]；③是已有 AI 标题。门控④不是新门控，而是写入前对同一张表的重跑。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GenerationGate {
    /// 门控①/②：已有有效命名（用户或系统自动）→ 不生成候选。
    CustomTitlePresent,
    /// 门控③：已有 AI 标题 → 不重复固化。
    AiTitlePresent,
}

impl GenerationGate {
    /// 生成前依次评估的门控表；顺序即设计编号顺序。
    pub const PRE_WRITE: [GenerationGate; 2] = [Self::CustomTitlePresent, Self::AiTitlePresent];

    /// 该门控读取的字段。
    fn field(self) -> TitleField {
        match self {
            Self::CustomTitlePresent => TitleField::Custom,
            Self::AiTitlePresent => TitleField::Ai,
        }
    }
}

/// 标题字段的进程级门面：标题数据的所有读写都经 `session-meta`，本类型不缓存标题。
#[derive(Clone)]
pub struct SessionMetaTitle {
    meta: Arc<SessionMetaService>,
    /// 模型目录（`codeagent.model.catalog`）；缺席时 `ai_title` 只能由调用方经
    /// [`Self::save_ai_title`] 显式提供。
    catalog: Option<Arc<LlmRuntime>>,
    /// 单次模型调用的时限。
    call_timeout: Duration,
    /// 正在生成标题的会话：同一会话同时只有一次生成。
    in_flight: Arc<Mutex<BTreeSet<SessionId>>>,
    /// 失败退避：会话 -> 允许再次尝试生成的时间点。只保留仍在退避期内的会话。
    retry_after: Arc<Mutex<BTreeMap<SessionId, Instant>>>,
    /// 失败退避时长；测试可以缩短。
    retry_backoff: Duration,
    /// 在途生成结束时唤醒 [`Self::wait_pending_title`] 的等待者（删除会话前等待标题落地）。
    idle: Arc<Notify>,
    /// 选模服务：小模型按用户/部署的模型选择解析（`ModelSelection`），与轮次共用同一套选择。
    model_selector: Option<Arc<ModelSelector>>,
    /// 偏好语言（配置总表 `language`）：在场时标题按该语言生成，缺席时沿用用户消息的语言。
    language: Option<Arc<dyn GlobalLanguageGate>>,
}

/// 一次 AI 标题生成的独占凭证：drop 时把会话从在途集合里移除。
///
/// 凭证与生成任务同生命周期，因此取消、失败与任务被丢弃都会释放它，不会留下卡住的会话。
pub struct GenerationGuard {
    session_id: SessionId,
    in_flight: Arc<Mutex<BTreeSet<SessionId>>>,
    idle: Arc<Notify>,
}

impl Drop for GenerationGuard {
    fn drop(&mut self) {
        lock_in_flight(&self.in_flight).remove(&self.session_id);
        self.idle.notify_waiters();
    }
}

/// 在途集合的互斥锁：中毒时取回内部数据，避免一次 panic 永久挡住后续生成。
fn lock_in_flight(
    in_flight: &Mutex<BTreeSet<SessionId>>,
) -> std::sync::MutexGuard<'_, BTreeSet<SessionId>> {
    in_flight
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 退避表的互斥锁：中毒时同样取回内部数据。
fn lock_retry_after(
    retry_after: &Mutex<BTreeMap<SessionId, Instant>>,
) -> std::sync::MutexGuard<'_, BTreeMap<SessionId, Instant>> {
    retry_after
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl SessionMetaTitle {
    /// 用 session-meta 服务句柄构造；不接入模型目录，[`Self::generate_title`] 不会生成标题。
    pub fn new(meta: Arc<SessionMetaService>) -> Self {
        Self {
            meta,
            catalog: None,
            call_timeout: TITLE_CALL_TIMEOUT,
            in_flight: Arc::default(),
            retry_after: Arc::default(),
            retry_backoff: TITLE_RETRY_BACKOFF,
            idle: Arc::default(),
            model_selector: None,
            language: None,
        }
    }

    /// 接入模型目录：[`Self::generate_title`] 经 `catalog` 选模并调用。
    pub fn with_catalog(meta: Arc<SessionMetaService>, catalog: Arc<LlmRuntime>) -> Self {
        Self {
            catalog: Some(catalog),
            ..Self::new(meta)
        }
    }

    /// 接入选模服务：小模型经 `ModelSelection` 按用户/部署的模型选择解析。
    ///
    /// 选模服务缺席时标题生成只记调试日志、不发起调用；它与模型目录配合使用：选择器决定
    /// 「用哪个模型」，目录负责把模型解析成可调用的 Provider。
    pub fn with_model_selector(mut self, selector: Arc<ModelSelector>) -> Self {
        self.model_selector = Some(selector);
        self
    }

    /// 接入偏好语言（配置总表 `language`）：标题按该语言生成。
    ///
    /// 端口缺席时不做语言约束，提示词要求「与用户使用同一种语言」。
    pub fn with_global_language_gate(mut self, gate: Arc<dyn GlobalLanguageGate>) -> Self {
        self.language = Some(gate);
        self
    }

    /// 领取一次生成的独占凭证；同一会话已有生成在途时返回 `None`。
    ///
    /// 调用方在触发点领取（在起后台任务之前），凭证随生成一起移动到后台任务里，
    /// 生成结束、被取消或任务被丢弃时由 [`GenerationGuard`] 释放。
    pub fn try_begin_generation(&self, session_id: &SessionId) -> Option<GenerationGuard> {
        let mut in_flight = lock_in_flight(&self.in_flight);
        if !in_flight.insert(session_id.clone()) {
            return None;
        }
        Some(GenerationGuard {
            session_id: session_id.clone(),
            in_flight: Arc::clone(&self.in_flight),
            idle: Arc::clone(&self.idle),
        })
    }

    /// 会话关闭或删除：丢弃该会话的失败退避记录。
    pub fn forget_session(&self, session_id: &SessionId) {
        lock_retry_after(&self.retry_after).remove(session_id);
    }

    /// 这个会话是否有标题生成在途。
    fn is_generating(&self, session_id: &SessionId) -> bool {
        lock_in_flight(&self.in_flight).contains(session_id)
    }

    /// 这个会话是否还落在失败退避期内；顺手丢掉已经过期的记录。
    fn in_retry_backoff(&self, session_id: &SessionId) -> bool {
        let mut retry_after = lock_retry_after(&self.retry_after);
        match retry_after.get(session_id) {
            Some(deadline) if *deadline > Instant::now() => true,
            Some(_) => {
                retry_after.remove(session_id);
                false
            }
            None => false,
        }
    }

    /// 记一次失败退避：该会话在 [`Self::retry_backoff`] 之内不再发起生成。
    ///
    /// 同时清掉已经过期的条目，让这张表只装仍在退避期内的会话。
    fn defer_retry(&self, session_id: &SessionId) {
        let mut retry_after = lock_retry_after(&self.retry_after);
        let now = Instant::now();
        retry_after.retain(|_, deadline| *deadline > now);
        retry_after.insert(session_id.clone(), now + self.retry_backoff);
    }

    /// 标题显示链（AR-ST-06）：按 [`TitleField::DISPLAY_ORDER`] 取第一个有效值。
    ///
    /// 全部缺失时返回 `None`，由调用方回退到 [`DISPLAY_FALLBACK_TITLE`]——回退是展示语义，
    /// 不属于字段事实。
    pub async fn title(&self, session_id: &SessionId) -> Result<Option<String>, MetaError> {
        for field in TitleField::DISPLAY_ORDER {
            if let Some(title) = self.read_field(session_id, field).await? {
                return Ok(Some(title));
            }
        }
        Ok(None)
    }

    /// 会话创建时按创建请求里的 `title` 设置标题；请求没有给出非空 `title` 时不做任何事。
    ///
    /// 标题由创建接口的调用方给出，按用户命名处理（`TitleSource::User`），优先于首条消息
    /// 和 AI 生成的标题。
    pub async fn on_session_created(
        &self,
        session_id: &SessionId,
        params: &BTreeMap<String, serde_json::Value>,
    ) -> Result<(), MetaError> {
        match params.get("title") {
            Some(serde_json::Value::String(title)) => {
                self.save_custom_title(session_id, title, TitleSource::User, None)
                    .await
            }
            _ => Ok(()),
        }
    }

    /// 用户（`TitleSource::User`）或系统自动（`TitleSource::Auto`）设置显示标题。
    ///
    /// 占位标题跳过落盘（AR-ST-05）；`Auto` 来源在已有有效非占位标题时被拒绝，用户命名优先
    /// （AR-ST-04 前置门控）。`full_path` 是源码跨会话写文件的参数，目标态事实按会话经
    /// session-meta 提交，保留参数只为契约兼容。
    ///
    /// 用户命名面向列表里的全部会话，走 session-meta 的离线写入：会话未在本进程打开时（服务
    /// 重启后尚未加载，或已经关闭）同样生效。自动生成只发生在活跃会话的轮次里，保持普通写入。
    pub async fn save_custom_title(
        &self,
        session_id: &SessionId,
        title: &str,
        source: TitleSource,
        full_path: Option<PathBuf>,
    ) -> Result<(), MetaError> {
        let _ = full_path;
        let title = title.trim();
        if is_placeholder_title(title) {
            return Ok(());
        }
        let detached = source == TitleSource::User;
        if source == TitleSource::Auto
            && self
                .read_field(session_id, TitleField::Custom)
                .await?
                .is_some()
        {
            return Err(rejected(
                CUSTOM_TITLE,
                "user title takes precedence over auto title",
            ));
        }
        self.set_text(session_id, CUSTOM_TITLE, title, detached)
            .await
    }

    /// 记录首条用户提示，作为显示链的最后回退。
    ///
    /// 三个标题字段各自独立存储：本方法只写 `first_prompt`，与 `custom_title`、`ai_title`
    /// 互不覆盖。落盘时机由 [`Self::on_turn_started`] 决定（首次轮次开始时写一次）。
    pub async fn save_first_prompt(
        &self,
        session_id: &SessionId,
        prompt: &str,
    ) -> Result<(), MetaError> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Ok(());
        }
        self.set_text(session_id, FIRST_PROMPT, prompt, false).await
    }

    /// 固化小模型给出的 AI 标题候选。
    ///
    /// 门控①②③在生成前判断，门控④在写入前做终点复查：小模型调用期间用户可能已经重命名。
    /// 返回 `Ok(false)` 表示候选被跳过、没有落盘：空白与占位标题（如 "New session"）不固化，
    /// 否则会话查询会优先显示占位值，后续轮次又会被 `AiTitlePresent` 门控跳过。
    ///
    /// 若写入仍被 `pre/session-meta-change` 拦下（并发 rename 恰好落在复查与其后），按跳过处理，
    /// 不固化偶发竞争结果。
    pub async fn save_ai_title(
        &self,
        session_id: &SessionId,
        candidate: &str,
    ) -> Result<bool, MetaError> {
        let candidate = candidate.trim();
        if candidate.is_empty() {
            return Ok(false);
        }
        // 占位标题（如 "New session"、"untitled:"）不能成为 AI 标题：会话查询会优先显示它，
        // 后续轮次又会被 AiTitlePresent 门控跳过，等于把占位值固化下来。
        if is_placeholder_title(candidate) {
            agent_telemetry::event!(
                Debug,
                "session_meta_title_candidate_placeholder",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_meta_title_candidate_placeholder"
            );
            return Ok(false);
        }
        if self
            .any_gate_blocks(session_id, &GenerationGate::PRE_WRITE)
            .await?
        {
            return Ok(false);
        }
        if self.recheck_before_write(session_id).await? {
            return Ok(false);
        }
        match self.set_text(session_id, AI_TITLE, candidate, false).await {
            Ok(()) => Ok(true),
            Err(MetaError::Rejected { reason, .. }) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_title_ai_title_rejected",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    reason,
                    "session_meta_title_ai_title_rejected"
                );
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// 生成会话的 AI 标题并固化：先过门控①②③，固化时由 [`Self::save_ai_title`] 复查门控④。
    ///
    /// `conversation` 是从会话消息视图抽出的对话文本。它以 `/` 开头时是斜杠命令，直接取
    /// 命令名作标题，不调用模型。其余描述截断到 `TITLE_INPUT_MAX_CHARS` 个字符后交给响应
    /// `ModelRole::Small` 的模型：经选模服务解析（会话没有选模记录时退回部署默认），再由模型
    /// 目录把模型解析成可调用的 Provider。`signal` 发出取消时中止模型调用。
    ///
    /// 返回固化的标题。被门控跳过、轮次已取消、目录或模型不可用、模型失败、超时或回复不是
    /// 可用的标题时返回 `None`，这些情况都不落盘；只有 session-meta 读写失败才返回 `Err`。
    pub async fn generate_title(
        &self,
        session_id: &SessionId,
        conversation: &ConversationText,
        signal: &CancellationToken,
    ) -> Result<Option<String>, MetaError> {
        Ok(self
            .generate(session_id, conversation, signal)
            .await?
            .persisted_title())
    }

    /// 轮次开始时生成标题：按会话消息视图 `messages` 抽取对话文本。
    ///
    /// 先确保 `first_prompt` 已按首条用户消息落盘（三个标题字段各自独立存储），再走 AI 生成；
    /// 已有 `ai_title` 或用户命名时由门控跳过生成。
    ///
    /// `generation` 是调用方在触发点经 [`Self::try_begin_generation`] 领取的独占凭证，
    /// 这里一直持有到生成结束，保证同一会话不会并发生成两份标题。生成结果与耗时记一条日志；
    /// session-meta 读写失败记一条告警后按没有标题处理，不影响发布事件的轮次。
    pub async fn on_turn_started(
        &self,
        session_id: &SessionId,
        messages: &[Message],
        signal: &CancellationToken,
        generation: GenerationGuard,
    ) {
        let _generation = generation;
        self.remember_first_prompt(session_id, messages).await;
        let Some(conversation) = ConversationText::from_messages(messages) else {
            return;
        };
        let started = Instant::now();
        match self.generate(session_id, &conversation, signal).await {
            Ok(generation) => generation.record(session_id, started.elapsed()),
            Err(error) => self.log_generation_error(session_id, &error),
        }
    }

    /// 记录首条用户提示：只写 `first_prompt`，已有值时不再重复提交。
    ///
    /// 写入失败只记调试日志，不影响本轮。
    async fn remember_first_prompt(&self, session_id: &SessionId, messages: &[Message]) {
        if let Err(error) = self.store_first_prompt(session_id, messages).await {
            agent_telemetry::event!(
                Debug,
                "session_meta_title_first_prompt_failed",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = crate::diagnostics::meta_error_type(&error),
                "session_meta_title_first_prompt_failed"
            );
        }
    }

    /// `first_prompt` 的落盘：缺失时取消息视图里第一条用户文本，已有值时不覆盖。
    async fn store_first_prompt(
        &self,
        session_id: &SessionId,
        messages: &[Message],
    ) -> Result<(), MetaError> {
        if self
            .read_field(session_id, TitleField::FirstPrompt)
            .await?
            .is_some()
        {
            return Ok(());
        }
        let Some(prompt) = first_user_text(messages) else {
            return Ok(());
        };
        self.save_first_prompt(session_id, &prompt).await
    }

    /// 生成标题的完整流程：失败退避、门控、斜杠透传、截断、模型调用，最后固化候选。
    async fn generate(
        &self,
        session_id: &SessionId,
        conversation: &ConversationText,
        signal: &CancellationToken,
    ) -> Result<Generation, MetaError> {
        // 上一次模型调用失败后按会话退避：失败不落盘，不给退避就会每轮重发一次注定失败的调用。
        if self.in_retry_backoff(session_id) {
            agent_telemetry::event!(
                Debug,
                "session_meta_title_retry_backoff",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_meta_title_retry_backoff"
            );
            return Ok(Generation::Skipped);
        }
        if self
            .any_gate_blocks(session_id, &GenerationGate::PRE_WRITE)
            .await?
        {
            return Ok(Generation::Skipped);
        }
        if let Some(command) = slash_command_title(&conversation.texts()[0]) {
            return Ok(Generation::PassedThrough {
                title: self.persist(session_id, command).await?,
            });
        }
        let description = conversation.description();
        let input_chars = description.chars().count();
        let ModelAttempt {
            model,
            failed,
            candidate,
        } = self.ask_model(session_id, &description, signal).await;
        let title = match candidate {
            // 模型回复到达后再复查一次取消：调用期间轮次可能已经取消，此时不固化候选。
            Some(_) if signal.is_cancelled() => {
                agent_telemetry::event!(
                    Debug,
                    "session_meta_title_generation_cancelled",
                    session_id = session_id.as_str(),
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "session_meta_title_generation_cancelled"
                );
                None
            }
            Some(candidate) => self.persist(session_id, candidate).await?,
            None => None,
        };
        Ok(Generation::Generated {
            model,
            failed,
            title,
            input_chars,
        })
    }

    /// session-meta 读写失败：会话已关闭或删除按预期处理，其余记告警。
    fn log_generation_error(&self, session_id: &SessionId, error: &MetaError) {
        if matches!(error, MetaError::NotActive { .. }) {
            return;
        }
        agent_telemetry::event!(
            Warn,
            "session_meta_title_generation_failed",
            session_id = session_id.as_str(),
        );
        tracing::warn!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            "error.type" = crate::diagnostics::meta_error_type(error),
            "session_meta_title_generation_failed"
        );
    }

    /// 固化候选并返回落盘的标题；被门控④或 `pre/session-meta-change` 拦下时返回 `None`。
    async fn persist(
        &self,
        session_id: &SessionId,
        candidate: String,
    ) -> Result<Option<String>, MetaError> {
        Ok(self
            .save_ai_title(session_id, &candidate)
            .await?
            .then_some(candidate))
    }

    /// 让小模型根据 `description` 生成标题候选（AR-ST-02）。目录或模型不可用、调用失败、
    /// 超时、轮次取消、回复不是可用的标题时没有候选；失败与超时属于预期内的运维失败，记
    /// warn 而不是 error，不向上抛错，并给该会话记一次失败退避。
    ///
    /// 标题只要一段短文本，[`ThinkingControl::ALL`] 依次尝试关闭思考、最低推理强度与不控制：
    /// 思考模型的推理 token 也算进输出预算，不关思考会把预算花光，正文为空导致生成失败。
    async fn ask_model(
        &self,
        session_id: &SessionId,
        description: &str,
        signal: &CancellationToken,
    ) -> ModelAttempt {
        let Some(selector) = self.model_selector.as_ref() else {
            agent_telemetry::event!(
                Debug,
                "session_meta_title_selection_absent",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_meta_title_selection_absent"
            );
            return ModelAttempt::unavailable();
        };
        // 小模型经选模服务解析：用户为该会话固定的模型、部署的小模型角色都从这里生效。
        // 会话还没有任何选模记录时（新会话、尚未显式选择）退回部署默认，与轮次准入一致。
        let scoped = selector.resolve_role(
            ModelRole::Small,
            Some(session_id.as_str()),
            Some(TurnAdmissionScope::Launcher),
        );
        let model = match scoped.or_else(|error| match error {
            ModelSelectionError::SessionNotFound | ModelSelectionError::ModelUnavailable => {
                selector.resolve_role(ModelRole::Small, None, Some(TurnAdmissionScope::Launcher))
            }
            other => Err(other),
        }) {
            Ok(model) => model,
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "session_meta_title_model_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = "model_selection",
                    "session_meta_title_model_unavailable"
                );
                return ModelAttempt::unavailable();
            }
        };
        let Some(catalog) = self.catalog.as_ref() else {
            agent_telemetry::event!(
                Debug,
                "session_meta_title_catalog_absent",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_meta_title_catalog_absent"
            );
            return ModelAttempt::unavailable();
        };
        let Some(provider) = catalog.resolve(&model) else {
            agent_telemetry::event!(
                Warn,
                "session_meta_title_model_unavailable",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                model = %model.model_id,
                "session_meta_title_model_unavailable"
            );
            return ModelAttempt::unavailable();
        };
        // 偏好语言（配置总表 `language`）在场时按它出标题；读不到就沿用用户消息的语言。
        let language = match self.language.as_ref() {
            Some(gate) => gate.language(session_id).await,
            None => None,
        };
        agent_telemetry::event!(
            Debug,
            "session_meta_title_language",
            session_id = session_id.as_str(),
        );
        tracing::debug!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            has_language = language.is_some(),
            "session_meta_title_language"
        );
        // 候选不合格时补一次带更硬约束的请求：模型偶尔会把用户消息抄成标题或写成一段解答，
        // 这类候选落盘后看起来就像「没有生成标题」。
        let mut reminded = false;
        loop {
            let messages = title_messages(description, language.as_ref(), reminded);
            let text = match self
                .title_reply(&provider, &model, session_id, &messages, signal)
                .await
            {
                ReplyOutcome::Text(text) => text,
                ReplyOutcome::NotText => {
                    agent_telemetry::event!(
                        Debug,
                        "session_meta_title_reply_unusable",
                        session_id = session_id.as_str(),
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        "session_meta_title_reply_unusable"
                    );
                    return ModelAttempt::with_model(model);
                }
                ReplyOutcome::Cancelled => return ModelAttempt::with_model(model),
                ReplyOutcome::Failed => {
                    self.defer_retry(session_id);
                    return ModelAttempt::with_model(model).failed();
                }
            };
            match title_text(&text).and_then(|body| title_candidate(&body, description)) {
                Ok(candidate) => return ModelAttempt::with_model(model).candidate(candidate),
                Err(reason) if !reminded => {
                    agent_telemetry::event!(
                        Debug,
                        "session_meta_title_candidate_rejected",
                        session_id = session_id.as_str(),
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        reason,
                        "session_meta_title_candidate_rejected"
                    );
                    reminded = true;
                }
                Err(reason) => {
                    agent_telemetry::event!(
                        Warn,
                        "session_meta_title_candidate_rejected",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        model = %model.model_id,
                        reason,
                        "session_meta_title_candidate_rejected"
                    );
                    self.defer_retry(session_id);
                    return ModelAttempt::with_model(model).failed();
                }
            }
        }
    }

    /// 发一次标题请求，返回模型正文或失败形态。
    ///
    /// 标题只要一段短文本，思考会白占输出预算：先请求关闭思考，模型不支持时按
    /// [`ThinkingControl::ALL`] 降级。其余失败不换控制重试。
    async fn title_reply(
        &self,
        provider: &ModelProviderService,
        model: &ModelRef,
        session_id: &SessionId,
        messages: &[KernelMessage],
        signal: &CancellationToken,
    ) -> ReplyOutcome {
        for (attempt, control) in ThinkingControl::ALL.iter().copied().enumerate() {
            let request = KernelModelRequest {
                messages,
                remaining_tokens: TITLE_OUTPUT_MAX_TOKENS,
                remaining_cost_micros: 0,
            };
            let overrides = control.overrides();
            // 轮次取消优先于模型回复：已取消时不再发起调用。
            let reply = tokio::select! {
                biased;
                _ = signal.cancelled() => {
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        "session_meta_title_generation_cancelled"
                    );
                    return ReplyOutcome::Cancelled;
                }
                reply = tokio::time::timeout(
                    self.call_timeout,
                    overrides.scope(provider.complete(request, self.call_context(session_id))),
                ) => reply,
            };
            match reply {
                Ok(Ok(reply)) => {
                    return match reply.action {
                        ModelAction::Final(text) => ReplyOutcome::Text(text),
                        ModelAction::TextTool(_) => ReplyOutcome::NotText,
                    };
                }
                Ok(Err(failure))
                    if attempt + 1_usize < ThinkingControl::ALL.len()
                        && failure.category == ErrorCategory::Validation =>
                {
                    agent_telemetry::event!(
                        Debug,
                        "session_meta_title_thinking_control_rejected",
                        session_id = session_id.as_str(),
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        model = %model.model_id,
                        control = control.name(),
                        "session_meta_title_thinking_control_rejected"
                    );
                }
                Ok(Err(failure)) => {
                    if expected_operational_failure(failure.category) {
                        agent_telemetry::event!(
                            Warn,
                            "session_meta_title_model_failed",
                            session_id = session_id.as_str(),
                        );
                        tracing::event!(
                            target: LOG_TARGET,
                            Level::WARN,
                            session_id = session_id.as_str(),
                            model = %model.model_id,
                            category = ?failure.category,
                            "session_meta_title_model_failed"
                        );
                    } else {
                        agent_telemetry::event!(
                            Error,
                            "session_meta_title_model_failed",
                            session_id = session_id.as_str(),
                        );
                        tracing::event!(
                            target: LOG_TARGET,
                            Level::ERROR,
                            session_id = session_id.as_str(),
                            model = %model.model_id,
                            category = ?failure.category,
                            "session_meta_title_model_failed"
                        );
                    }
                    return ReplyOutcome::Failed;
                }
                Err(_) => {
                    agent_telemetry::event!(
                        Warn,
                        "session_meta_title_model_timed_out",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        model = %model.model_id,
                        "session_meta_title_model_timed_out"
                    );
                    return ReplyOutcome::Failed;
                }
            }
        }
        ReplyOutcome::Failed
    }

    /// 标题调用的上下文：以本插件为调用主体，不属于任何轮次，只尝试一次，并带上会话标识。
    fn call_context(&self, session_id: &SessionId) -> CallContext {
        let id = uuid::Uuid::new_v4().to_string();
        let mut context = CallContext::new(
            RequestId::new(id.clone()),
            TraceId::new(id),
            Instant::now() + self.call_timeout,
            SubjectId::from(PLUGIN_NAME),
        );
        context.session_id = Some(session_id.clone());
        context.plugin_id = Some(PluginId::from(PLUGIN_NAME));
        context.enforce_model_single_shot();
        context.set_model_max_attempts(NonZeroU32::MIN);
        context
    }

    /// `pre/session-meta-change` 上的门控：用户命名后拒绝 `ai_title` 的覆盖写（AR-ST-04）。
    ///
    /// 读取不到用户命名时同样拒绝——小模型超时/限速/投影故障属于预期运维失败，不固化偶发
    /// 结果比覆盖用户命名安全（AR-ST-02）。
    pub async fn guard_change_pre(&self, payload: &MetaChangePayload) -> MetaChangeDecision {
        if !is_ai_title_overwrite(payload) {
            return MetaChangeDecision::Allow;
        }
        match self
            .read_field(&payload.session_id, TitleField::Custom)
            .await
        {
            Ok(None) => MetaChangeDecision::Allow,
            Ok(Some(_)) => rejection("user title takes precedence over generated title"),
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_title_gate_projection_unavailable",
                    session_id = payload.session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = payload.session_id.as_str(),
                    "error.type" = crate::diagnostics::meta_error_type(&error),
                    "session_meta_title_gate_projection_unavailable"
                );
                rejection(format!("title projection unavailable: {error:?}"))
            }
        }
    }

    /// 单一门控评估：字段有效即拦截，`true` 表示本次生成应跳过。
    async fn gate_blocks(
        &self,
        session_id: &SessionId,
        gate: GenerationGate,
    ) -> Result<bool, MetaError> {
        Ok(self.read_field(session_id, gate.field()).await?.is_some())
    }

    /// 依次评估门控表：任一命中即拦截（顺序见 [`GenerationGate::PRE_WRITE`]）。
    async fn any_gate_blocks(
        &self,
        session_id: &SessionId,
        gates: &[GenerationGate],
    ) -> Result<bool, MetaError> {
        for gate in gates {
            if self.gate_blocks(session_id, *gate).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 门控④：写前终点复查——小模型调用耗时期间用户可能已经重命名，落盘前重跑门控表。
    async fn recheck_before_write(&self, session_id: &SessionId) -> Result<bool, MetaError> {
        self.any_gate_blocks(session_id, &GenerationGate::PRE_WRITE)
            .await
    }

    /// 读取一个字段的有效显示值：缺失、类型不符或占位降级都返回 `None`。
    async fn read_field(
        &self,
        session_id: &SessionId,
        field: TitleField,
    ) -> Result<Option<String>, MetaError> {
        let Some(raw) = self.text_field(session_id, field.name()).await? else {
            return Ok(None);
        };
        Ok(field.accept(raw))
    }

    /// 读取一个字段的原始文本值；非字符串值按缺失处理并留下可诊断的告警。
    async fn text_field(
        &self,
        session_id: &SessionId,
        name: &str,
    ) -> Result<Option<String>, MetaError> {
        match self
            .meta
            .api
            .get_session_meta(session_id, PLUGIN_NAME, name)
            .await?
        {
            Some(MetaValue::String(text)) => Ok(Some(text)),
            Some(_) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_title_field_not_text",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    field = name,
                    "error.type" = "type_mismatch",
                    "session_meta_title_field_not_text"
                );
                Ok(None)
            }
            None => Ok(None),
        }
    }

    /// 以本插件身份写入一个字段；`detached` 为真时会话未在本进程打开时同样生效（离线写入）。
    async fn set_text(
        &self,
        session_id: &SessionId,
        name: &str,
        value: &str,
        detached: bool,
    ) -> Result<(), MetaError> {
        let params = SetSessionMetaParams {
            session_id: session_id.clone(),
            plugin_name: PLUGIN_NAME.to_owned(),
            name: name.to_owned(),
            value: MetaValue::String(value.to_owned()),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        };
        let written = if detached {
            self.meta.api.set_session_meta_detached(params)
        } else {
            self.meta.api.set_session_meta(params)
        };
        written.await.map(|_| ())
    }
}

/// 占位标题判定：trim 后为空，或以 [`PLACEHOLDER_TITLE_PREFIXES`] 任一前缀开头。
fn is_placeholder_title(title: &str) -> bool {
    let title = title.trim();
    title.is_empty()
        || PLACEHOLDER_TITLE_PREFIXES
            .iter()
            .any(|prefix| title.starts_with(prefix))
}

/// 标题生成的输入描述：从会话消息视图抽出的对话文本，每条来自一条会话消息（AR-ST-01）。
///
/// 只取用户与助手的对话、命令消息里的文本块；系统与工具消息、附件、钩子结果与各类边界
/// 消息，以及思考、工具调用、工具结果等非文本块都不参与。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationText {
    texts: Vec<String>,
}

impl ConversationText {
    /// 从消息视图抽取描述：每条来自一条会话消息。没有对话文本时返回 `None`。
    ///
    /// 轮次开始时本轮用户输入已经通过 `append_user_input` 写进会话，所以描述直接取消息视图
    /// 即可，不需要额外补本轮输入。
    pub fn from_messages(messages: &[Message]) -> Option<Self> {
        let texts = messages.iter().filter_map(message_text).collect::<Vec<_>>();
        (!texts.is_empty()).then_some(Self { texts })
    }

    /// 每条文本相当于一条消息；全是空白时返回 `None`。
    #[cfg(test)]
    fn from_texts(texts: &[&str]) -> Option<Self> {
        let texts = texts
            .iter()
            .map(|text| text.trim())
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        (!texts.is_empty()).then_some(Self { texts })
    }

    /// 组成描述的对话文本，按消息顺序。
    pub fn texts(&self) -> &[String] {
        &self.texts
    }

    /// 送给模型的描述：多条消息用换行拼接后取尾部（最近上下文优先），单条消息取头部。
    fn description(&self) -> Cow<'_, str> {
        match self.texts.as_slice() {
            [single] => Cow::Borrowed(truncate_description(single, false)),
            _ => {
                let joined = self.texts.join("\n");
                Cow::Owned(truncate_description(&joined, true).to_owned())
            }
        }
    }
}

/// 一条会话消息里可用于生成标题的文本：用户或助手的对话、命令消息中的文本块；hook 结果不算对话。
fn message_text(message: &Message) -> Option<String> {
    let body = match message {
        Message::User(body) | Message::Assistant(body) => body,
        _ => return None,
    };
    if body.subtype.as_deref() == Some(crate::codeagent::session::codec::HOOK_RESULT_SUBTYPE) {
        return None;
    }
    let text = message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// 标题存储里的 `first_prompt`：消息视图里第一条用户消息的对话文本。
fn first_user_text(messages: &[Message]) -> Option<String> {
    messages.iter().find_map(|message| {
        if matches!(message, Message::User(_)) {
            message_text(message)
        } else {
            None
        }
    })
}

/// 一次模型调用的结果：实际使用的模型、调用是否失败（含超时），以及模型给出的候选。
struct ModelAttempt {
    /// 目录或模型不可用、没有发起调用时为 `None`。
    model: Option<ModelRef>,
    failed: bool,
    candidate: Option<String>,
}

impl ModelAttempt {
    fn unavailable() -> Self {
        Self {
            model: None,
            failed: false,
            candidate: None,
        }
    }

    fn with_model(model: ModelRef) -> Self {
        Self {
            model: Some(model),
            failed: false,
            candidate: None,
        }
    }

    fn failed(mut self) -> Self {
        self.failed = true;
        self
    }

    fn candidate(mut self, candidate: String) -> Self {
        self.candidate = Some(candidate);
        self
    }
}

/// 一次标题请求的结果形态。
#[derive(Debug)]
enum ReplyOutcome {
    /// 模型给出了正文。
    Text(String),
    /// 模型回复的不是文本（例如工具调用），不能当标题。
    NotText,
    /// 轮次已取消，本次调用作废。
    Cancelled,
    /// 调用失败或超时。
    Failed,
}

/// 一次标题生成的经过与结果，用来记录可观测信息。
#[derive(Debug)]
enum Generation {
    /// 已有有效标题（门控①②③），没有生成。
    Skipped,
    /// 斜杠命令透传：没有调用模型；`title` 为 `None` 表示固化时被拦下。
    PassedThrough { title: Option<String> },
    /// 交给了模型：`model` 为 `None` 表示目录或模型不可用，没有实际发起调用；`failed`
    /// 表示调用失败或超时；`title` 为 `None` 表示没有固化标题。
    Generated {
        model: Option<ModelRef>,
        failed: bool,
        title: Option<String>,
        input_chars: usize,
    },
}

impl Generation {
    /// 固化的标题。
    fn persisted_title(self) -> Option<String> {
        match self {
            Self::Skipped => None,
            Self::PassedThrough { title } | Self::Generated { title, .. } => title,
        }
    }

    /// 记一条生成结果（设计稿的标题生成可观测项）。标题是模型回复，只记长度不记内容。
    fn record(self, session_id: &SessionId, elapsed: Duration) {
        let session_id = session_id.as_str();
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        match self {
            // 被门控跳过、或目录/模型不可用而没有发起调用：每一轮都可能这样，属于正常流程；
            // 后者的具体原因已由 `ask_model` 记录，这里不重复。
            Self::Skipped | Self::Generated { model: None, .. } => {}
            Self::PassedThrough { title } => {
                agent_telemetry::event!(
                    Info,
                    "session_meta_title_generation",
                    session_id = &session_id,
                );
                tracing::info!(
                    target: LOG_TARGET,
                    session_id,
                    slash_passthrough = true,
                    elapsed_ms,
                    output_chars = title.as_deref().map_or(0, |title| title.chars().count()),
                    result = outcome(title.is_some(), false),
                    "session_meta_title_generation"
                )
            }
            Self::Generated {
                model: Some(model),
                failed,
                title,
                input_chars,
            } => {
                agent_telemetry::event!(
                    Info,
                    "session_meta_title_generation",
                    session_id = &session_id,
                );
                tracing::info!(
                    target: LOG_TARGET,
                    session_id,
                    slash_passthrough = false,
                    model = %model.model_id,
                    input_chars,
                    elapsed_ms,
                    output_chars = title.as_deref().map_or(0, |title| title.chars().count()),
                    result = outcome(title.is_some(), failed),
                    "session_meta_title_generation"
                )
            }
        }
    }
}

/// 可观测记录里的结果：固化了标题为 success，模型调用失败为 fail，其余为 null。
fn outcome(persisted: bool, failed: bool) -> &'static str {
    if persisted {
        "success"
    } else if failed {
        "fail"
    } else {
        "null"
    }
}

/// 小模型的超时、限速、网络不可用与过载属于预期内的运维失败（AR-ST-02）。
fn expected_operational_failure(category: ErrorCategory) -> bool {
    matches!(
        category,
        ErrorCategory::Timeout
            | ErrorCategory::Cancelled
            | ErrorCategory::Unavailable
            | ErrorCategory::RateLimited
            | ErrorCategory::QueueFull
            | ErrorCategory::ResourceExhausted
    )
}

/// 斜杠命令的透传标题：命令名，即 `/` 之后第一个词。不是斜杠命令时返回 `None`。
fn slash_command_title(description: &str) -> Option<String> {
    let command = description.strip_prefix('/')?;
    command.split_whitespace().next().map(str::to_owned)
}

/// 描述超过 [`TITLE_INPUT_MAX_CHARS`] 个字符时截断：`multi_message` 为真取尾部，否则取头部。
fn truncate_description(description: &str, multi_message: bool) -> &str {
    let count = description.chars().count();
    if count <= TITLE_INPUT_MAX_CHARS {
        return description;
    }
    if multi_message {
        &description[character_index(description, count - TITLE_INPUT_MAX_CHARS)..]
    } else {
        &description[..character_index(description, TITLE_INPUT_MAX_CHARS)]
    }
}

/// 第 `position` 个字符的字节下标；超出长度时返回字节长度。
fn character_index(text: &str, position: usize) -> usize {
    text.char_indices()
        .nth(position)
        .map_or(text.len(), |(index, _)| index)
}

/// 一次标题请求的消息：系统提示词（含输出格式与语言约束）+ 对话描述；`reminded` 为真时在
/// 描述后追加更硬的格式约束。
fn title_messages(
    description: &str,
    language: Option<&Language>,
    reminded: bool,
) -> Vec<KernelMessage> {
    let language = match language {
        Some(language) => format!(" Write the title in {}.", language.0),
        None => TITLE_LANGUAGE_FOLLOW_USER.to_owned(),
    };
    let user = if reminded {
        format!("{description}{TITLE_RETRY_REMINDER}")
    } else {
        description.to_owned()
    };
    vec![
        KernelMessage::System(format!("{TITLE_PROMPT}{language}{TITLE_OUTPUT_FORMAT}")),
        KernelMessage::User(user),
    ]
}

/// 从模型回复里取出标题正文：按 `{"title": "..."}` 解析，模型没按格式时把整段回复当正文，
/// 交给 [`title_candidate`] 的格式关判定。解析失败、`title` 不是字符串或为空都返回拒绝原因。
fn title_text(reply: &str) -> Result<String, &'static str> {
    let trimmed = reply.trim();
    let body = strip_code_fence(trimmed);
    if !body.starts_with('{') {
        // 模型没有按 JSON 输出：仍按裸文本处理，由格式关决定是否可用。
        return Ok(body.to_owned());
    }
    let value: serde_json::Value = serde_json::from_str(body).map_err(|_| "invalid_json")?;
    match value.get("title") {
        Some(serde_json::Value::String(title)) => Ok(title.clone()),
        Some(_) => Err("title_not_a_string"),
        None => Err("missing_title"),
    }
}

/// 去掉包住 JSON 的三反引号代码围栏（含 ```json 标注）；没有围栏时原样返回。
fn strip_code_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    let rest = rest.split_once('\n').map_or(rest, |(_, body)| body);
    rest.strip_suffix("```").map_or(rest, str::trim)
}

/// 把模型回复整理成标题候选并检查格式：去掉首尾成对引号、把空白压缩成单空格，然后拒绝
/// 空串、超长、带 markdown 标记以及照抄对话描述本身的回复，返回拒绝原因。
///
/// 这些形态都说明模型在作答或复述，而不是给标题；落盘后显示出来就像「没有生成标题」。
fn title_candidate(text: &str, description: &str) -> Result<String, &'static str> {
    let text = unquote(text.trim()).trim();
    let title = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err("empty");
    }
    if title.chars().count() > TITLE_CANDIDATE_MAX_CHARS {
        return Err("too_long");
    }
    if title.contains(TITLE_CANDIDATE_FORBIDDEN) {
        return Err("markup");
    }
    if squashed(&title) == squashed(description) {
        return Err("echo");
    }
    Ok(title)
}

/// 去掉全部空白并统一小写，用来判断两条文本是不是同一句话。
fn squashed(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// 去掉一首一尾成对的引号（ASCII 引号与中文引号）；没有成对引号时原样返回。
fn unquote(text: &str) -> &str {
    const PAIRS: [(&str, &str); 6] = [
        ("\"", "\""),
        ("'", "'"),
        ("`", "`"),
        ("\u{201c}", "\u{201d}"),
        ("\u{2018}", "\u{2019}"),
        ("\u{300c}", "\u{300d}"),
    ];
    PAIRS
        .iter()
        .find_map(|(open, close)| text.strip_prefix(open)?.strip_suffix(close))
        .unwrap_or(text)
}

/// 一次 `pre/session-meta-change` 载荷是否在覆盖式写入本插件的 `ai_title`。
fn is_ai_title_overwrite(payload: &MetaChangePayload) -> bool {
    payload.plugin_name == PLUGIN_NAME
        && payload.name == AI_TITLE
        && matches!(payload.source, MetaChangeSource::Set)
        && payload
            .value
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
}

/// 构造被门控拒绝的元数据错误。
fn rejected(name: &str, reason: impl Into<String>) -> MetaError {
    MetaError::Rejected {
        plugin_name: PLUGIN_NAME.to_owned(),
        name: name.to_owned(),
        reason: reason.into(),
    }
}

/// 构造被门控拒绝的 waterfall 决策。
fn rejection(reason: impl Into<String>) -> MetaChangeDecision {
    MetaChangeDecision::Reject {
        reason: reason.into(),
    }
}

impl SessionMetaTitleApi for SessionMetaTitle {
    fn get_title<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<String>, MetaError>> {
        Box::pin(self.title(session_id))
    }

    fn save_custom_title<'a>(
        &'a self,
        session_id: &'a SessionId,
        title: &'a str,
        source: TitleSource,
        full_path: Option<PathBuf>,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(SessionMetaTitle::save_custom_title(
            self, session_id, title, source, full_path,
        ))
    }

    fn wait_pending_title<'a>(
        &'a self,
        session_id: &'a SessionId,
        timeout: Duration,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let wait = async {
                loop {
                    if !self.is_generating(session_id) {
                        return;
                    }
                    let notified = self.idle.notified();
                    tokio::pin!(notified);
                    // 先登记等待再复查在途集合：登记与复查之间结束的生成也会唤醒这里。
                    notified.as_mut().enable();
                    if !self.is_generating(session_id) {
                        return;
                    }
                    notified.await;
                }
            };
            // 到时限直接返回：删除是尽力等待，不取消也不触发生成。
            let _ = tokio::time::timeout(timeout, wait).await;
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_meta_title/tests.rs"]
mod tests;
