//! `context-prompt-suggestion` 的核心：门控全集 + 旁路补全 + 13 项质量过滤，生成下一步用户
//! 输入建议（AR-PSG-01..AR-PSG-07）。
//!
//! 建议生成是**旁路**语义：只读取会话消息视图，结果既不写对话历史、也不写任何缓存，
//! 因此不会破坏前缀缓存。主流程（门控顺序即实现顺序）：
//!
//! 1. 入口 abort 预检（`signal` 已取消 → `aborted`）；
//! 2. 开关第一层：env（[`SuggestionConfig`]）关闭 → `disabled`；
//! 3. 开关第二层：配置服务 `promptSuggestionEnabled`（[`super::settings`]）关闭 → `disabled`；
//! 4. 读会话消息视图（`SessionService::api.get_session_messages`，失败重试一次）；
//! 5. 三重门控：assistant 轮次 `>= 2`、末条 assistant 非 API 错误、cache 未冷；
//! 6. 跨插件门控：计划模式（`plan_mode`，见下）；
//! 7. 直连 `LlmRuntime`（`codeagent.model.catalog`）做一次旁路补全调用；
//! 8. 生成后二次 abort 检查（已取消 → `aborted`）；
//! 9. 结果提取：只接受 `ModelAction::Final` 文本；
//! 10. 质量过滤：13 项检查任一命中即丢弃（[`should_filter_suggestion`]）。
//!
//! # 门控逐条结论（AR-PSG-01 全集）
//!
//! | 门控 | 结论 | 依据 / TODO |
//! |---|---|---|
//! | `disabled`（env 层） | 可落地 | `CODEAGENT3_ENABLE_PROMPT_SUGGESTION`，见 [`super::config`] |
//! | `disabled`（appState 层） | 可落地 | 配置服务的 `promptSuggestionEnabled`，见 [`super::settings`] |
//! | `aborted`（入口预检 + 生成后二次检查） | 可落地 | `suggest_next` 的 `signal` 参数 |
//! | `early_conversation` / `last_response_error` / `cache_cold` | 可落地 | 会话消息视图 |
//! | `plan_mode` | 可落地 | `permission_contracts::SessionPermissionModeQueryService`（`codeagent.permission.session_mode.query`）返回 `"plan"` |
//! | `pending_permission` | 不可落地，保留 `TODO(decision: gate-pending-permission 端口路径 A 还是 B)` | 进行中的交互式待审批状态只在 `permission-approval` 插件的实现 crate 里（`PermissionApprovalService`，服务名 `codeagent.approval.ask`，含 `list_pending_permissions` / `get_pending_permission_asks`），没有上移到任何 contracts crate；本插件不能依赖别的插件的实现 crate。**待用户决定**：A 把只读端口上移 `permission-contracts`，B 由审批插件新增只读服务槽 |
//! | `elicitation_active` | 不可落地，保留 `TODO(gate-elicitation)` | 仓内只有 MCP elicitation 的**回复**端点（`POST /mcp/{name}/elicitation/reply`）与 hook 的 elicitation 效果字段，没有任何「某会话是否有进行中的 elicitation」的查询端口 |
//! | `pendingWorkerRequest` | 不可落地，保留 `TODO(gate-worker)` | 仓内没有 Worker 请求队列的可查询端口（`core-runtime-services` 只有 Worker 宿主的生命周期状态） |
//! | `pendingSandboxRequest` | 不可落地，保留 `TODO(gate-sandbox)` | 仓内没有 Sandbox 请求队列的可查询端口 |
//! | `sdk_no_params` | 不适用 | SDK headless 直推路径（`suggestion-generator.ts`）专属守护；本插件只提供 HTTP 与进程内服务，不承载该路径 |
//! | `rate_limit` | 不实现（死代码） | 设计稿自述：需 `USER_TYPE === "external"`（编译期 define）且 `currentLimits.status !== undefined`，而 `currentLimits` 是模块级字面量、从不更新，编译产物中永不触发（AR-PSG-01） |
//!
//! ## `plan_mode` 读不出状态时的取舍
//!
//! 查询失败（服务缺席、或返回 [`SessionModeQueryError::Unavailable`]）按「读不出状态」处理：
//! 记 `warn` 并**不**抑制，即宁可放行也不静默禁用功能——权限状态是一份可能暂时不可用的
//! 运行态数据，把它当成「处于计划模式」会让功能在权限插件重启期间无声消失，且用户没有任何
//! 可见反馈。反之放行最坏只是多一次旁路补全调用，代价可控。
//!
//! ## `pending_permission` 为什么不能像 `plan_mode` 那样接
//!
//! 依赖方向不允许：`AGENTS.md` 要求业务插件的端口放在 contracts crate、插件之间不得互相
//! 依赖实现 crate，而进行中的交互式待审批状态只有 `codeagent-plugin-permission-approval`
//! 的实现 crate 暴露。`authorization-and-approval-contracts` 的
//! `RuntimeApprovalService::pending(session_id, subject_id)` 虽然进了 contracts，但它是
//! **持久轮次审批**语义（需要 turn/subject 身份），与本门控要问的「这个会话现在有没有一个
//! 等用户点按钮的交互式审批」不是一回事，直接套用会答非所问。两条可行路径：
//!
//! - A：把 `ManagePermissionApproval`（至少 `get_pending_permission_asks` 所需的只读子集）
//!   上移到 `crates/core/contracts/permission-contracts`，本插件按会话查询；
//! - B：由审批插件发布一个只读的服务槽（如「是否存在进行中审批」），本插件只依赖服务槽。
//!
//! 两条路径都需要跨 crate 的契约改动，不在本插件范围内，故保留 TODO。
//!
//! # 重取模式（AR-PSG-06）
//!
//! 设计稿（TypeScript 语境）要求 `getSessionEntry` + 等 `initPromise`：`initPromise` 期间
//! entry 可能被替换，读到被替换的 entry 会得到不一致的状态。本仓没有可变 entry：
//! `SessionService::api.get_session_messages` 是**单次快照读**，返回带修订号的
//! [`MessageView`](context_management_contracts::session::MessageView)；Cordis 的服务引用按
//! 代次发布，会话提供方重新发布会重启本插件，因此「读到被替换的 entry」这一隐患在 Rust 侧
//! 不成立，没有等价物需要接线。
//!
//! 等价语义落地为**有界重试**：首次读取失败时立刻重读一次（不做 sleep），仍失败才按
//! [`REASON_SESSION_STATE`] 抑制。这对应设计稿「重取一次以躲过瞬时替换」的意图，同时保持
//! 「失败不重试第二次」的边界，不会把一次旁路生成拖成读放大。
//!
//! # 可观测（AR-PSG-05 与「建议生成门控」埋点）
//!
//! 设计稿的 `observability.emit` 服务在本仓没有对应端口，当前埋点实现是 `tracing` 结构化
//! 事件（见下表）。日志纪律：固定一句话正文、变化的值放属性；**不记**建议文本、对话正文、
//! 系统提示词与本机绝对路径。
//!
//! | 设计事件 | tracing 事件名 | 级别 | 属性 |
//! |---|---|---|---|
//! | 门控未过（`logSuggestionSuppressed`） | `suggestion_suppressed` | `debug` | `session_id`、`reason` |
//! | 建议生成成功（生成耗时） | `suggestion_generated` | `info` | `session_id`、`model`、`elapsed_ms`、`output_chars` |
//! | 模型调用失败 | `suggestion_model_failed` | `warn` / `error` | `session_id`、`model`、`category` |
//! | 模型调用超时 | `suggestion_model_timed_out` | `warn` | `session_id`、`model` |
//! | 会话消息读不出来 | `suggestion_session_unavailable` | `warn` | `session_id`、`error.type` |
//! | 配置读不出来（回退默认启用） | `suggestion_settings_unavailable` | `debug` | `session_id`、`error.type` |
//! | 配置层或 env 层都没有可用取值（回退默认启用） | `suggestion_settings_default` | `debug` | `session_id` |
//! | 权限模式读不出来（放行） | `suggestion_permission_mode_unavailable` | `warn` | `session_id`、`error.type` |
//!
//! 其余已知缺口逐条标了 TODO：
//! - `TODO(subagent)`：设计稿要求经 `runForkedAgent` ephemeral fork 生成，当前直连补全；
//! - `TODO(design)`：设计稿未抄录的系统提示词与过滤常量原文；
//! - `TODO(route)`：AR-PSG-07 三条入口里本插件已落地服务实例与 HTTP 端点，CLI stop-hook 与
//!   SDK headless 直推两条路径不在本次范围。

use context_management_contracts::session::MessageExt;
use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use context_management_contracts::BoxFuture;
use context_management_contracts::CancellationToken;
use context_management_contracts::context::context_prompt_suggestion::{
    ContextPromptSuggestionApi, PromptSuggestion, SuggestionError,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock};
use core_contracts::ModelRole;
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelProvider, KernelModelRequest,
    ModelAction, ModelRef, PluginId, RequestId, SessionId, SubjectId, TraceId,
};
use model_access_contracts::services::LlmRuntime;
use model_selection_contracts::services::ModelSelector;
use permission_contracts::{QuerySessionPermissionMode, SessionPermissionModeQueryService};
use tracing::Level;

use super::config::SuggestionConfig;
use super::filter::should_filter_suggestion;
use super::settings::PromptSuggestionSettingsSource;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_context_prompt_suggestion";

/// 写入方插件名：调用上下文的主体，也是服务日志的归因方。
pub const PLUGIN_NAME: &str = "context-prompt-suggestion";

/// 建议变体标识：本实现固定产出「用户意图」变体。
///
/// 契约允许 `user_intent` / `stated_intent` 两种取值；设计稿未给出选择规则，
/// 本实现固定 `user_intent`（TODO(design)：接入变体判定后按会话状态选择）。
pub const PROMPT_ID: &str = "user_intent";

/// 建议生成的最少 assistant 轮次（AR-PSG-01，`minAssistantTurns` 硬编码 2）。
pub const MIN_ASSISTANT_TURNS: usize = 2_usize;

/// cache_cold 判定阈值（AR-PSG-01）：末条 assistant 的
/// `input + cache_creation + output` token 超过该值即视为缓存已冷。
pub const CACHE_COLD_TOKEN_LIMIT: u64 = 10_000_u64;

/// 计划模式的权限模式 ID（与 `context_management_contracts::permission_mode_name`
/// 的 `PermissionMode::Plan` 一致）：处于计划模式时用户还在只读规划阶段，不建议下一步输入。
pub const PLAN_MODE_ID: &str = "plan";

/// 旁路补全调用的输出预算（token）。
///
/// TODO(design): 设计稿未给该常量；沿用标题生成的 64 token 口径，只作为预算上限，
/// 不覆盖任何 API 参数（AR-PSG-02 的缓存硬约束②）。
pub const SUGGESTION_OUTPUT_MAX_TOKENS: u64 = 64_u64;

/// 单次建议生成的时限：超时按没有建议处理。
pub const SUGGESTION_CALL_TIMEOUT: Duration = Duration::from_secs(10_u64);

/// 拼进上下文的最近消息条数上限。
///
/// TODO(design): 设计稿只写「最近若干轮」，未给条数；按 20 条自拟。
pub const SUGGESTION_CONTEXT_MAX_MESSAGES: usize = 20_usize;

/// 拼进上下文的字符数上限（超出取尾部，最近上下文优先）。
///
/// TODO(design): 设计稿未给该上限；按 4000 字符自拟。
pub const SUGGESTION_CONTEXT_MAX_CHARS: usize = 4_000_usize;

/// 生成建议的系统提示词。
///
/// TODO(design): 设计稿未给原文；按「只输出一条下一步用户输入」的口径自拟。
const SUGGESTION_PROMPT: &str = "You predict what the user will type next in a coding session. \
    Reply with only that next user message: one short line, no quotes, no labels, no explanation, \
    no markdown. Use the same language as the user.";

/// 功能被开关关闭（AR-PSG-04 的 env 层或配置层，两者相与）。
pub const REASON_DISABLED: &str = "disabled";

/// assistant 轮次不足（AR-PSG-01）。
pub const REASON_EARLY_CONVERSATION: &str = "early_conversation";

/// 末条 assistant 是 API 错误（AR-PSG-01）。
pub const REASON_LAST_RESPONSE_ERROR: &str = "last_response_error";

/// 缓存已冷（AR-PSG-01）。
pub const REASON_CACHE_COLD: &str = "cache_cold";

/// 会话处于计划模式（AR-PSG-01 的 `plan_mode`）。
pub const REASON_PLAN_MODE: &str = "plan_mode";

/// 入口预检或生成后被取消（AR-PSG-01 的 `aborted`）。
pub const REASON_ABORTED: &str = "aborted";

/// 会话状态异常：消息视图重试一次后仍读不出来（设计稿「会话状态异常」）。
pub const REASON_SESSION_STATE: &str = "session_state_error";

/// 没有可用的对话文本。
///
/// TODO(design): 设计稿未给该原因码；会话里没有对话文本时无法拼上下文，按抑制处理。
pub const REASON_NO_CONTEXT: &str = "no_context";

/// 模型目录或模型路由不可用。
///
/// TODO(design): 设计稿未给该原因码；归入「LLM API 失败 → 全 null」。
pub const REASON_MODEL_UNAVAILABLE: &str = "model_unavailable";

/// 模型调用失败（AR-PSG-01 异常场景「LLM API 失败」）。
pub const REASON_MODEL_FAILED: &str = "model_failed";

/// 模型调用超时（AR-PSG-01 异常场景「LLM API 失败」）。
pub const REASON_MODEL_TIMEOUT: &str = "model_timeout";

/// 模型回复不是文本（AR-PSG-02 结果提取）。
pub const REASON_NO_TEXT: &str = "no_text";

/// 按设计稿返回「200 全 null」的原因：门控未过、被过滤、LLM API 失败。
///
/// 这是 HTTP 映射表的单一来源；设计稿把「会话状态异常」也归入禁用分支，因此
/// [`REASON_SESSION_STATE`] 与任何未知原因码同样落到 200 全 null，本函数只为日志分类服务
/// （命中者记 debug，未命中者记 warn）。
pub fn is_suppressed_reason(reason: &str) -> bool {
    matches!(
        reason,
        REASON_DISABLED
            | REASON_EARLY_CONVERSATION
            | REASON_LAST_RESPONSE_ERROR
            | REASON_CACHE_COLD
            | REASON_PLAN_MODE
            | REASON_ABORTED
            | REASON_NO_CONTEXT
            | REASON_MODEL_UNAVAILABLE
            | REASON_MODEL_FAILED
            | REASON_MODEL_TIMEOUT
            | REASON_NO_TEXT
    ) || super::filter::FilterReason::ALL
        .iter()
        .any(|filter| filter.as_str() == reason)
}

/// 下一步建议的进程级门面。
///
/// 持有会话服务与可选的模型目录；目录缺席时插件照常激活，只是不生成建议。配置读取器与
/// 权限模式查询都是可选注入：缺席时按各自文档里的回退语义处理（配置默认启用、计划模式门控
/// 放行）。
#[derive(Clone)]
pub struct ContextPromptSuggestion {
    /// 消息视图来源：只读，不写会话。
    session: Arc<SessionService>,
    /// 模型目录（`codeagent.model.catalog`）。
    catalog: Option<Arc<LlmRuntime>>,
    /// env 层开关。
    config: SuggestionConfig,
    /// 配置层读取器（`promptSuggestionEnabled`）。
    settings: Option<Arc<dyn PromptSuggestionSettingsSource>>,
    /// 权限模式查询服务（`codeagent.permission.session_mode.query`）。
    permission_mode: Option<Arc<SessionPermissionModeQueryService>>,
    /// 选模服务（`codeagent.model.selection`）：按会话解析主循环模型。
    selector: Option<Arc<ModelSelector>>,
    /// 单次模型调用的时限。
    call_timeout: Duration,
}

impl ContextPromptSuggestion {
    /// 用会话服务与模型目录构造门面；开关取进程环境。
    pub fn new(session: Arc<SessionService>, catalog: Arc<LlmRuntime>) -> Self {
        Self {
            session,
            catalog: Some(catalog),
            config: SuggestionConfig::from_env(),
            settings: None,
            permission_mode: None,
            selector: None,
            call_timeout: SUGGESTION_CALL_TIMEOUT,
        }
    }

    /// 只有会话服务、没有模型目录：插件照常激活，但生成请求返回模型不可用。
    pub fn without_catalog(session: Arc<SessionService>) -> Self {
        Self {
            session,
            catalog: None,
            config: SuggestionConfig::from_env(),
            settings: None,
            permission_mode: None,
            selector: None,
            call_timeout: SUGGESTION_CALL_TIMEOUT,
        }
    }

    /// 固定 env 层开关配置：测试与需要确定性行为的调用方使用。
    pub fn with_config(mut self, config: SuggestionConfig) -> Self {
        self.config = config;
        self
    }

    /// 注入配置层读取器（`promptSuggestionEnabled`）。
    pub fn with_settings(mut self, settings: Arc<dyn PromptSuggestionSettingsSource>) -> Self {
        self.settings = Some(settings);
        self
    }

    /// 注入选模服务：建议生成按会话当前主循环模型解析（复用会话，而不是部署默认）。
    pub fn with_model_selector(mut self, selector: Arc<ModelSelector>) -> Self {
        self.selector = Some(selector);
        self
    }

    /// 注入权限模式查询服务，用于计划模式门控。
    pub fn with_permission_mode_query(
        mut self,
        query: Arc<SessionPermissionModeQueryService>,
    ) -> Self {
        self.permission_mode = Some(query);
        self
    }

    /// 生成用的模型：优先按会话当前主循环模型解析（设计稿的「复用主线程模型」），
    /// 选模服务缺席或解析失败时回退模型目录的有效默认模型。
    ///
    /// 只有部署默认会让"用户给该会话切过模型"的请求用错模型，因此这里先走会话选模；
    /// 选模失败属于可降级的运维失败，记 debug 后继续用默认模型，不中断建议生成。
    fn resolve_model(&self, session_id: &SessionId, catalog: &LlmRuntime) -> ModelRef {
        if let Some(selector) = self.selector.as_ref() {
            match selector.resolve_role_for_session(session_id.as_str(), ModelRole::Main) {
                Ok(model) => return model,
                Err(_) => {
                    agent_telemetry::event!(
                        Debug,
                        "suggestion_session_model_unavailable",
                        session_id = session_id.as_str(),
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        "error.type" = "model_selection",
                        "suggestion_session_model_unavailable"
                    );
                }
            }
        }
        catalog
            .effective_default()
            .unwrap_or_else(|| catalog.default_model().clone())
    }

    /// 生成建议的完整流程（见模块文档）。
    async fn suggest(
        &self,
        session_id: &SessionId,
        signal: Option<CancellationToken>,
    ) -> Result<PromptSuggestion, SuggestionError> {
        // 入口 abort 预检（AR-PSG-01）：已取消时连消息都不读。
        if is_cancelled(signal.as_ref()) {
            return Err(Self::suppressed(REASON_ABORTED));
        }
        // 开关第一层：env 层（AR-PSG-04）。未设置按启用，falsy 关闭。
        if !self.config.enabled {
            return Err(Self::suppressed(REASON_DISABLED));
        }
        // 开关第二层：配置层 `promptSuggestionEnabled`，与 env 层相与。
        if !self.settings_enabled(session_id).await {
            return Err(Self::suppressed(REASON_DISABLED));
        }
        // AR-PSG-06：读失败立刻重读一次（有界重试，不 sleep）。
        let messages = match retry_once(|| self.session_messages_once(session_id)) {
            Ok(messages) => messages,
            Err((first, second)) => {
                agent_telemetry::event!(
                    Warn,
                    "suggestion_session_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = crate::diagnostics::session_error_type(&second),
                    first_error_type = crate::diagnostics::session_error_type(&first),
                    "suggestion_session_unavailable"
                );
                return Err(Self::suppressed(REASON_SESSION_STATE));
            }
        };
        if let Err(reason) = gate(&messages) {
            return Err(Self::suppressed(reason));
        }
        // TODO(decision: gate-pending-permission 端口路径 A 还是 B，用户暂缓决定):
        // 交互式待审批状态只在 permission-approval 插件的实现
        // crate 里暴露（`PermissionApprovalService`，服务名 `codeagent.approval.ask`），没有
        // 上移到 contracts crate；本插件不得依赖它的实现 crate。落地需要二选一：
        // A：把 `ManagePermissionApproval` 的只读子集上移到 `permission-contracts`；
        // B：由审批插件发布一个只读的「是否有进行中审批」服务槽。详见模块文档。
        //
        // TODO(gate-elicitation): `elicitation_active` 没有查询端口：仓内只有 MCP elicitation
        // 的回复端点与 hook 的 elicitation 效果字段，缺「按会话查询是否有进行中的
        // elicitation」的服务契约。
        //
        // TODO(gate-worker): `pendingWorkerRequest` 缺 Worker 请求队列的可查询契约
        // （`core-runtime-services` 只发布 Worker 宿主的生命周期状态）。
        //
        // TODO(gate-sandbox): `pendingSandboxRequest` 缺 Sandbox 请求队列的可查询契约。
        //
        // `sdk_no_params`：SDK headless 直推路径专属，本插件不承载该路径，不实现。
        // `rate_limit`：设计稿自述为死代码（`USER_TYPE === "external"` 编译期不可达、
        // `currentLimits` 是模块级字面量从不更新），不实现。
        if self.in_plan_mode(session_id).await {
            return Err(Self::suppressed(REASON_PLAN_MODE));
        }
        let Some(context) = conversation_context(&messages) else {
            return Err(Self::suppressed(REASON_NO_CONTEXT));
        };
        // TODO(subagent): 设计稿要求经 `runForkedAgent` ephemeral fork 生成（AR-PSG-02）：
        // ① 工具拒绝走 `canUseTool`（传 `tools: []` 会让缓存 0% 命中）；②
        // `clearSessionContext: true`；③ 禁止覆盖 `effort` / `maxOutputTokens` 等任何 API 参数。
        // 当前仓内没有 subagent 插件，这里直连 `LlmRuntime` 做一次旁路补全调用。
        let Some(catalog) = self.catalog.as_ref() else {
            return Err(Self::suppressed(REASON_MODEL_UNAVAILABLE));
        };
        let model = self.resolve_model(session_id, catalog);
        let Some(provider) = catalog.resolve(&model) else {
            return Err(Self::suppressed(REASON_MODEL_UNAVAILABLE));
        };
        let messages = [
            KernelMessage::System(SUGGESTION_PROMPT.to_owned()),
            KernelMessage::User(context),
        ];
        let request = KernelModelRequest {
            messages: &messages,
            remaining_tokens: SUGGESTION_OUTPUT_MAX_TOKENS,
            remaining_cost_micros: 0,
        };
        // 旁路语义：这次调用不属于任何轮次，结果不写会话历史、不写缓存。
        let started = Instant::now();
        let reply = tokio::time::timeout(
            self.call_timeout,
            provider.complete(request, self.call_context(session_id)),
        )
        .await;
        // 生成后的二次 abort 检查（AR-PSG-01）：取消优先于模型结果，取消不计失败。
        if is_cancelled(signal.as_ref()) {
            return Err(Self::suppressed(REASON_ABORTED));
        }
        let action = match reply {
            Ok(Ok(reply)) => reply.action,
            Ok(Err(failure)) => {
                // 预期内的运维失败（超时、限流、不可用、过载）记 warn，其余记 error。
                if expected_operational_failure(failure.category) {
                    agent_telemetry::event!(
                        Warn,
                        "suggestion_model_failed",
                        session_id = session_id.as_str(),
                    );
                    tracing::event!(
                        target: LOG_TARGET,
                        Level::WARN,
                        session_id = session_id.as_str(),
                        model = %model.model_id,
                        category = ?failure.category,
                        "suggestion_model_failed"
                    );
                } else {
                    agent_telemetry::event!(
                        Error,
                        "suggestion_model_failed",
                        session_id = session_id.as_str(),
                    );
                    tracing::event!(
                        target: LOG_TARGET,
                        Level::ERROR,
                        session_id = session_id.as_str(),
                        model = %model.model_id,
                        category = ?failure.category,
                        "suggestion_model_failed"
                    );
                }
                return Err(SuggestionError(REASON_MODEL_FAILED.to_owned()));
            }
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "suggestion_model_timed_out",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    model = %model.model_id,
                    "suggestion_model_timed_out"
                );
                return Err(SuggestionError(REASON_MODEL_TIMEOUT.to_owned()));
            }
        };
        let elapsed = started.elapsed();
        let ModelAction::Final(text) = action else {
            return Err(Self::suppressed(REASON_NO_TEXT));
        };
        let text = text.trim();
        if let Some(reason) = should_filter_suggestion(text) {
            return Err(Self::suppressed(reason.as_str()));
        }
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        agent_telemetry::event!(
            Info,
            "suggestion_generated",
            session_id = session_id.as_str()
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            model = %model.model_id,
            elapsed_ms,
            output_chars = text.chars().count(),
            "suggestion_generated"
        );
        Ok(PromptSuggestion {
            text: text.to_owned(),
            prompt_id: Some(PROMPT_ID.to_owned()),
            generation_request_id: Some(uuid::Uuid::new_v4().to_string()),
        })
    }

    /// 会话消息视图的单次快照读；失败原样返回错误，重试由调用方决定。
    fn session_messages_once(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<Message>, context_management_contracts::session::SessionError> {
        self.session
            .api
            .get_session_messages(session_id, None)
            .map(|view| view.messages)
    }

    /// 配置层开关；读不出来按默认（启用）处理，不阻断生成。
    async fn settings_enabled(&self, session_id: &SessionId) -> bool {
        let Some(settings) = self.settings.as_ref() else {
            return true;
        };
        let cwd = match self.session.api.get_cwd(session_id) {
            Ok(cwd) => cwd,
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "suggestion_settings_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = "settings_read",
                    "suggestion_settings_unavailable"
                );
                return true;
            }
        };
        match settings.prompt_suggestion_enabled(&cwd).await {
            Some(enabled) => enabled,
            None => true,
        }
    }

    /// 计划模式门控：查询服务缺席或查询失败都放行（读不出状态时宁可放行）。
    async fn in_plan_mode(&self, session_id: &SessionId) -> bool {
        let Some(query) = self.permission_mode.as_ref() else {
            return false;
        };
        match query
            .get_session_permission_mode(session_id.as_str().to_owned())
            .await
        {
            Ok(mode) => mode == PLAN_MODE_ID,
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "suggestion_permission_mode_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = "permission_query",
                    "suggestion_permission_mode_unavailable"
                );
                false
            }
        }
    }

    /// 建议生成调用的上下文：以本插件为调用主体，不属于任何轮次，只尝试一次，并带上会话标识。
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

    /// 返回带原因码的抑制错误。抑制原因由 HTTP 入口在回包时记一条 `suggestion_suppressed`
    /// （AR-PSG-05：按原因遥测），这里不重复记录；不记建议文本与正文。
    fn suppressed(reason: &str) -> SuggestionError {
        SuggestionError(reason.to_owned())
    }
}

impl ContextPromptSuggestionApi for ContextPromptSuggestion {
    fn suggest_next<'a>(
        &'a self,
        session_id: &'a SessionId,
        signal: Option<CancellationToken>,
    ) -> BoxFuture<'a, Result<PromptSuggestion, SuggestionError>> {
        Box::pin(self.suggest(session_id, signal))
    }
}

/// 取消令牌是否已触发；没有令牌表示不可中止。
fn is_cancelled(signal: Option<&CancellationToken>) -> bool {
    signal.is_some_and(CancellationToken::is_cancelled)
}

/// AR-PSG-06 的等价语义：读失败立刻重读**一次**，仍失败才把两次错误一起交回调用方。
///
/// TypeScript 侧的 `getSessionEntry` + `initPromise` 要解决「entry 可能在 init 期间被替换」；
/// 本仓的会话视图是带修订号的单次快照读、服务引用按代次发布（见模块文档），没有可变 entry
/// 需要等待，因此只保留「读失败重取一次」这一层有界重试：不做 sleep、不无限重试。
pub fn retry_once<T, E>(mut read: impl FnMut() -> Result<T, E>) -> Result<T, (E, E)> {
    match read() {
        Ok(value) => Ok(value),
        Err(first) => read().map_err(|second| (first, second)),
    }
}

/// 三重门控（AR-PSG-01）：任一未过返回原因码。
fn gate(messages: &[Message]) -> Result<(), &'static str> {
    if count_llm_turns(messages) < MIN_ASSISTANT_TURNS {
        return Err(REASON_EARLY_CONVERSATION);
    }
    if last_response_failed(messages) {
        return Err(REASON_LAST_RESPONSE_ERROR);
    }
    if cache_cold(messages) {
        return Err(REASON_CACHE_COLD);
    }
    Ok(())
}

/// assistant 轮次计数（`countLlmTurns` 口径）：按 `message.id`（API 响应 ID）去重，
/// 排除 `is_api_error` 消息——一次模型响应可能产生多条消息记录，只算一轮。
pub fn count_llm_turns(messages: &[Message]) -> usize {
    let mut responses = BTreeSet::new();
    for message in messages {
        if matches!(message, Message::Assistant(body) if !body.is_api_error) {
            responses.insert(message.head().id.clone());
        }
    }
    responses.len()
}

/// 消息视图里最后一条 assistant 消息。
pub fn last_assistant_message(messages: &[Message]) -> Option<&Message> {
    messages
        .iter()
        .rev()
        .find(|message| matches!(message, Message::Assistant(_)))
}

/// 末条 assistant 是否为 API 错误。
pub fn last_response_failed(messages: &[Message]) -> bool {
    last_assistant_message(messages)
        .is_some_and(|message| message.conversation().is_some_and(|body| body.is_api_error))
}

/// 缓存是否已冷：末条 assistant 的 `input + cache_creation + output` 超过阈值。
pub fn cache_cold(messages: &[Message]) -> bool {
    last_assistant_message(messages).is_some_and(|message| {
        message
            .conversation()
            .and_then(|body| body.usage)
            .is_some_and(|usage| {
                usage
                    .input_tokens
                    .saturating_add(usage.cache_creation_input_tokens)
                    .saturating_add(usage.output_tokens)
                    > CACHE_COLD_TOKEN_LIMIT
            })
    })
}

/// 用会话最近若干轮用户/助手文本拼生成上下文；没有对话文本时返回 `None`。
///
/// 与标题生成一致：只取用户与助手的对话、命令消息里的文本块；API 错误消息不是对话内容，
/// 排除在外。超过 [`SUGGESTION_CONTEXT_MAX_MESSAGES`] 条取最近的消息，超过
/// [`SUGGESTION_CONTEXT_MAX_CHARS`] 字符取尾部（最近上下文优先）。
fn conversation_context(messages: &[Message]) -> Option<String> {
    let texts = messages
        .iter()
        .filter(|message| !message.conversation().is_some_and(|body| body.is_api_error))
        .filter_map(message_text)
        .collect::<Vec<_>>();
    let start = texts.len().saturating_sub(SUGGESTION_CONTEXT_MAX_MESSAGES);
    if start == texts.len() {
        return None;
    }
    let joined = texts[start..].join("\n");
    Some(truncate_tail(&joined, SUGGESTION_CONTEXT_MAX_CHARS).to_owned())
}

/// 一条会话消息里可作为上下文的文本：用户或助手的对话、命令消息中的文本块；hook 结果不算对话。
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

/// 取文本尾部至多 `max_chars` 个字符。
fn truncate_tail(text: &str, max_chars: usize) -> &str {
    let count = text.chars().count();
    if count <= max_chars {
        return text;
    }
    &text[character_index(text, count - max_chars)..]
}

/// 第 `position` 个字符的字节下标；超出长度时返回字节长度。
fn character_index(text: &str, position: usize) -> usize {
    text.char_indices()
        .nth(position)
        .map_or(text.len(), |(index, _)| index)
}

/// 小模型的超时、限速、网络不可用与过载属于预期内的运维失败。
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

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_prompt_suggestion/tests.rs"]
mod tests;
