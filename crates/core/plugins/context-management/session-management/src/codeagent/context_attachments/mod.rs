mod injection;
mod self_retained;
mod static_sections;

use context_management_contracts::session::MessageExt;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::QuerySource;
use context_management_contracts::context::context_attachments::attachment_subtype;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentCollectRequest, AttachmentContext,
    AttachmentSectionHandle, AttachmentSerializeService, ContextAttachmentsApi,
    StaticAttachmentProvider,
};
use context_management_contracts::context::context_token_meter::MeterError;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    AppendMessageError, AttachmentMessage, Message, MessageRevision, MessageWriteError,
    SessionError,
};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ResourceError};
use core_contracts::{CancellationToken, ModelRef, SessionId};
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};

/// 附件收集的诊断日志目标；宿主按它把收集时机的留痕放进本机诊断输出。
pub const LOG_TARGET: &str = "codeagent_context_attachments";
/// 单个收集阶段的预算：到期后该阶段未完成结果丢弃，其他阶段独立完成并照常写入。
const COLLECT_BUDGET: Duration = Duration::from_millis(1000);

/// 主线程来源标签：自留项只注入主线程。
const MAIN_QUERY_SOURCE: &str = "main";

/// `token_usage` 附件的环境开关：`CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT`，默认关闭。
const ENV_ENABLE_TOKEN_USAGE_ATTACHMENT: &str = "CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT";

/// 附件注入预算：上下文窗口的 20%，且不低于 50000 token。
const ATTACHMENT_BUDGET_PERCENT: u64 = 20;
const ATTACHMENT_BUDGET_FLOOR: u64 = 50_000;

/// 附件未注入会话的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropReason {
    Visibility,
    Budget,
    Duplicate,
}
/// 静态段 token 上限的保底值。
const STATIC_SECTION_FLOOR_TOKENS: u64 = 50_000;

/// 静态附件段：段名与本次收集产出的附件，按注册顺序排列。
type StaticSections = Vec<(String, Vec<AttachmentMessage>)>;
/// 附件给模型的消息缓存：按会话分组，键是附件消息的 `uuid`。
type ModelCache = Arc<Mutex<HashMap<SessionId, HashMap<String, AdapterMessage>>>>;
/// 附件序列化服务的登记表：提供方类型到服务的映射。
type Serializers = Arc<Mutex<HashMap<String, Arc<dyn AttachmentSerializeService>>>>;
/// 静态段登记表：句柄 ID、段名与附件生成函数。
type Sections = Arc<Mutex<Vec<(u64, String, Arc<StaticAttachmentProvider>)>>>;
/// 附件消息写入会话的失败原因。
#[derive(Clone, Debug)]
pub enum SessionWriteError {
    SessionNotFound,
    StaleRevision {
        expected: MessageRevision,
        actual: MessageRevision,
    },
    Internal(String),
}

impl SessionWriteError {
    fn error_type(&self) -> &'static str {
        match self {
            Self::SessionNotFound => "session_not_found",
            Self::StaleRevision { .. } => "stale_revision",
            Self::Internal(_) => "internal",
        }
    }
}

impl From<SessionError> for SessionWriteError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::NotFound => Self::SessionNotFound,
            SessionError::StaleRevision { expected, actual } => {
                Self::StaleRevision { expected, actual }
            }
            error => Self::Internal(format!("{error:?}")),
        }
    }
}

/// 写入失败保留可判定的状态：会话不存在与修订过期原样上抛，其余错误归为 `Internal` 并保留原因。
impl From<MessageWriteError> for SessionWriteError {
    fn from(error: MessageWriteError) -> Self {
        match error {
            MessageWriteError::SessionNotFound => Self::SessionNotFound,
            MessageWriteError::StaleRevision { expected, actual } => {
                Self::StaleRevision { expected, actual }
            }
            error => Self::Internal(format!("{error:?}")),
        }
    }
}

/// 收集阶段的失败转成接口的错误：分发失败的原因保留在 `Internal` 里。
impl From<SessionWriteError> for SessionError {
    fn from(error: SessionWriteError) -> Self {
        match error {
            SessionWriteError::SessionNotFound => Self::NotFound,
            SessionWriteError::StaleRevision { expected, actual } => {
                Self::StaleRevision { expected, actual }
            }
            SessionWriteError::Internal(reason) => Self::Internal(reason),
        }
    }
}

/// 一次附件收集的公共输入：各 `on_*` 入口把 loop 生命周期数据归一化成它。
struct CollectInput<'a> {
    session_id: &'a SessionId,
    /// 本轮请求模型：注入决策按它解析上下文窗口。
    model: ModelRef,
    /// 请求来源；自留项按它判断是否属于主线程。
    query_source: QuerySource,
    /// 本次收集所属的取消信号。
    cancellation: CancellationToken,
    /// 本次收集发生的时机。
    phase: AttachmentCollectPhase,
}

/// agent loop 生命周期上的一次收集：从 `LoopLifecycleHook` 归一化而来。
///
/// 只对应三个有收集意义的阶段；`BeforeLoopEnd` 没有收集时机，`of` 返回 `None`。
pub struct LifecycleCollect {
    session_id: SessionId,
    model: ModelRef,
    query_source: QuerySource,
    cancellation: CancellationToken,
    phase: AttachmentCollectPhase,
}

impl LifecycleCollect {
    /// `BeforeLoopStart` / `BeforeTurnStart` / `AfterTurnEnd` 分别对应用户输入提交 / 轮次开始 /
    /// 轮次结束；`BeforeLoopEnd` 不收集。
    pub fn of(hook: &LoopLifecycleHook) -> Option<Self> {
        let phase = match hook.stage {
            LoopLifecycleStage::BeforeLoopStart => {
                // TODO: 生命周期载荷不带用户输入，`prompt` 待确认来源后补上，暂以默认值占位。
                AttachmentCollectPhase::UserPromptSubmit {
                    prompt: Default::default(),
                }
            }
            LoopLifecycleStage::BeforeTurnStart => AttachmentCollectPhase::TurnStart {
                turn_id: hook.turn_id.clone()?,
            },
            LoopLifecycleStage::AfterTurnEnd => AttachmentCollectPhase::TurnEnd {
                turn_id: hook.turn_id.clone()?,
            },
            LoopLifecycleStage::BeforeLoopEnd => return None,
        };
        // 来源标签与模型请求 `CallMetadata` 的取值一致：有父代理即子代理。
        let query_source = if hook.payload.agent_context.parent_agent_id.is_some() {
            "subagent"
        } else {
            "main"
        };
        Some(Self {
            session_id: hook.session_id.clone(),
            model: hook
                .payload
                .agent_context
                .presenter
                .model
                .as_ref()
                .map(|model| ModelRef {
                    provider_id: Some(model.provider.clone()),
                    model_id: model.model.clone(),
                })
                .unwrap_or_else(|| ModelRef {
                    provider_id: None,
                    model_id: String::new(),
                }),
            query_source: QuerySource(query_source.to_string()),
            // TODO: 生命周期载荷不带取消信号，`cancellation` 待确认来源后补上，暂用未取消的令牌。
            cancellation: CancellationToken::new(),
            phase,
        })
    }
}

/// 附件服务：保存附件序列化服务的登记表和静态附件段，并缓存附件给模型的消息；
/// 在 agentloop 生命周期事件上编排附件收集（用户输入提交 / 轮次开始 / 轮次结束）并写入会话，
/// 并在请求组装时提供组装期收集与静态附件段。
#[derive(Clone)]
pub struct ContextAttachments {
    serializers: Serializers,
    model_cache: ModelCache,
    sections: Sections,
    /// 日期附件"当天只落一条"的并发预留位：写入前抢占、写失败释放。
    ///
    /// 它只在当前插件实例内有效：跨日判定以会话里最后一条日期附件为准（会话日志是跨代次
    /// 一致的事实来源），实例重建后预留位自然清空，不会把上一代次的结论带进来。
    date_state: Arc<Mutex<HashMap<SessionId, chrono::NaiveDate>>>,
    next_id: Arc<AtomicU64>,
    session: Arc<SessionService>,
    run: PluginRunContext,
}

/// 会话写入失败保留可判定的业务终态：`AppendMessageError::Write`  unwrap 后按
/// `From<MessageWriteError>` 映射，其余（消息本身非法）归为 `Internal`。
fn map_append_error(error: AppendMessageError) -> SessionWriteError {
    match error {
        AppendMessageError::Write(error) => SessionWriteError::from(error),
        error => SessionWriteError::Internal(format!("{error:?}")),
    }
}

/// 环境开关真值判定：变量存在且值非空、不等于 `"0"`、不等于 `"false"`。
fn env_flag(name: &str) -> bool {
    crate::env_access::ENVIRONMENT
        .var(name)
        .is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
}

/// 附件总开关：动态收集与请求级静态附件共用同一判定。
pub(crate) fn attachments_disabled() -> bool {
    env_flag("CODEAGENT3_DISABLE_ATTACHMENTS") || env_flag("CODEAGENT3_SIMPLE")
}

/// `token_usage` 附件是否启用：只有 `CODEAGENT3_ENABLE_TOKEN_USAGE_ATTACHMENT` 为真值时才注入。
pub(crate) fn token_usage_attachment_enabled() -> bool {
    env_flag(ENV_ENABLE_TOKEN_USAGE_ATTACHMENT)
}

/// 静态段 token 上限：`max(上下文窗口 × 20%, 50000)`。
fn static_limit(context_window: u64) -> u64 {
    (context_window * 20 / 100).max(STATIC_SECTION_FLOOR_TOKENS)
}

impl ContextAttachments {
    pub fn new(session: Arc<SessionService>, run: PluginRunContext) -> Self {
        Self {
            // 登记表一开始是空的：自留项和其他提供方的序列化服务都经登记接口登记。
            serializers: Arc::default(),
            model_cache: Arc::default(),
            sections: Arc::default(),
            date_state: Arc::default(),
            next_id: Arc::default(),
            session,
            run,
        }
    }

    /// 登记自留项（跨日通知、上下文用量、输出用量）的序列化服务。
    ///
    /// 自留项由本插件自己产生，它们和其他提供方一样经登记接口登记序列化服务。
    pub fn register_self_retained_serializers(&self) -> Result<(), SessionError> {
        self_retained::register_serializers(self)
    }

    /// 自留项走统一的收集入口：订阅 `context/attachments`，在其余订阅方累加完之后把自己的附件
    /// 追加到收集结果。自留项排在动态收集的附件之后；预算不足时从尾部裁剪，先被裁掉的是自留项。
    pub fn subscribe_self_retained(
        attachments: &Arc<Self>,
        context: &PluginRunContext,
    ) -> Result<(), ResourceError> {
        context
            .on(Listener::<AttachmentCollectEvent>::around({
                let attachments = Arc::clone(attachments);
                move |_, payload: AttachmentCollectPayload, next| {
                    let attachments = Arc::clone(&attachments);
                    Box::pin(async move {
                        // 先按收集载荷算出自留项，再让其余订阅方累加，最后把自留项排在它们之后。
                        let mut own = attachments.self_retained_for(&payload).await;
                        let mut collected = next.run(payload).await?;
                        collected.append(&mut own);
                        Ok(collected)
                    })
                }
            })
            .options(ListenerOptions::global()))
            .map(|_| ())
    }

    /// 按收集载荷算出本次的自留项。只在生命周期的三个收集时机产出，组装期收集不产出。
    ///
    /// 日期提醒对主线程与子代理都产出：系统提示词不再注入日期，子代理会话同样需要知道"今天"。
    /// 用量类自留项仍只属于主线程附件组（设计 §1688），子代理轮次不产出。
    pub(crate) async fn self_retained_for(
        &self,
        payload: &AttachmentCollectPayload,
    ) -> Vec<AttachmentMessage> {
        if matches!(
            payload.phase,
            AttachmentCollectPhase::ContextAssembly { .. }
        ) {
            return Vec::new();
        }
        self.self_retained(
            &payload.session_id,
            &payload.model,
            &payload.messages,
            &payload.phase,
            payload.query_source.0 == MAIN_QUERY_SOURCE,
        )
        .await
    }

    fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 按触发请求里的时机收集附件并写入会话。
    ///
    /// 用户输入提交 / 轮次开始 / 轮次结束三个时机共用这一入口，时机差异只体现在 `phase`；
    /// 静态段不在这里写入，由请求组装时前置。
    pub async fn on_collect_request(
        &self,
        request: AttachmentCollectRequest,
    ) -> Result<usize, SessionWriteError> {
        let session_id = request.session_id.clone();
        let model = request.model.clone();
        let input = CollectInput {
            session_id: &session_id,
            model: model.clone(),
            query_source: request.query_source.clone(),
            cancellation: request.cancellation.clone(),
            phase: request.phase.clone(),
        };
        let attachments = self.collect(&input).await?;
        self.write_attachment_messages(&session_id, &model, &attachments)
            .await
    }

    /// 生命周期上发起的收集：与 `on_collect_request` 共用同一套收集与写入，只是入口不同。
    pub async fn on_lifecycle(
        &self,
        collect: LifecycleCollect,
    ) -> Result<usize, SessionWriteError> {
        let session_id = collect.session_id;
        let model = collect.model;
        let input = CollectInput {
            session_id: &session_id,
            model: model.clone(),
            query_source: collect.query_source,
            cancellation: collect.cancellation,
            phase: collect.phase,
        };
        let attachments = self.collect(&input).await?;
        self.write_attachment_messages(&session_id, &model, &attachments)
            .await
    }

    /// 逐条把附件写入会话，返回写入条数。这是设计规定的公开注入入口（设计 §2903），
    /// 因此注入决策（可见内容 / 预算 / 重复抑制）在这里统一执行：调用方不必、也不应再自行判定。
    /// 写入失败立即向上传播。
    pub async fn write_attachment_messages(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        attachments: &[AttachmentMessage],
    ) -> Result<usize, SessionWriteError> {
        let accepted = self.decide_injection(session_id, model, attachments.to_vec());
        let (messages, dates) = Self::messages_of_with_date(accepted);
        self.write_messages(session_id, messages, dates).await
    }

    /// 抢占「今天已发布」的预留位：成功返回 true，今天已发布过返回 false。
    /// 只在真正要写这条日期附件时调用，避免预留成功但没写入。
    fn reserve_date(&self, session_id: &SessionId, today: chrono::NaiveDate) -> bool {
        let mut state = Self::locked(&self.date_state);
        if state
            .get(session_id)
            .copied()
            .is_some_and(|previous| previous == today)
        {
            return false;
        }
        state.insert(session_id.clone(), today);
        true
    }

    /// 释放预留：只有当前记录仍是本次预占的日期时才撤销，避免抹掉更晚的预留。
    fn release_date(&self, session_id: &SessionId, today: chrono::NaiveDate) {
        let mut state = Self::locked(&self.date_state);
        if state
            .get(session_id)
            .copied()
            .is_some_and(|held| held == today)
        {
            state.remove(session_id);
        }
    }

    /// 逐条把附件消息写入会话，返回写入条数；写入失败立即向上传播。
    async fn write_messages(
        &self,
        session_id: &SessionId,
        messages: Vec<Message>,
        dates: Vec<Option<chrono::NaiveDate>>,
    ) -> Result<usize, SessionWriteError> {
        let mut written = 0;
        for (message, date) in messages.into_iter().zip(dates) {
            // 跨日通知在写入前抢占当天预留位：并发时机里只有抢到的那一份会落盘，
            // 本次写入失败不留状态，后续时机仍可补发。
            let reserved = match date {
                Some(today) if self.reserve_date(session_id, today) => Some(today),
                Some(_) => continue,
                None => None,
            };
            match self
                .session
                .api
                .append_message(session_id, message, None)
                .await
            {
                Ok(_) => written += 1,
                Err(error) => {
                    if let Some(today) = reserved {
                        self.release_date(session_id, today);
                    }
                    let error = map_append_error(error);
                    agent_telemetry::event!(
                        Error,
                        "attachment_write_failed",
                        session_id = &session_id,
                    );
                    tracing::error!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        written,
                        "error.type" = error.error_type(),
                        "attachment_write_failed"
                    );
                    return Err(error);
                }
            }
        }
        Ok(written)
    }

    /// 动态附件收集：总开关 → 取消检查 → 累加式 waterfall。
    /// 自留项由本插件自己订阅同一个 waterfall 产出；静态段由请求组装时经 `static_attachments`
    /// 单独前置，不掺入本列表。
    async fn collect(
        &self,
        input: &CollectInput<'_>,
    ) -> Result<Vec<AttachmentMessage>, SessionWriteError> {
        if attachments_disabled() {
            return Ok(Vec::new());
        }
        if input.cancellation.is_cancelled() {
            return Ok(Vec::new());
        }
        let messages = self.session_messages(input.session_id);
        self.collect_phase(self.payload_of(input, &messages)).await
    }

    /// 取当前会话消息：收集本身 fail-open，读取失败按空列表继续并留痕。
    fn session_messages(&self, session_id: &SessionId) -> Vec<Message> {
        match self.session.api.get_session_messages(session_id, None) {
            Ok(view) => view.messages,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "attachment_messages_unavailable",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = crate::diagnostics::session_error_type(&error),
                    "attachment_messages_unavailable"
                );
                Vec::new()
            }
        }
    }

    /// 构造一次收集的载荷：公共字段集中在这里，各时机只补自己的 `phase`。
    fn payload_of(
        &self,
        input: &CollectInput<'_>,
        messages: &[Message],
    ) -> AttachmentCollectPayload {
        AttachmentCollectPayload {
            session_id: input.session_id.clone(),
            query_source: input.query_source.clone(),
            model: input.model.clone(),
            messages: messages.to_vec(),
            cancellation: input.cancellation.clone(),
            phase: input.phase.clone(),
            attachments: Vec::new(),
        }
    }

    /// 发布一次附件收集 waterfall：订阅方以 Mapper 追加附件，终端返回累加结果。
    /// 分发/终端错误向上传播；只有预算超时按本次无结果处理并留痕。
    async fn collect_phase(
        &self,
        payload: AttachmentCollectPayload,
    ) -> Result<Vec<AttachmentMessage>, SessionWriteError> {
        let session_id = payload.session_id.clone();
        let phase = payload.phase.clone();
        let collected = tokio::time::timeout(
            COLLECT_BUDGET,
            self.run
                .context()
                .waterfall::<AttachmentCollectEvent, _, _>(payload, |payload| async move {
                    Ok::<Vec<AttachmentMessage>, cordis_plugin_sdk::CallbackError>(
                        payload.attachments,
                    )
                }),
        )
        .await;
        match collected {
            Ok(Ok(attachments)) => Ok(attachments),
            Ok(Err(error)) => {
                agent_telemetry::event!(
                    Error,
                    "attachment_collect_dispatch_failed",
                    session_id = &session_id,
                );
                tracing::error!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    phase = ?phase,
                    "error.type" = "dispatch",
                    "attachment_collect_dispatch_failed"
                );
                Err(SessionWriteError::Internal(format!(
                    "attachment collect dispatch failed: {error}"
                )))
            }
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "attachment_collection_timeout",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    phase = ?phase,
                    budget_ms = COLLECT_BUDGET.as_millis() as u64,
                    "attachment_collection_timeout"
                );
                Ok(Vec::new())
            }
        }
    }

    /// `session/next/closed` 订阅入口：丢弃该会话的自留项日期状态与附件消息缓存。
    pub fn on_session_closed(&self, session_id: &SessionId) {
        Self::locked(&self.date_state).remove(session_id);
        Self::locked(&self.model_cache).remove(session_id);
    }

    /// 该会话当前缓存的附件模型消息条数（测试接缝）。
    pub fn cached_model_message_count(&self, session_id: &SessionId) -> usize {
        Self::locked(&self.model_cache)
            .get(session_id)
            .map_or(0, HashMap::len)
    }

    /// token 服务缺席或计量失败：静态段限流跳过，本次收集的静态段全部保留。
    fn meter_unavailable(session_id: &SessionId, error_type: &'static str) {
        agent_telemetry::event!(
            Warn,
            "attachment_meter_unavailable",
            session_id = &session_id
        );
        tracing::warn!(
            target: LOG_TARGET,
            session_id = %session_id,
            "error.type" = error_type,
            "attachment_meter_unavailable"
        );
    }

    /// 解析 token 服务并查询当前会话的上下文窗口，返回 `(窗口大小, 已解析的服务)`。
    /// 服务每次收集只在这里解析一次：句柄交给静态段限流复用。
    /// 服务缺席或窗口查询失败时窗口为 `None`——此时不做静态段截断（不按 50 000 保底值误截），
    /// 只记一条 debug 说明。
    fn context_window(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
    ) -> (Option<u64>, Option<Arc<ContextTokenMeterService>>) {
        let meter = match self.run.service_snapshot::<ContextTokenMeterService>() {
            Ok(meter) => meter,
            Err(_) => {
                Self::meter_unavailable(session_id, "service_unavailable");
                return (None, None);
            }
        };
        match meter
            .api
            .get_effective_context_window_size(session_id, model)
        {
            Ok(limits) => (Some(limits.context_window), Some(meter)),
            Err(_) => {
                agent_telemetry::event!(
                    Debug,
                    "attachment_context_window_unavailable",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "context_window",
                    "attachment_context_window_unavailable"
                );
                (None, Some(meter))
            }
        }
    }

    /// 把可注入的附件消息收进会话消息，并给出每条是否为跨日通知（写入时要抢占当天预留位）。
    /// 提供方构造的附件消息原样写入：消息头里空着的 `id`、`uuid`、`timestamp` 由会话服务补全。
    fn messages_of_with_date(
        attachments: Vec<AttachmentMessage>,
    ) -> (Vec<Message>, Vec<Option<chrono::NaiveDate>>) {
        attachments
            .into_iter()
            .map(|attachment| {
                let date = (attachment.subtype == attachment_subtype::DATE_CHANGE)
                    .then(|| chrono::Local::now().date_naive());
                (Message::Attachment(attachment), date)
            })
            .unzip()
    }

    /// 清掉该会话已不在视图里的附件消息缓存。
    fn prune_model_cache(&self, session_id: &SessionId, messages: &[Message]) {
        let mut cache = Self::locked(&self.model_cache);
        let Some(entries) = cache.get_mut(session_id) else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        let live: HashSet<String> = messages
            .iter()
            .filter_map(|message| message.provider().map(|body| body.head.uuid.clone()))
            .collect();
        entries.retain(|uuid, _| live.contains(uuid));
    }
}

impl ContextAttachmentsApi for ContextAttachments {
    /// 按 `phase` 分发一次收集，返回注入决策后的附件消息。本调用不写会话：收集到的附件消息
    /// 由调用方写入会话。超时按无结果处理；分发失败返回 `Err`。组装开始时顺带清掉该会话里
    /// 已不在视图中的附件消息缓存。
    fn collect_attachments<'a>(
        &'a self,
        payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Result<Vec<AttachmentMessage>, SessionError>> {
        Box::pin(async move {
            let session_id = payload.session_id.clone();
            let model = payload.model.clone();
            self.prune_model_cache(&session_id, &payload.messages);
            let attachments = self.collect_phase(payload).await.map_err(|error| {
                agent_telemetry::event!(
                    Warn,
                    "attachment_collect_failed",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = error.error_type(),
                    "attachment_collect_failed"
                );
                SessionError::from(error)
            })?;
            Ok(self.decide_injection(&session_id, &model, attachments))
        })
    }

    /// 附件给模型的消息：先查缓存；没有缓存时按 `subtype` 查已登记的序列化服务并调用它。
    /// 转换结果按附件消息的 `uuid` 缓存，直到消息离开会话视图或会话关闭。没有 `uuid` 的
    /// 附件消息只存在于本次请求里，每次重新转换，不进缓存；没有登记序列化服务时返回
    /// `Err`，也不进缓存，之后登记的服务对这条消息生效。
    fn serialize_attachment(
        &self,
        session_id: &SessionId,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let uuid = &attachment.head.uuid;
        let cacheable = !uuid.is_empty();
        if cacheable
            && let Some(cached) = Self::locked(&self.model_cache)
                .get(session_id)
                .and_then(|entries| entries.get(uuid))
                .cloned()
        {
            return Ok(cached);
        }
        let serializer = Self::locked(&self.serializers)
            .get(&attachment.subtype)
            .cloned()
            .ok_or_else(|| {
                SessionError::InvalidInput(format!(
                    "no serializer registered for attachment subtype {:?}",
                    attachment.subtype
                ))
            })?;
        let rendered = serializer.serialize_attachment(attachment)?;
        if cacheable {
            Self::locked(&self.model_cache)
                .entry(session_id.clone())
                .or_default()
                .insert(uuid.clone(), rendered.clone());
        }
        Ok(rendered)
    }

    fn register_attachment_serialize_service(
        &self,
        subtype: &str,
        service: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        let mut serializers = Self::locked(&self.serializers);
        if serializers.contains_key(subtype) {
            return Err(SessionError::InvalidInput(format!(
                "serializer already registered for attachment subtype {subtype:?}"
            )));
        }
        serializers.insert(subtype.to_owned(), Arc::from(service));
        Ok(())
    }

    /// 组装请求级静态附件段：每次请求重新求值，不写会话消息。
    /// 某一段求值失败时跳过这一段并记日志，其余段照常返回。
    fn static_attachments(
        &self,
        context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, SessionError> {
        let mut sections = self.static_sections(context);
        let meter = self.run.service_snapshot::<ContextTokenMeterService>().ok();
        let context_window = (context.context_window > 0).then_some(context.context_window);
        self.limit_static_sections(
            meter.as_deref(),
            &context.session_id,
            &context.model,
            context_window,
            &mut sections,
        );
        Ok(sections
            .into_iter()
            .flat_map(|(_, attachments)| attachments)
            .collect())
    }

    fn register_static_section(
        &self,
        name: &str,
        get_attachment: Arc<StaticAttachmentProvider>,
    ) -> Result<AttachmentSectionHandle, SessionError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(SessionError::InvalidInput(
                "static attachment section name must not be empty".to_string(),
            ));
        }
        let mut sections = Self::locked(&self.sections);
        if sections.iter().any(|(_, registered, _)| registered == name) {
            return Err(SessionError::InvalidInput(format!(
                "static attachment section {name:?} is already registered"
            )));
        }
        let handle = AttachmentSectionHandle {
            id: self.next_id.fetch_add(1, Ordering::Relaxed) + 1,
        };
        sections.push((handle.id, name.to_string(), get_attachment));
        Ok(handle)
    }

    fn unregister_static_section(
        &self,
        handle: AttachmentSectionHandle,
    ) -> Result<(), SessionError> {
        let removed = {
            let mut sections = Self::locked(&self.sections);
            sections
                .iter()
                .position(|(id, _, _)| *id == handle.id)
                .map(|index| sections.remove(index))
        };
        drop(removed);
        Ok(())
    }
}
