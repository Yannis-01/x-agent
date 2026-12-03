mod injection;
mod self_retained;
mod static_sections;

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use context_management_contracts::session_management::context::context_attachments::{
    Attachment, AttachmentCollectScope, AttachmentContext, AttachmentSectionHandle,
    AttachmentSerializeService, AttachmentType, AttachmentsCollectPayload, CollectType,
    ContextAttachmentsApi, SessionCreateEvent, SessionRestoreEvent, SessionWriteError,
    StaticAttachmentProvider,
};
use context_management_contracts::session_management::context::context_token_meter::MeterError;
use context_management_contracts::session_management::pending_deps::ModelId;
use context_management_contracts::session_management::pending_deps::ToolsContext;
use context_management_contracts::session_management::pending_deps::{QuerySource, ToolUseContext};
use context_management_contracts::session_management::pending_deps::{
    TurnEndPayload, TurnStartPayload,
};
use context_management_contracts::session_management::service::context::ContextTokenMeterService;
use context_management_contracts::session_management::service::context::context_attachments::AttachmentsCollectEvent;
use context_management_contracts::session_management::service::session::SessionService;
use context_management_contracts::session_management::session::{
    AppendMessageError, Message, MessageBlock, MessageId, MessageKind, MessageRole, SessionError,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PluginRunContext, ServiceVisibility};
use core_contracts::SessionId;
use serde_json::json;

const LOG_TARGET: &str = "codeagent_context_attachments";
/// 单个收集阶段的预算：到期后该阶段未完成结果丢弃，其他阶段独立完成并照常写入。
const COLLECT_BUDGET: Duration = Duration::from_millis(1000);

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

/// 轮次开始的用户输入：输入文本与可选的 IDE 选区。
type UserInput = (String, Option<Arc<dyn Any + Send + Sync>>);
/// 静态附件段：段名与本次收集产出的附件，按注册顺序排列。
type StaticSections = Vec<(String, Vec<Attachment>)>;
/// 附件类型 → 已登记的序列化服务。
type Serializers = Arc<Mutex<Vec<(AttachmentType, Arc<dyn AttachmentSerializeService>)>>>;
/// 静态段登记表：句柄 ID、段名与附件生成函数。
type Sections = Arc<Mutex<Vec<(u64, String, Arc<StaticAttachmentProvider>)>>>;
/// 自留项的会话状态：最近一次已发布的本地日期（`date_change` 只在跨日时发布一次）。
type LastDates = Arc<Mutex<HashMap<SessionId, chrono::NaiveDate>>>;

/// 一次附件收集的输入：各 `on_*` 入口把不同来源的事件归一化成它。
struct CollectInput<'a> {
    session_id: &'a SessionId,
    /// 本轮请求模型：注入决策按它解析上下文窗口。
    model: ModelId,
    collect_type: CollectType,
    messages: Vec<Message>,
    query_source: QuerySource,
    /// `None` 表示没有工具调用上下文（会话创建/恢复），按主线程处理。
    tool_use_context: Option<ToolUseContext>,
    /// 仅轮次开始有用户输入，存在即先跑用户输入阶段。
    user_input: Option<UserInput>,
}

/// 附件服务：按类型保存序列化服务，按句柄保存静态附件段；
/// 在会话与轮次事件上编排附件收集，并把收集结果写入会话。
#[derive(Clone)]
pub struct ContextAttachments {
    serializers: Serializers,
    sections: Sections,
    next_id: Arc<AtomicU64>,
    session: Arc<SessionService>,
    run: PluginRunContext,
    /// 按会话记录的自留项状态（最近一次已发布的本地日期）。
    last_dates: LastDates,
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
            last_dates: Arc::default(),
        }
    }

    fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 轮次开始：收集用户提到/全线程/主线程附件。静态段不在这里写入，由请求组装时前置。
    pub async fn on_turn_start(
        &self,
        payload: TurnStartPayload,
    ) -> Result<usize, SessionWriteError> {
        let TurnStartPayload {
            session_id,
            turn_id: _,
            model,
            input,
            tool_use_context,
            ide_selection,
            messages,
            query_source,
            ..
        } = payload;
        // 收集事件的载荷仍以不透明 `Any` 承载 IDE 选区，这里把契约层的选区块装箱传入。
        let ide_selection =
            ide_selection.map(|selection| Arc::new(selection) as Arc<dyn Any + Send + Sync>);
        let written = self
            .run_collection(CollectInput {
                session_id: &session_id,
                model,
                collect_type: CollectType::TurnStart,
                messages,
                query_source,
                tool_use_context: Some(tool_use_context),
                user_input: Some((input, ide_selection)),
            })
            .await?;
        Ok(written)
    }

    /// 轮次结束：并发收集全线程与主线程附件。
    pub async fn on_turn_end(&self, payload: TurnEndPayload) -> Result<usize, SessionWriteError> {
        let TurnEndPayload {
            session_id,
            turn_id: _,
            model,
            tool_use_context,
            messages,
            query_source,
        } = payload;
        self.run_collection(CollectInput {
            session_id: &session_id,
            model,
            collect_type: CollectType::TurnEnd,
            messages,
            query_source,
            tool_use_context: Some(tool_use_context),
            user_input: None,
        })
        .await
    }

    /// 会话创建：静态段是请求级内容，不写入会话；这里只保留订阅入口，避免把静态段持久化。
    pub async fn on_session_create(
        &self,
        event: SessionCreateEvent,
    ) -> Result<usize, SessionWriteError> {
        let SessionCreateEvent { session_id, .. } = event;
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            "static_attachments_deferred_to_request"
        );
        Ok(0)
    }

    /// 会话恢复：静态段是请求级内容，不插入恢复出来的历史；这里只保留订阅入口。
    pub async fn on_session_restore(
        &self,
        event: SessionRestoreEvent,
    ) -> Result<usize, SessionWriteError> {
        let SessionRestoreEvent { session_id, .. } = event;
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            "static_attachments_deferred_to_request"
        );
        Ok(0)
    }

    /// 逐条把附件写入会话，返回写入条数。这是设计规定的公开注入入口（设计 §2903），
    /// 因此注入决策（可见内容 / 预算 / 重复抑制）在这里统一执行：调用方不必、也不应再自行判定。
    /// 序列化失败的附件跳过，写入失败立即向上传播。
    pub async fn write_attachment_messages(
        &self,
        session_id: &SessionId,
        model: &ModelId,
        attachments: &[Attachment],
    ) -> Result<usize, SessionWriteError> {
        let accepted = self.decide_injection(session_id, model, attachments.to_vec());
        let (messages, dates) = self.messages_of_with_date(&accepted);
        self.write_messages(session_id, messages, dates).await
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
            match self
                .session
                .api
                .append_message(session_id, message, None)
                .await
            {
                Ok(_) => {
                    written += 1;
                    // 日期确认绑定到实际追加成功的那条消息，旧批次不会提交新批次的日期。
                    if let Some(date) = date {
                        Self::locked(&self.last_dates).insert(session_id.clone(), date);
                    }
                }
                Err(error) => {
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

    /// 收集并把结果写入会话，返回写入条数。注入决策在写入入口内执行一次。
    async fn run_collection(&self, input: CollectInput<'_>) -> Result<usize, SessionWriteError> {
        let session_id = input.session_id.clone();
        let model = input.model.clone();
        let attachments = self.collect(input).await?;
        self.write_attachment_messages(&session_id, &model, &attachments)
            .await
    }

    /// 动态附件收集：环境开关 → 取消检查 → 动态收集（累加式 waterfall）→ 自留项。
    /// 静态段由请求组装时经 `static_attachments` 单独前置，不掺入本列表。
    async fn collect(&self, input: CollectInput<'_>) -> Result<Vec<Attachment>, SessionWriteError> {
        let session_id = input.session_id;
        let model = input.model.clone();
        if attachments_disabled() {
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                collect_type = ?input.collect_type,
                "attachment_collection_disabled"
            );
            return Ok(Vec::new());
        }
        if input
            .tool_use_context
            .as_ref()
            .is_some_and(|context| context.cancellation.is_cancelled())
        {
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                collect_type = ?input.collect_type,
                "attachment_collection_cancelled"
            );
            return Ok(Vec::new());
        }
        // 自留项属于主线程附件组（设计 §1688）：子代理轮次不注入主线程专属附件。
        let main_thread = input
            .tool_use_context
            .as_ref()
            .is_none_or(|context| context.agent_id.is_none());
        let messages = input.messages.clone();
        let mut collected = self.gather_dynamic(input).await?;
        if main_thread {
            collected.extend(self.self_retained(session_id, &model, &messages));
        }
        Ok(collected)
    }

    /// 动态附件收集：用户输入阶段先跑，随后并发跑全线程与主线程阶段；
    /// 每阶段通过累加式 waterfall 分发，终端返回最终累加列表。
    async fn gather_dynamic(
        &self,
        input: CollectInput<'_>,
    ) -> Result<Vec<Attachment>, SessionWriteError> {
        let CollectInput {
            session_id,
            collect_type,
            messages,
            query_source,
            tool_use_context,
            user_input,
            ..
        } = input;
        let main_thread = tool_use_context
            .as_ref()
            .is_none_or(|context| context.agent_id.is_none());
        let mut collected = self
            .collect_user_input_phase(session_id, collect_type, &messages, user_input)
            .await?;
        let all_thread =
            self.collect_all_thread_phase(session_id, collect_type, &messages, query_source);
        let main_thread_collect = async {
            if !main_thread {
                return Ok(Vec::new());
            }
            self.collect_main_thread_phase(
                session_id,
                collect_type,
                &messages,
                tool_use_context.as_ref(),
            )
            .await
        };
        let (all_thread, main_thread) = tokio::join!(all_thread, main_thread_collect);
        collected.extend(all_thread?);
        collected.extend(main_thread?);
        Ok(collected)
    }

    async fn collect_user_input_phase(
        &self,
        session_id: &SessionId,
        collect_type: CollectType,
        messages: &[Message],
        user_input: Option<UserInput>,
    ) -> Result<Vec<Attachment>, SessionWriteError> {
        let Some((input, ide_selection)) = user_input else {
            return Ok(Vec::new());
        };
        self.collect_phase(Self::phase_payload(
            session_id,
            AttachmentCollectScope::UserInput,
            collect_type,
            messages,
            None,
            None,
            Some((input, ide_selection)),
        ))
        .await
    }

    async fn collect_all_thread_phase(
        &self,
        session_id: &SessionId,
        collect_type: CollectType,
        messages: &[Message],
        query_source: QuerySource,
    ) -> Result<Vec<Attachment>, SessionWriteError> {
        self.collect_phase(Self::phase_payload(
            session_id,
            AttachmentCollectScope::AllThread,
            collect_type,
            messages,
            Some(query_source),
            None,
            None,
        ))
        .await
    }

    async fn collect_main_thread_phase(
        &self,
        session_id: &SessionId,
        collect_type: CollectType,
        messages: &[Message],
        tool_use_context: Option<&ToolUseContext>,
    ) -> Result<Vec<Attachment>, SessionWriteError> {
        self.collect_phase(Self::phase_payload(
            session_id,
            AttachmentCollectScope::MainThread,
            collect_type,
            messages,
            None,
            tool_use_context,
            None,
        ))
        .await
    }

    /// 构造一个阶段载荷：共同字段集中在这里，新增 scope 时只需补阶段 helper。
    fn phase_payload(
        session_id: &SessionId,
        scope: AttachmentCollectScope,
        collect_type: CollectType,
        messages: &[Message],
        query_source: Option<QuerySource>,
        tool_use_context: Option<&ToolUseContext>,
        user_input: Option<UserInput>,
    ) -> AttachmentsCollectPayload {
        let (input, ide_selection) = match user_input {
            Some((input, ide_selection)) => (Some(input), ide_selection),
            None => (None, None),
        };
        AttachmentsCollectPayload {
            session_id: session_id.clone(),
            scope,
            collect_type,
            messages: messages.to_vec(),
            query_source,
            tool_use_context: tool_use_context.cloned(),
            input,
            ide_selection,
            attachments: Vec::new(),
        }
    }

    /// 发布一个阶段的附件收集 waterfall：订阅方以 Mapper 追加附件，终端返回累加结果。
    /// 分发/终端错误向上传播；只有预算超时按本阶段无结果处理并留痕。
    async fn collect_phase(
        &self,
        payload: AttachmentsCollectPayload,
    ) -> Result<Vec<Attachment>, SessionWriteError> {
        let session_id = payload.session_id.clone();
        let scope = payload.scope;
        let collected = tokio::time::timeout(
            COLLECT_BUDGET,
            self.run
                .context()
                .waterfall::<AttachmentsCollectEvent, _, _>(payload, |payload| async move {
                    Ok::<Vec<Attachment>, cordis_plugin_sdk::CallbackError>(payload.attachments)
                }),
        )
        .await;
        match collected {
            Ok(Ok(attachments)) => Ok(attachments),
            Ok(Err(error)) => {
                tracing::error!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    scope = ?scope,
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
                    scope = ?scope,
                    budget_ms = COLLECT_BUDGET.as_millis() as u64,
                    "attachment_collection_timeout"
                );
                Ok(Vec::new())
            }
        }
    }

    /// `session.closed` 订阅入口：丢弃该会话的自留项日期状态。
    pub fn on_session_closed(&self, session_id: &SessionId) {
        Self::locked(&self.last_dates).remove(session_id);
    }

    /// token 服务缺席或计量失败：静态段限流跳过，本次收集的静态段全部保留。
    fn meter_unavailable(session_id: &SessionId, error: Option<&MeterError>) {
        match error {
            Some(MeterError::AlreadyRegistered) => tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                meter_reason = "already_registered",
                "attachment_meter_unavailable"
            ),
            Some(MeterError::EstimateFailed(_)) => tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                meter_reason = "estimate_failed",
                "attachment_meter_unavailable"
            ),
            None => tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                meter_reason = "service_absent",
                "attachment_meter_unavailable"
            ),
        }
    }

    /// 解析 token 服务并查询当前会话的上下文窗口，返回 `(窗口大小, 已解析的服务)`。
    /// 服务每次收集只在这里解析一次：句柄交给静态段限流复用。
    /// 服务缺席或窗口查询失败时窗口为 `None`——此时不做静态段截断（不按 50 000 保底值误截），
    /// 只记一条 debug 说明。
    fn context_window(
        &self,
        session_id: &SessionId,
        model: &ModelId,
    ) -> (Option<u64>, Option<Arc<ContextTokenMeterService>>) {
        let Some(meter) = self
            .run
            .context()
            .reflect()
            .get::<ContextTokenMeterService>(ServiceVisibility::Published)
            .ok()
            .flatten()
        else {
            Self::meter_unavailable(session_id, None);
            return (None, None);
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

    /// 逐条序列化附件，每条附件产出一条消息；序列化失败的附件记 warn 后跳过，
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
        let meter = self
            .run
            .context()
            .reflect()
            .get::<ContextTokenMeterService>(ServiceVisibility::Published)
            .ok()
            .flatten();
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
