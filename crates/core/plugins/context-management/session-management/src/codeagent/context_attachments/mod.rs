mod injection;
mod self_retained;
mod static_sections;

use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::context::context_attachments::{
    Attachment, AttachmentCollectPayload, AttachmentCollectPhase, AttachmentCollectRequest,
    AttachmentContext, AttachmentSectionHandle, AttachmentSerializeService, AttachmentType,
    ContextAttachmentsApi, SessionWriteError, StaticAttachmentProvider,
};
use context_management_contracts::context::context_token_meter::MeterError;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::pending_deps::QuerySource;
use context_management_contracts::pending_deps::ToolsContext;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    AppendMessageError, Message, MessageBlock, MessageId, MessageKind, MessageRole, SessionError,
};
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{CancellationToken, ModelRef, SessionId};
use serde_json::json;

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
type StaticSections = Vec<(String, Vec<Attachment>)>;
/// 附件类型 → 已登记的序列化服务。
type Serializers = Arc<Mutex<Vec<(AttachmentType, Arc<dyn AttachmentSerializeService>)>>>;
/// 静态段登记表：句柄 ID、段名与附件生成函数。
type Sections = Arc<Mutex<Vec<(u64, String, Arc<StaticAttachmentProvider>)>>>;
/// 自留项的会话状态：最近一次已发布的本地日期（`date_change` 只在跨日时发布一次）。
/// 跨日通知的进程级状态：插件按代次重建，实例内状态随旧代次一起失效，
/// 而跨日判定必须在同一会话的所有代次之间保持一致，因此状态挂在进程上。
static DATE_STATE: OnceLock<Mutex<HashMap<SessionId, chrono::NaiveDate>>> = OnceLock::new();

/// 跨日通知状态句柄。
fn date_state() -> &'static Mutex<HashMap<SessionId, chrono::NaiveDate>> {
    DATE_STATE.get_or_init(|| Mutex::new(HashMap::new()))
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
                .model
                .as_ref()
                .map(|model| ModelRef {
                    provider_id: model.provider.clone(),
                    model_id: model.model.clone(),
                })
                .unwrap_or_else(|| ModelRef {
                    provider_id: String::new(),
                    model_id: String::new(),
                }),
            query_source: QuerySource(query_source.to_string()),
            // TODO: 生命周期载荷不带取消信号，`cancellation` 待确认来源后补上，暂用未取消的令牌。
            cancellation: CancellationToken::new(),
            phase,
        })
    }
}

/// 附件服务：按类型保存序列化服务，按句柄保存静态附件段；
/// 在 agentloop 生命周期事件上编排附件收集（用户输入提交 / 轮次开始 / 轮次结束）并写入会话，
/// 并在请求组装时提供组装期收集与静态附件段。
#[derive(Clone)]
pub struct ContextAttachments {
    serializers: Serializers,
    sections: Sections,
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
    std::env::var(name).is_ok_and(|value| !value.is_empty() && value != "0" && value != "false")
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
            serializers: Arc::default(),
            sections: Arc::default(),
            next_id: Arc::default(),
            session,
            run,
        }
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
    /// 序列化失败的附件跳过，写入失败立即向上传播。
    pub async fn write_attachment_messages(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        attachments: &[Attachment],
    ) -> Result<usize, SessionWriteError> {
        let accepted = self.decide_injection(session_id, model, attachments.to_vec());
        let (messages, dates) = self.messages_of_with_date(&accepted);
        self.write_messages(session_id, messages, dates).await
    }

    /// 抢占「今天已发布」的预留位：成功返回 true，今天已发布过返回 false。
    /// 只在真正要写这条跨日通知时调用，避免预留成功但没写入。
    fn reserve_date(session_id: &SessionId, today: chrono::NaiveDate) -> bool {
        let mut state = Self::locked(date_state());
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
    fn release_date(session_id: &SessionId, today: chrono::NaiveDate) {
        let mut state = Self::locked(date_state());
        if state
            .get(session_id)
            .copied()
            .is_some_and(|held| held == today)
        {
            state.remove(session_id);
        }
    }

    /// 逐条把已序列化的附件消息写入会话，返回写入条数；写入失败立即向上传播。
    async fn write_messages(
        &self,
        session_id: &SessionId,
        messages: Vec<Message>,
        dates: Vec<Option<chrono::NaiveDate>>,
    ) -> Result<usize, SessionWriteError> {
        let mut written = 0;
        for (message, date) in messages.into_iter().zip(dates) {
            // 跨日通知在写入前抢占当天预留位：并发时机里只有抢到的那一份会落盘，
            // 序列化失败或本次写入失败都不留状态，后续时机仍可补发。
            let reserved = match date {
                Some(today) if Self::reserve_date(session_id, today) => Some(today),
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
                        Self::release_date(session_id, today);
                    }
                    let error = map_append_error(error);
                    tracing::error!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        written,
                        error = ?error,
                        "attachment_write_failed"
                    );
                    return Err(error);
                }
            }
        }
        Ok(written)
    }

    /// 动态附件收集：总开关 → 取消检查 → 累加式 waterfall → 主线程自留项。
    /// 静态段由请求组装时由 `static_attachments` 单独前置，不掺入本列表。
    async fn collect(
        &self,
        input: &CollectInput<'_>,
    ) -> Result<Vec<Attachment>, SessionWriteError> {
        if attachments_disabled() {
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %input.session_id,
                phase = ?input.phase,
                "attachment_collection_disabled"
            );
            return Ok(Vec::new());
        }
        if input.cancellation.is_cancelled() {
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %input.session_id,
                phase = ?input.phase,
                "attachment_collection_cancelled"
            );
            return Ok(Vec::new());
        }
        let messages = self.session_messages(input.session_id);
        let mut collected = self
            .collect_phase(self.payload_of(input, &messages))
            .await?;
        // 自留项属于主线程附件组（设计 §1688）：子代理轮次不注入主线程专属附件。
        if input.query_source.0 == MAIN_QUERY_SOURCE {
            collected.extend(self.self_retained(
                input.session_id,
                &input.model,
                &messages,
                &input.phase,
            ));
        }
        Ok(collected)
    }

    /// 取当前会话消息：收集本身 fail-open，读取失败按空列表继续并留痕。
    fn session_messages(&self, session_id: &SessionId) -> Vec<Message> {
        match self.session.api.get_session_messages(session_id, None) {
            Ok(view) => view.messages,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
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
    ) -> Result<Vec<Attachment>, SessionWriteError> {
        let session_id = payload.session_id.clone();
        let phase = payload.phase.clone();
        let collected = tokio::time::timeout(
            COLLECT_BUDGET,
            self.run
                .context()
                .waterfall::<AttachmentCollectEvent, _, _>(payload, |payload| async move {
                    Ok::<Vec<Attachment>, cordis_plugin_sdk::CallbackError>(payload.attachments)
                }),
        )
        .await;
        match collected {
            Ok(Ok(attachments)) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    phase = ?phase,
                    collected = attachments.len(),
                    "attachment_collected"
                );
                Ok(attachments)
            }
            Ok(Err(error)) => {
                tracing::error!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    phase = ?phase,
                    error = ?error,
                    "attachment_collect_dispatch_failed"
                );
                Err(SessionWriteError::Internal(format!(
                    "attachment collect dispatch failed: {error}"
                )))
            }
            Err(_) => {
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

    /// `session/next/closed` 订阅入口：丢弃该会话的自留项日期状态。
    pub fn on_session_closed(&self, session_id: &SessionId) {
        Self::locked(date_state()).remove(session_id);
    }

    /// token 服务缺席或计量失败：静态段限流跳过，本次收集的静态段全部保留。
    fn meter_unavailable(session_id: &SessionId, error: impl Debug) {
        tracing::warn!(
            target: LOG_TARGET,
            session_id = %session_id,
            error = ?error,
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
            Err(error) => {
                Self::meter_unavailable(session_id, error);
                return (None, None);
            }
        };
        match meter
            .api
            .get_effective_context_window_size(session_id, model)
        {
            Ok(limits) => (Some(limits.context_window), Some(meter)),
            Err(error) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "attachment_context_window_unavailable"
                );
                (None, Some(meter))
            }
        }
    }

    /// 未登记类型的字符串负载兜底（`createAttachmentMessage` 的最小实现）：直接把文本装进
    /// 用户侧附件消息。非字符串负载返回 `None`，由调用方按序列化失败上报。
    fn text_attachment_message(attachment: &Attachment) -> Option<Message> {
        let text = attachment.content.downcast_ref::<String>()?;
        let kind = serde_json::to_value(attachment.r#type).ok()?;
        let id = uuid::Uuid::new_v4().to_string();
        Some(Message {
            id: MessageId(id.clone()),
            uuid: id,
            role: MessageRole::User,
            kind: MessageKind::Attachment,
            content: vec![MessageBlock::Attachment(json!({
                "type": kind,
                "content": text,
            }))],
            timestamp: chrono::Utc::now().to_rfc3339(),
            model_response_id: None,
            usage: None,
            synthesized: false,
            is_api_error: false,
            stop_reason: None,
            is_persist: true,
            is_mute: false,
            meta: Default::default(),
        })
    }

    /// 按附件类型取已登记的序列化服务。
    fn registered_serializer(
        &self,
        attachment_type: AttachmentType,
    ) -> Option<Arc<dyn AttachmentSerializeService>> {
        Self::locked(&self.serializers)
            .iter()
            .find(|(registered, _)| *registered == attachment_type)
            .map(|(_, serializer)| Arc::clone(serializer))
    }

    /// 逐条序列化附件，每条附件产出一条消息；序列化失败的附件告警后跳过，
    /// 不影响其余附件。
    fn messages_of(&self, attachments: &[Attachment]) -> Vec<Message> {
        self.messages_of_with_date(attachments).0
    }

    fn messages_of_with_date(
        &self,
        attachments: &[Attachment],
    ) -> (Vec<Message>, Vec<Option<chrono::NaiveDate>>) {
        let mut messages = Vec::new();
        let mut dates = Vec::new();
        for attachment in attachments {
            match self.attachment_message(attachment) {
                Ok(message) => {
                    messages.push(message);
                    dates.push(
                        (attachment.r#type == AttachmentType::DateChange)
                            .then(|| chrono::Local::now().date_naive()),
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        target: LOG_TARGET,
                        attachment_type = ?attachment.r#type,
                        error = ?error,
                        "attachment_serialization_failed"
                    );
                }
            }
        }
        (messages, dates)
    }
}

impl AttachmentSerializeService for ContextAttachments {
    /// 按附件类型分发给已登记的序列化服务；未登记的类型返回 `InvalidInput`。
    fn serialize_attachment(&self, attachment: &Attachment) -> Result<Message, SessionError> {
        self.registered_serializer(attachment.r#type)
            .ok_or_else(|| {
                SessionError::InvalidInput(format!(
                    "no serializer registered for attachment type {:?}",
                    attachment.r#type
                ))
            })?
            .serialize_attachment(attachment)
    }
}

impl ContextAttachmentsApi for ContextAttachments {
    /// 按 `phase` 分发一次收集，返回注入决策后的附件：只供请求组装前置，不写会话。
    /// 分发失败或超时按无结果处理（fail-open），请求照常组装。
    fn collect_attachments<'a>(
        &'a self,
        payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Vec<Attachment>> {
        Box::pin(async move {
            let session_id = payload.session_id.clone();
            let model = payload.model.clone();
            let attachments = self.collect_phase(payload).await.unwrap_or_else(|error| {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "attachment_collect_fallback"
                );
                Vec::new()
            });
            self.decide_injection(&session_id, &model, attachments)
        })
    }

    /// 每条附件产出一条附件消息（对应 `createAttachmentMessage`）：优先用按类型登记的序列化服务；
    /// 未登记类型且负载是字符串时走兜底构造（自留项等文本附件依赖此路径），其余情况报
    /// `SerializationFailed`。
    fn attachment_message(&self, attachment: &Attachment) -> Result<Message, SessionWriteError> {
        if let Some(serializer) = self.registered_serializer(attachment.r#type) {
            return serializer
                .serialize_attachment(attachment)
                .map_err(|error| match error {
                    SessionError::NotFound => SessionWriteError::SessionNotFound,
                    SessionError::StaleRevision { expected, actual } => {
                        SessionWriteError::StaleRevision { expected, actual }
                    }
                    _ => SessionWriteError::SerializationFailed {
                        attachment_type: attachment.r#type,
                    },
                });
        }
        Self::text_attachment_message(attachment).ok_or(SessionWriteError::SerializationFailed {
            attachment_type: attachment.r#type,
        })
    }

    fn register_attachment_serialize_service(
        &self,
        attachment_type: AttachmentType,
        serializer: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        let mut serializers = Self::locked(&self.serializers);
        if serializers
            .iter()
            .any(|(registered, _)| *registered == attachment_type)
        {
            return Err(SessionError::InvalidInput(format!(
                "serializer already registered for attachment type {attachment_type:?}"
            )));
        }
        serializers.push((attachment_type, Arc::from(serializer)));
        Ok(())
    }

    /// 组装请求级静态附件段：每次请求重新求值，不写会话消息。
    fn static_attachments(&self, context: &AttachmentContext) -> Vec<Attachment> {
        let mut sections = self.static_sections(context);
        let meter = self.run.service_snapshot::<ContextTokenMeterService>().ok();
        let context_window = (context.context_window > 0).then_some(context.context_window);
        self.limit_static_sections(
            meter.as_deref(),
            &context.session_id,
            &context.model,
            context_window,
            &mut sections,
            &[],
        );
        sections
            .into_iter()
            .flat_map(|(_, attachments)| attachments)
            .collect()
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
