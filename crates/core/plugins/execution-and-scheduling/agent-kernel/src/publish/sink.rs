//! 生产 EventSink：durable 经白名单投影＋journal 保存回执，ephemeral 走瞬态预览
//! 通道，audit 走独立审计接缝（ports.md 4.7，contract_freeze.md 3.6/3.8/3.10）。
//!
//! `publish_durable` 的 Ok 只有取得 journal 保存确认（journal_identity／
//! journal_fact_id／cursor 三者齐全）才算 Published；未登记类型 Suppress，不写
//! journal，回执三个 journal 字段为 None。失败映射为 KernelError，由调用方登记
//! PublicationGap，不回滚源事实。ephemeral 不改已登记公开持久类；audit 永不进入
//! 普通业务事件流。

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_runtime_contracts::agent_kernel::{
    DurableEvent, EphemeralDelta, EventPublishReceipt, EventSink, ObservationAccepted,
    RequestAuditRecord,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    MessageDisplayInput, MessageDisplayWaterfall,
};
use agent_runtime_contracts::execution_and_scheduling::RunId as ContractRunId;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::agent_kernel::{KernelError, KernelErrorCode};
use core_contracts::sse_event::EventAppendInput;
use futures_util::future::BoxFuture;
use tokio::sync::broadcast;

use super::projector::{FactProjector, PROJECTION_VERSION};
use super::{PublicationBus, PublicationFailure};
use crate::r#loop::LoopHostContexts;

/// 瞬态预览通道容量（有界；丢弃最旧预览不影响持久事实）。
const PREVIEW_CAPACITY: usize = 1024;

/// 当前 UTC 纳秒（饱和转换，避免溢出）。
fn now_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// 生产 EventSink：接现有 SseEventBusService 的 journal 与发布键去重。
pub struct SseEventSink {
    bus: Arc<dyn PublicationBus>,
    projector: Arc<FactProjector>,
    workspace: Option<String>,
    /// 按 Turn／Run 解析会话工作区的宿主登记簿；缺席时回退构造 workspace。
    contexts: Option<Arc<dyn LoopHostContexts>>,
    /// 按调用编号取「请求执行的工具名称」：审批请求据此告诉用户是哪个工具在请求执行。
    tool_names: Option<Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>>,
    /// 文本增量展示前的变换出口；None 时保留原始展示文本。
    message_display: Option<PluginRunContext>,
    preview: Mutex<broadcast::Sender<EphemeralDelta>>,
    audit: Mutex<Vec<RequestAuditRecord>>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl SseEventSink {
    /// 以发布接缝、白名单投影器与已绑定 workspace 构造生产 sink。
    pub fn new(
        bus: Arc<dyn PublicationBus>,
        projector: Arc<FactProjector>,
        workspace: Option<String>,
    ) -> Self {
        Self::with_clock(bus, projector, workspace, Arc::new(now_nanos))
    }

    /// 注入时钟（测试用于确定性地命中／超出去重窗口）。
    pub fn with_clock(
        bus: Arc<dyn PublicationBus>,
        projector: Arc<FactProjector>,
        workspace: Option<String>,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        let (preview, _) = broadcast::channel(PREVIEW_CAPACITY);
        Self {
            bus,
            projector,
            workspace,
            contexts: None,
            tool_names: None,
            message_display: None,
            preview: Mutex::new(preview),
            audit: Mutex::new(Vec::new()),
            clock,
        }
    }

    /// 注入按 Turn／Run 解析工作区的宿主登记簿（生产装配用）。
    pub fn with_contexts(mut self, contexts: Option<Arc<dyn LoopHostContexts>>) -> Self {
        self.contexts = contexts;
        self
    }

    /// 注入展示变换出口：发布文本增量前派发 `MessageDisplayWaterfall`。
    pub fn with_message_display(mut self, context: Option<PluginRunContext>) -> Self {
        self.message_display = context;
        self
    }

    /// `MessageDisplay`：文本增量展示前可等待变换；返回 `Some` 时替换展示文本。
    async fn display_transform(&self, delta: &EphemeralDelta) -> Option<String> {
        use agent_runtime_contracts::agent_kernel::DeltaKind;
        if !matches!(delta.kind, DeltaKind::Text) {
            return None;
        }
        let context = self.message_display.as_ref()?;
        let turn = self
            .lock_audit()
            .ok()?
            .iter()
            .rev()
            .find(|record| record.run_id == delta.run_id && record.attempt_id == delta.attempt_id)?
            .turn_id
            .clone();
        let host = self
            .contexts
            .as_ref()?
            .context_for(&turn, &delta.run_id)?;
        let fact = agent_core_kernel::r#loop::model_response_id(&delta.attempt_id);
        let message_id = super::projector::message_id(&turn, &fact).ok()?;
        let text = delta
            .payload
            .content
            .get("text")?
            .as_str()?
            .to_owned();
        let input = MessageDisplayInput {
            session_id: core_contracts::SessionId::from(host.session_id.clone()),
            run_id: ContractRunId::new(delta.run_id.as_str()),
            turn_id: turn,
            message_id,
            part_id: delta.segment_id.as_str().to_owned(),
            delta: text,
            final_batch: false,
        };
        context
            .waterfall::<MessageDisplayWaterfall, _, _>(input, |_| async { Ok(None) })
            .await
            .ok()
            .flatten()
    }

    /// 注入「按调用编号取工具名称」的查询（生产装配用）。
    pub fn with_tool_names(
        mut self,
        tool_names: Option<Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>>,
    ) -> Self {
        self.tool_names = tool_names;
        self
    }

    /// Resolve workspace, session scope and message parent from the same host binding.
    fn preview_delta(&self, delta: &EphemeralDelta) -> Option<()> {
        use agent_runtime_contracts::agent_kernel::DeltaKind;
        let (name, text) = match delta.kind {
            DeltaKind::Reasoning if delta.segment_seq == 1 => ("message.part.updated", "Thinking…"),
            DeltaKind::ToolPreview if delta.segment_seq == 1 => {
                ("message.part.updated", "Preparing tool calls…")
            }
            DeltaKind::Text => (
                "message.part.delta",
                delta
                    .payload
                    .content
                    .get("text")?
                    .as_str()
                    .filter(|s| !s.is_empty())?,
            ),
            _ => return None,
        };
        let turn = self
            .lock_audit()
            .ok()?
            .iter()
            .rev()
            .find(|record| record.run_id == delta.run_id && record.attempt_id == delta.attempt_id)?
            .turn_id
            .clone();
        self.preview_part(
            &turn,
            &delta.run_id,
            &delta.attempt_id,
            delta.segment_id.as_str(),
            delta.segment_seq,
            name,
            text,
        )
    }

    fn preview_part(
        &self,
        turn: &core_contracts::TurnId,
        run: &core_contracts::agent_kernel::RunId,
        attempt: &core_contracts::agent_kernel::AttemptId,
        segment: &str,
        seq: u64,
        kind: &str,
        text: &str,
    ) -> Option<()> {
        use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
        use serde_json::json;
        let ctx = self.contexts.as_ref()?.context_for(turn, run)?;
        if &ctx.run_id != run {
            return None;
        }
        let workspace = ctx.workspace.filter(|s| !s.is_empty())?;
        let session = ctx.session_id.as_str();
        let parent = ctx.input_message_id.filter(|s| !s.is_empty())?;
        let fact = agent_core_kernel::r#loop::model_response_id(attempt);
        let id = super::projector::message_id(turn, &fact).ok()?;
        let now = chrono::Utc::now();
        let send = |name: &str, properties| {
            let key = format!("preview:{id}:{segment}:{seq}:{name}");
            self.bus.preview(
                PublicEventEnvelope::new(key, name, now.to_rfc3339(), properties)
                    .with_visibility(EnvelopeVisibility::Public)
                    .with_workspace(&workspace)
                    .with_session_id(session),
            );
        };
        if seq == 1 {
            send(
                "message.updated",
                json!({"info":{"id":id,"sessionID":session,"parentID":parent,
                "role":"assistant","time":{"created":now.timestamp_millis()}}}),
            );
        }
        if kind == "message.part.updated" {
            let time = now.timestamp_millis();
            send(
                "message.part.updated",
                json!({
                    "time":time, "part":{
                        "id":format!("{id}-progress"), "sessionID":session, "messageID":id,
                        "type":"reasoning", "text":text, "time":{"start":time,"end":time}
                    }
                }),
            );
            return Some(());
        }
        send(
            "message.part.delta",
            json!({"sessionID":session,"messageID":id,"partID":format!("{id}-0"),"field":"text","delta":text}),
        );
        Some(())
    }

    fn bind_event(
        &self,
        event: &DurableEvent,
    ) -> Result<(Option<String>, EventAppendInput), KernelError> {
        let context = self
            .contexts
            .as_ref()
            .and_then(|contexts| contexts.context_for(&event.turn_id, &event.run_id));
        let workspace = context
            .as_ref()
            .and_then(|ctx| ctx.workspace.clone())
            .or_else(|| self.workspace.clone());
        let session = context
            .as_ref()
            .map(|ctx| ctx.session_id.as_str().to_owned());
        let event_type = event.payload.event_type.as_str();
        let mut payload = event.payload.wire_payload.clone();
        let map = payload.as_object_mut().ok_or_else(|| {
            KernelError::new(KernelErrorCode::InvalidInput, "expected an event object")
        })?;
        if let Some(id) = &session {
            map.insert("sessionID".into(), serde_json::json!(id));
        }
        // Do not send conversation text to an unscoped stream after context loss.
        if matches!(event_type, "message.updated" | "message.part.updated")
            && let Some(nested) = map.get_mut(if event_type == "message.updated" {
                "info"
            } else {
                "part"
            })
        {
            let ctx = context.as_ref().ok_or_else(|| {
                KernelError::new(KernelErrorCode::NotReady, "message session unavailable")
            })?;
            nested["sessionID"] = serde_json::json!(ctx.session_id.as_str());
            if event_type == "message.updated"
                && ctx.run_id == event.run_id
                && let Some(parent) = &ctx.input_message_id
            {
                nested["parentID"] = serde_json::json!(parent);
            }
        }
        if event_type == "session.completed" {
            // The prompt admission response uses the run ID as prompt_id.
            map.insert("promptID".into(), serde_json::json!(event.run_id.as_str()));
        }
        // 审批请求要告诉用户是哪个工具在请求执行；按调用编号向权限服务查询。
        // 查不到时不补：宿主看到缺失的字段，而不是一个错误的工具名称。
        if event_type == "permission.asked"
            && let Some(call_id) = map.get("callID").and_then(|value| value.as_str())
            && let Some(tool_name) = self
                .tool_names
                .as_ref()
                .and_then(|lookup| lookup(event.run_id.as_str(), call_id))
        {
            map.entry("permission".to_owned())
                .or_insert_with(|| serde_json::Value::String(tool_name));
        }
        Ok((
            workspace,
            EventAppendInput::new(event_type, session, payload),
        ))
    }

    /// 订阅瞬态预览通道（在线增量，不占持久游标）。
    pub fn subscribe_preview(&self) -> Result<broadcast::Receiver<EphemeralDelta>, KernelError> {
        let guard = self.preview.lock().map_err(|_| {
            KernelError::new(
                KernelErrorCode::Internal,
                "preview channel lock is poisoned",
            )
        })?;
        Ok(guard.subscribe())
    }

    /// 清空旧瞬态预览（reset／断线／新 Run 后丢弃旧预览）。
    pub fn clear_preview(&self) -> Result<(), KernelError> {
        let mut guard = self.preview.lock().map_err(|_| {
            KernelError::new(
                KernelErrorCode::Internal,
                "preview channel lock is poisoned",
            )
        })?;
        let (sender, _) = broadcast::channel(PREVIEW_CAPACITY);
        // 替换发送端使旧接收端失效；持久事实与 journal 不受影响。
        *guard = sender;
        Ok(())
    }

    /// 独立审计账快照（永不进入普通业务事件流）。
    pub fn audit_records(&self) -> Result<Vec<RequestAuditRecord>, KernelError> {
        let guard = self.audit.lock().map_err(|_| {
            KernelError::new(
                KernelErrorCode::AuditUnavailable,
                "audit ledger lock is poisoned",
            )
        })?;
        Ok(guard.clone())
    }

    fn lock_audit(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, Vec<RequestAuditRecord>>, KernelError> {
        self.audit.lock().map_err(|_| {
            KernelError::new(
                KernelErrorCode::AuditUnavailable,
                "audit ledger lock is poisoned",
            )
        })
    }
}

fn map_failure(failure: PublicationFailure) -> KernelError {
    match failure {
        PublicationFailure::Conflict => KernelError::new(
            KernelErrorCode::PublishKeyConflict,
            "publish key conflicts with an accepted projection",
        ),
        PublicationFailure::WindowExpired => KernelError::new(
            KernelErrorCode::PublishWindowExpired,
            "publication is outside the dedup window",
        ),
        PublicationFailure::Invalid => KernelError::new(
            KernelErrorCode::InvalidInput,
            "publication is invalid or its type is not registered",
        ),
        PublicationFailure::Unavailable => KernelError::new(
            KernelErrorCode::JournalUnavailable,
            "event journal is unavailable",
        ),
        PublicationFailure::Retired => KernelError::new(
            KernelErrorCode::NotReady,
            "event bus generation has retired",
        ),
    }
}

impl EventSink for SseEventSink {
    fn ephemeral<'a>(&'a self, delta: EphemeralDelta) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let mut delta = delta;
            if let Some(display) = self.display_transform(&delta).await
                && let Some(content) = delta.payload.content.as_object_mut()
            {
                content.insert("text".into(), serde_json::Value::String(display));
            }
            // 瞬态预览：失败（无接收端）不改写任何已提交事实，也不写 journal。
            let guard = self.preview.lock().map_err(|_| {
                KernelError::new(
                    KernelErrorCode::Internal,
                    "preview channel lock is poisoned",
                )
            })?;
            let _ = guard.send(delta.clone());
            drop(guard);
            self.preview_delta(&delta);
            Ok(())
        })
    }

    fn publish_durable<'a>(
        &'a self,
        event: DurableEvent,
    ) -> BoxFuture<'a, Result<EventPublishReceipt, KernelError>> {
        Box::pin(async move {
            // 白名单二次闸门：未登记类型或投影版本不符 → Suppress，不写 journal。
            if !self.projector.is_registered(&event.payload.event_type)
                || event.payload.projection_version != PROJECTION_VERSION
            {
                return Ok(EventPublishReceipt {
                    publish_key: event.publish_key,
                    payload_digest: event.payload_digest,
                    journal_identity: None,
                    journal_fact_id: None,
                    cursor: None,
                });
            }
            let (workspace, input) = self.bind_event(&event)?;
            let issued_at = (self.clock)();
            let receipt = self
                .bus
                .publish(
                    workspace.clone(),
                    event.publish_key.clone(),
                    issued_at,
                    input,
                )
                .map_err(map_failure)?;
            // 只有 journal 实际保存后才分配身份与 cursor；三者齐全才算 Published。
            let journal = self.bus.journal();
            let view = agent_event_journal::EventView::global(workspace);
            let cursor = journal.cursor(&view, receipt.event.sequence);
            Ok(EventPublishReceipt {
                publish_key: event.publish_key,
                payload_digest: event.payload_digest,
                journal_identity: Some(journal.identity()),
                journal_fact_id: Some(receipt.event.id),
                cursor: Some(cursor),
            })
        })
    }

    fn audit_before_send<'a>(
        &'a self,
        record: RequestAuditRecord,
    ) -> BoxFuture<'a, Result<ObservationAccepted, KernelError>> {
        Box::pin(async move {
            let accepted = ObservationAccepted {
                model_request_id: record.model_request_id.clone(),
                attempt_id: record.attempt_id.clone(),
                request_digest: record.request_digest.clone(),
            };
            let turn = record.turn_id.clone();
            let run = record.run_id.clone();
            self.lock_audit()?.push(record);
            self.preview_part(
                &turn,
                &run,
                &accepted.attempt_id,
                "dispatch",
                1,
                "message.part.updated",
                "Waiting for model…",
            );
            Ok(accepted)
        })
    }
}
