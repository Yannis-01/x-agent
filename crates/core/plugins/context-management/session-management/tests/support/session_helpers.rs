//! 跨测试目标共享的构造助手；本目录不放 `#[test]`。
//!
//! 本模块被两类编译单元各包含一次：库的 `cfg(test)` 目标经 `src/lib.rs` 以 `#[path]` 引入，
//! 每个集成测试目标各自以 `#[path]` 引入。因此这里只能通过 `codeagent_plugin_session_management::…`、
//! `core_contracts::…` 与 `core_services::…` 引用外部项，不得使用 `crate::…`。
//! 没有任何目标会用到全部助手（部分助手只被集成测试使用，在库的单测目标里是死代码），
//! 因此整模块放行 `dead_code`。
#![allow(dead_code)]

use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{ConversationMessageExt, MessageHeadExt};
use std::collections::HashMap;
use std::future::ready;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use codeagent_plugin_session_management::codeagent::session::config::{
    DEFAULT_BRAND, SessionConfig,
};
use codeagent_plugin_session_management::codeagent::session::events::SessionEventSink;
use codeagent_plugin_session_management::codeagent::transcript::PendingInits;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use context_management_contracts::BoxFuture;
use context_management_contracts::ToolCallId;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::service::session_meta::SessionMetaService;
use context_management_contracts::session::session::{
    MessageCreatedPayload, SessionClosedPayload, SessionCreatedPayload, SessionDeletedPayload,
    SessionStateRestoredPayload,
};
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, META_PROJECTION_VERSION, MetaChangedEntry, MetaError, MetaKey,
    MetaReceipt, MetaSnapshot, MetaValue, SessionMetaApi, SessionMetaLifecycle,
    SetSessionMetaParams,
};
use context_management_contracts::session::session_revert::events::MessageRemovedPayload;
use context_management_contracts::session::{
    AttachmentMessage, BoundaryMessage, ConversationMessage, Message, MessageBlock, MessageHead,
    MessageId, PartKind,
};
use context_management_contracts::transcript::TranscriptApi;
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::MetadataEventSource;

use super::SessionId;
// 本模块自身不引用 `ChainEntryInput`，只为调用方的 `use support::*` 带出；库的单测目标用不到它。
#[allow(unused_imports)]
pub use context_management_contracts::transcript::transcript::ChainEntryInput;

#[path = "in_memory_backend.rs"]
mod in_memory_backend;
pub use in_memory_backend::*;

/// 假件与支撑件的日志 target。
const LOG_TARGET: &str = "codeagent_test_support";

/// 助手样例消息：文本、思考、工具调用、工具结果四类块齐全，带用量与停止原因。
pub fn sample_message() -> Message {
    let mut body = ConversationMessage::new(vec![
        MessageBlock::Text {
            text: "hello".into(),
        },
        MessageBlock::Thinking {
            thinking: "plan".into(),
        },
        MessageBlock::ToolUse {
            id: ToolCallId::new("toolu_1"),
            name: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
        },
        MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("toolu_1"),
            content: serde_json::json!({"ok": true}),
            is_error: false,
        },
    ]);
    body.usage = Some(NormalizedTokenUsage {
        input_tokens: 1,
        output_tokens: 2,
        cache_creation_input_tokens: 3,
        cache_read_input_tokens: 4,
    });
    body.stop_reason = Some("end_turn".into());
    body.head = MessageHead {
        id: MessageId("msg-1".into()),
        uuid: "11111111-1111-4111-8111-111111111111".into(),
        timestamp: "2026-12-01T00:00:00.000Z".into(),
        ..MessageHead::new()
    };
    Message::Assistant(body)
}

/// 仅含一段文本的 user 消息；`uuid` 与 `timestamp` 留空，模拟尚未落盘的调用方输入。
pub fn user_message(id: &str, text: &str) -> Message {
    Message::User(text_body(id, text))
}

/// 仅含一段文本的 assistant 消息；`uuid` 与 `timestamp` 留空。
pub fn assistant_message(id: &str, text: &str) -> Message {
    Message::Assistant(text_body(id, text))
}

/// 用户发起的命令消息：user 消息，来源细分 `command`。
pub fn command_message(id: &str, content: Vec<MessageBlock>) -> Message {
    let mut message = message(id, Message::User, content);
    if let Some(body) = message.conversation_mut() {
        body.subtype = Some("command".into());
    }
    message
}

/// 压缩边界消息：只带消息头。
pub fn compact_boundary(id: &str) -> Message {
    Message::CompactBoundary(BoundaryMessage {
        head: text_head(id, String::new()),
    })
}

/// 文本附件消息：`subtype` 是提供方类型，`text` 是附件内容；与 `Attachment::text` 写进会话的
/// 形态一致，在界面上显示为文本片段。
pub fn text_attachment(subtype: &str, text: &str) -> Message {
    let mut message = attachment_message(subtype, serde_json::Value::String(text.into()));
    if let Message::Attachment(body) = &mut message {
        body.part_kind = Some(PartKind::Text);
    }
    message
}

/// 附件消息：`subtype` 是提供方类型，`content` 是附件元数据；没有界面片段类型，不出现在界面上。
pub fn attachment_message(subtype: &str, content: serde_json::Value) -> Message {
    Message::Attachment(AttachmentMessage {
        head: MessageHead {
            id: MessageId(format!("attachment-{subtype}")),
            ..MessageHead::new()
        },
        subtype: subtype.into(),
        content,
        part_kind: None,
    })
}

/// 指定类型与内容块的消息；`wrap` 是 `Message` 的变体构造函数（如 `Message::User`），
/// `uuid` 与 `timestamp` 留空。
pub fn message(
    id: &str,
    wrap: fn(ConversationMessage) -> Message,
    content: Vec<MessageBlock>,
) -> Message {
    let mut body = ConversationMessage::new(content);
    body.head = text_head(id, String::new());
    wrap(body)
}

/// 只含一段文本的会话消息体。
fn text_body(id: &str, text: &str) -> ConversationMessage {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text { text: text.into() }]);
    body.head = text_head(id, String::new());
    body
}

/// 测试消息头：带 `id`，其余字段取默认值（持久化、不静默）。
fn text_head(id: &str, timestamp: String) -> MessageHead {
    MessageHead {
        id: MessageId(id.into()),
        timestamp,
        ..MessageHead::new()
    }
}

/// `RecordingEventSink` 录下的事件，按发布顺序保存。/// `RecordingEventSink` 录下的事件，按发布顺序保存。
#[derive(Debug)]
pub enum RecordedEvent {
    /// 外层会话标识在前，业务属性在后；业务属性自身不带会话。
    Created(SessionId, SessionCreatedPayload),
    StateRestored(SessionId, SessionStateRestoredPayload),
    Closed(SessionId, SessionClosedPayload),
    Deleted(SessionId, SessionDeletedPayload),
    MessageCreated(SessionId, MessageCreatedPayload),
    MessageRemoved(SessionId, MessageRemovedPayload),
}

/// 记录型事件订阅方：`fail` 为真时记一条 warn 并丢弃事件，模拟订阅方失败不外溢到发布方。
#[derive(Clone)]
pub struct RecordingEventSink {
    pub events: Arc<Mutex<Vec<RecordedEvent>>>,
    pub fail: Arc<AtomicBool>,
    /// 会话绑定时声明的可见性：`(session, generation, disable_persistence)`。
    pub bindings: Arc<Mutex<Vec<(String, u64, bool)>>>,
}

impl SessionEventSink for RecordingEventSink {
    fn bind_scope(
        &self,
        session: &str,
        _workspace: &std::path::Path,
        generation: u64,
        disable_persistence: bool,
    ) -> Result<(), String> {
        self.bindings
            .lock()
            .expect("recording event sink poisoned")
            .push((session.to_owned(), generation, disable_persistence));
        Ok(())
    }

    fn created<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionCreatedPayload,
    ) -> BoxFuture<'a, ()> {
        self.record(RecordedEvent::Created(session_id.clone(), payload));
        Box::pin(async {})
    }

    fn state_restored<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionStateRestoredPayload,
    ) -> BoxFuture<'a, ()> {
        self.record(RecordedEvent::StateRestored(session_id.clone(), payload));
        Box::pin(async {})
    }

    fn closed(&self, session_id: &SessionId, payload: SessionClosedPayload) {
        self.record(RecordedEvent::Closed(session_id.clone(), payload));
    }

    fn deleted<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionDeletedPayload,
    ) -> BoxFuture<'a, ()> {
        self.record(RecordedEvent::Deleted(session_id.clone(), payload));
        Box::pin(async {})
    }

    fn message_created(&self, session_id: &SessionId, payload: MessageCreatedPayload) {
        self.record(RecordedEvent::MessageCreated(session_id.clone(), payload));
    }

    fn message_removed(&self, session_id: &SessionId, payload: MessageRemovedPayload) {
        self.record(RecordedEvent::MessageRemoved(session_id.clone(), payload));
    }
}

impl RecordingEventSink {
    fn record(&self, event: RecordedEvent) {
        if self.fail.load(Ordering::SeqCst) {
            tracing::warn!(target: LOG_TARGET, event = ?event, "recording_event_sink_dropped_event");
            return;
        }
        self.events
            .lock()
            .expect("recording event sink poisoned")
            .push(event);
    }
}

/// 会话元数据假件：会话 ID →（`(plugin_name, name)` → 值）。所有操作直接读写同一份内存映射，
/// 默认永不失败；回执里的修订号仅供断言调用链，不代表真实 transcript 修订。
#[derive(Clone, Default)]
pub struct FakeMetaApi {
    metas: Arc<Mutex<HashMap<SessionId, MetaSnapshot>>>,
    fail_writes: Arc<AtomicBool>,
}

impl FakeMetaApi {
    /// 让之后的写入返回 `Persist` 错误，用于验证调用方的失败回滚路径。
    pub fn fail_writes(&self, fail: bool) {
        self.fail_writes.store(fail, Ordering::SeqCst);
    }

    /// 直接写入一项元数据（写入方记为 `test`），用于布置测试前提。
    pub fn insert(&self, session_id: &SessionId, name: &str, value: MetaValue) {
        self.insert_with_plugin(session_id, "test", name, value);
    }

    /// 直接写入一项指定写入方的元数据，用于验证 `(plugin_name, name)` 键。
    pub fn insert_with_plugin(
        &self,
        session_id: &SessionId,
        plugin_name: &str,
        name: &str,
        value: MetaValue,
    ) {
        self.with(|metas| {
            metas
                .entry(session_id.clone())
                .or_default()
                .insert((plugin_name.to_owned(), name.to_owned()), value);
        });
    }

    fn with<R>(&self, update: impl FnOnce(&mut HashMap<SessionId, MetaSnapshot>) -> R) -> R {
        let mut metas = self.metas.lock().expect("fake session meta store poisoned");
        update(&mut metas)
    }
}

impl SessionMetaApi for FakeMetaApi {
    fn set_session_meta<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        if self.fail_writes.load(Ordering::SeqCst) {
            return Box::pin(ready(Err(MetaError::Persist {
                name: params.name,
                reason: "injected metadata write failure".into(),
            })));
        }
        self.insert_with_plugin(
            &params.session_id,
            &params.plugin_name,
            &params.name,
            params.value.clone(),
        );
        let snapshot =
            self.with(|metas| metas.get(&params.session_id).cloned().unwrap_or_default());
        let revision = snapshot.len() as u64;
        Box::pin(ready(Ok(MetaReceipt {
            session_id: params.session_id,
            transcript_revision: revision,
            metadata_projection_revision: revision,
            projection_version: META_PROJECTION_VERSION,
            changed_entries: vec![MetaChangedEntry {
                plugin_name: params.plugin_name,
                name: params.name,
                value: Some(params.value),
                source: MetadataEventSource::Set,
                transcript_revision: revision,
                metadata_projection_revision: revision,
            }],
            effective_snapshot: snapshot,
        })))
    }

    fn get_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
        plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        let key: MetaKey = (plugin_name.to_owned(), name.to_owned());
        let value = self.with(|metas| {
            metas
                .get(session_id)
                .and_then(|metas| metas.get(&key))
                .cloned()
        });
        Box::pin(ready(Ok(value)))
    }

    fn get_session_metas<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>> {
        let snapshot = self.with(|metas| metas.get(session_id).cloned().unwrap_or_default());
        Box::pin(ready(Ok(snapshot)))
    }

    fn delete_session_meta_key<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        let key: MetaKey = (params.plugin_name.clone(), params.name.clone());
        self.with(|metas| {
            if let Some(metas) = metas.get_mut(&params.session_id) {
                metas.remove(&key);
            }
        });
        let snapshot =
            self.with(|metas| metas.get(&params.session_id).cloned().unwrap_or_default());
        let revision = snapshot.len() as u64;
        Box::pin(ready(Ok(MetaReceipt {
            session_id: params.session_id,
            transcript_revision: revision,
            metadata_projection_revision: revision,
            projection_version: META_PROJECTION_VERSION,
            changed_entries: vec![MetaChangedEntry {
                plugin_name: params.plugin_name,
                name: params.name,
                value: None,
                source: MetadataEventSource::Delete,
                transcript_revision: revision,
                metadata_projection_revision: revision,
            }],
            effective_snapshot: snapshot,
        })))
    }

    fn delete_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        self.with(|metas| metas.remove(session_id));
        Box::pin(ready(Ok(())))
    }
}

/// 把内存后端登记进真实的契约层 `Transcript`，再包装成 Cordis 服务句柄。
pub fn transcript_service(backend: &InMemoryBackend) -> Arc<TranscriptService> {
    transcript_service_with_pending(backend).0
}

/// 同 [`transcript_service`]，但把转录侧的待落盘 init 登记表一并交出。
///
/// 会话服务必须与转录服务把握同一份登记表（`create_session` 往里登记、`append_entry` 物化），
/// 因此凡是构造 `Session` 的测试台都用这个入口。
pub fn transcript_service_with_pending(
    backend: &InMemoryBackend,
) -> (Arc<TranscriptService>, PendingInits) {
    let transcript = Transcript::new();
    transcript
        .register_store(Box::new(backend.clone()))
        .expect("a fresh transcript accepts its first backend");
    let pending = transcript.pending_inits();
    // 内存后端不实现派生，需要 fork 的测试直接用 JSONL 后端。
    let service = Arc::new(TranscriptService {
        api: Box::new(transcript),
    });
    (service, pending)
}

/// 会话元数据服务句柄，以及与它共享同一份存储的假件。
pub fn meta_service() -> (Arc<SessionMetaService>, FakeMetaApi) {
    let fake = FakeMetaApi::default();
    let service = Arc::new(SessionMetaService {
        lifecycle: Box::new(FakeLifecycle::default()),
        api: Box::new(fake.clone()),
    });
    (service, fake)
}

/// 测试用元数据门闩：只记录 create/open 与关闭收尾，不参与并发控制。
#[derive(Default)]
pub struct FakeLifecycle {
    generations: AtomicU64,
}

impl SessionMetaLifecycle for FakeLifecycle {
    fn session_opened(&self, _session_id: &SessionId) -> u64 {
        self.generations.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn begin_closing(&self, _session_id: &SessionId) -> Option<u64> {
        Some(self.generations.load(Ordering::SeqCst))
    }

    fn finish_closing<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _generation: u64,
    ) -> BoxFuture<'a, ()> {
        Box::pin(ready(()))
    }
}

/// 测试用配置：配置根目录指向 `dir`，品牌名 `codeagent`。
pub fn test_config(dir: &Path) -> SessionConfig {
    SessionConfig {
        config_home: dir.to_path_buf(),
        brand: DEFAULT_BRAND.to_owned(),
    }
}

/// 目录在会话里的存储写法：先 `canonicalize` 解析符号链接与 `..`，再去掉 Windows 规范路径的
/// verbatim 前缀（与插件里的 `simplify_verbatim` 同规则）。创建会话的断言用它给出期望值。
pub fn stored_cwd(path: &Path) -> std::path::PathBuf {
    let canonical = path.canonicalize().expect("the test directory exists");
    #[cfg(windows)]
    {
        let text = canonical.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(rest.to_string());
        }
    }
    canonical
}
