//! 审批插件登记公开事件映射后，经事件总线发布迁移后形态的权限通知。
//!
//! 四条事件按注册器形态登记：账本记录携带进程事件名（领域名），会话外层是路由目标，
//! 载荷保持业务字段；对外事件名与 SDK 字段由读侧翻译表换算。子代理的询问按继承树根
//! 路由到根会话，根节点自己的询问保持原会话；asked 的消息归属按原始会话补全。

pub mod support;

use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use codeagent_plugin_permission_approval::{
    ApprovalConfig, ApprovalLimits, PermissionApprovalPlugin,
};
use codeagent_plugin_sdk_integration::plugin::public_events::{
    PublicEventAdapterConfig, PublicEventAdaptersPlugin,
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use context_management_contracts::session::service::session::SessionService;
use context_management_contracts::session::session::SessionApi;
use context_management_contracts::session::ConversationMessageExt;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, ConversationMessage, CreateSessionParams,
    CrossProjectResumeResult, DeleteMessageError, ExportResponse, ForkError, InsertMessageError,
    ListSessionsParams, Message, MessageBlock, MessageExt, MessageId, MessageRange,
    MessageRevision, MessageView, MessageWriteError, ReplaceMessageError, ResetMessagesError,
    RewindMessageError, SessionCloseReason, SessionError, SessionHandle, SessionInfo,
    SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::{BoxFuture, SessionId};
use core_contracts::{AgentIdentity, ToolCallId};
use core_runtime_services::event_scopes::{
    EventScopesService, SessionVisibility, normalize_workspace,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Runtime};
use permission_contracts::events::{
    PermissionEffectOutcome, PermissionReply, PermissionRequestEffectResolved,
    PermissionRequestEffectResolvedProperties, PublicEvent,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use support::permission_approval::{TestClock, TestManager};

/// 只实现读取消息视图的会话替身；其余操作与权限询问映射无关，返回不支持。
struct ToolCallSessions;

fn unsupported() -> SessionError {
    SessionError::Internal("the fake session does not support this operation".into())
}

fn unsupported_write() -> MessageWriteError {
    MessageWriteError::SessionNotFound
}

impl SessionApi for ToolCallSessions {
    fn create_session(
        &self,
        _params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn open_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _cwd: Option<std::path::PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn get_cwd(&self, _session_id: &SessionId) -> Result<std::path::PathBuf, SessionError> {
        Err(unsupported())
    }

    fn change_cwd(
        &self,
        _session_id: &SessionId,
        _target_dir: std::path::PathBuf,
    ) -> Result<std::path::PathBuf, SessionError> {
        Err(unsupported())
    }

    fn close_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _reason: Option<SessionCloseReason>,
    ) -> BoxFuture<'_, Result<CloseReport, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'_, Result<(), SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn list_sessions(
        &self,
        _params: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn get_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'_, Result<SessionResponse, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn list_children<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, ForkError>> {
        Box::pin(async { Err(ForkError::SessionNotFound) })
    }

    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<context_management_contracts::CancellationToken>,
    ) -> BoxFuture<'_, Result<Vec<SessionLogEntry>, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn check_cross_project_resume(
        &self,
        _session_id: &SessionId,
        _new_cwd: &std::path::Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        Err(unsupported())
    }

    fn export_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _filename: Option<&'a str>,
    ) -> BoxFuture<'_, Result<ExportResponse, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn get_session_messages(
        &self,
        _session_id: &SessionId,
        _revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        let mut message = Message::Assistant(ConversationMessage::new(vec![
            MessageBlock::ToolUse {
                id: ToolCallId::new("c-1"),
                name: "Bash".into(),
                input: serde_json::json!({ "command": "echo hello" }),
            },
        ]));
        message.head_mut().id = MessageId("m-2".into());
        Ok(MessageView {
            revision: MessageRevision {
                revision_id: String::new(),
            },
            messages: vec![message],
        })
    }

    fn append_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'_, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async { Err(AppendMessageError::Write(unsupported_write())) })
    }

    fn replace_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'_, Result<AppendReceipt, ReplaceMessageError>> {
        Box::pin(async { Err(ReplaceMessageError::Write(unsupported_write())) })
    }

    fn insert_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _before_message_id: Option<MessageId>,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'_, Result<AppendReceipt, InsertMessageError>> {
        Box::pin(async { Err(InsertMessageError::Write(unsupported_write())) })
    }

    fn delete_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'_, Result<AppendReceipt, DeleteMessageError>> {
        Box::pin(async { Err(DeleteMessageError::Write(unsupported_write())) })
    }

    fn rewind_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'_, Result<AppendReceipt, RewindMessageError>> {
        Box::pin(async { Err(RewindMessageError::Write(unsupported_write())) })
    }

    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'_, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async { Err(ResetMessagesError(unsupported_write())) })
    }
}

async fn mount_session_service(root: &Context) {
    root.plugin(
        SessionPlugin,
        Arc::new(SessionService {
            api: Box::new(ToolCallSessions),
        }),
    )
    .await
    .unwrap()
    .ready()
    .await
    .unwrap();
}

/// 会话替身以普通插件挂载，使发布的服务对审批插件的映射可见。
struct SessionPlugin;

impl Plugin for SessionPlugin {
    type Config = Arc<SessionService>;
    type Input = Arc<SessionService>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.permission-session"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, sessions: &Self::Input) -> std::io::Result<()> {
        ctx.provide(sessions.clone())
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}

/// 挂载事件作用域、事件总线、公开事件适配器、会话替身和审批插件，返回总线订阅口。
async fn mount_approval_events(
    limits: ApprovalLimits,
) -> (
    Runtime,
    EventScopesService,
    Arc<TestClock>,
    TestManager,
    tokio::sync::broadcast::Receiver<
        core_contracts::sse_event::ServerEvent,
    >,
) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let scopes_plugin = context.plugin(
        codeagent_plugin_plugin_framework::EventScopesPlugin,
        (),
    ).await.unwrap();
    scopes_plugin.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let bus_plugin = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: PublicEventCatalog::default(),
                options: EventBusOptions::default(),
                scopes: Some(Arc::new(scopes.clone())),
                output: None,
            },
        )
        .await
        .unwrap();
    bus_plugin.ready().await.unwrap();
    let adapter = context
        .plugin(
            PublicEventAdaptersPlugin,
            PublicEventAdapterConfig::default(),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    mount_session_service(&context).await;
    let clock = Arc::new(TestClock::default());
    let approval = context
        .plugin(
            PermissionApprovalPlugin,
            ApprovalConfig {
                limits,
                clock: clock.clone(),
                register_builtin_effects: false,
                ..ApprovalConfig::default()
            },
        )
        .await
        .unwrap();
    approval.ready().await.unwrap();
    let bus = context
        .get::<SseEventBusService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let manager = TestManager(
        context
            .get::<codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService>()
            .unwrap(),
    );
    (runtime, scopes, clock, manager, bus.subscribe())
}

/// 子代理身份：自己的会话是 `child`，主会话是 `root`。
fn child_identity() -> AgentIdentity {
    AgentIdentity {
        agent_id: "child".into(),
        main_agent_id: "root".into(),
        main_session_id: "root".into(),
        session_id: "child".into(),
        parent_agent_id: Some("root".into()),
        parent_session_id: Some("root".into()),
        ..AgentIdentity::default()
    }
}

/// 子会话发起、带工具调用定位的询问请求。
fn subagent_ask(key: &str, call_id: &str) -> CreateAskRequest {
    let mut r = support::permission_approval::request(key);
    r.scope.session = Some("child".into());
    r.identity = Some(child_identity());
    r.presentation.details = json!({
        "tool": "Bash",
        "arguments": { "command": "git push" },
        "tool_call": { "callID": call_id },
        "patterns": [],
        "always": []
    });
    r
}

/// 根代理自己发起的询问：保持原会话，没有子代理身份。
fn root_ask(key: &str, call_id: &str) -> CreateAskRequest {
    let mut r = subagent_ask(key, call_id);
    r.scope.session = Some("root".into());
    r.identity = None;
    r
}

async fn next_event(
    events: &mut tokio::sync::broadcast::Receiver<
        core_contracts::sse_event::ServerEvent,
    >,
) -> core_contracts::sse_event::ServerEvent {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap()
}

/// SDV for approval public events.
/// # Brief
/// After the approval plugin registers its mappings, a subagent ask, its reply and the
/// long-term effect reach the bus as envelope-path records: the domain event name, the routed
/// session on the record, and the snake_case payload with the message attribution completed.
#[tokio::test]
async fn approval_events_reach_the_bus_with_the_public_shape() {
    let (runtime, scopes, _clock, m, mut events) =
        mount_approval_events(ApprovalLimits::default()).await;
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("permission-approval-public-events")
            .to_string_lossy(),
    )
    .unwrap();
    let _root = scopes
        .0
        .bind_session("root", &workspace, 1, SessionVisibility::Public)
        .unwrap();
    let _child = scopes
        .0
        .bind_session("child", &workspace, 2, SessionVisibility::Public)
        .unwrap();
    let context = runtime.context();

    let receipt = m
        .create_permission_ask(subagent_ask("bus-asked", "c-1"))
        .await
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission-approval/request.asked");
    assert_eq!(
        event.session_id.as_deref(),
        Some("root"),
        "a subagent ask is routed to the inheritance tree root"
    );
    assert_eq!(event.parent_session_id, None);
    assert_eq!(
        event.payload,
        json!({
            "request_id": receipt.request.id,
            "tool": "Bash",
            "input": { "command": "git push" },
            "patterns": [],
            "always": [],
            "call_id": "c-1",
            "message_id": "m-2"
        })
    );

    m.reply_permission_approval(support::permission_approval::reply(
        &receipt.request.id,
        "r1",
        ReplyChoice::Once,
    ))
    .await
    .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission-approval/request.resolved");
    assert_eq!(
        event.session_id.as_deref(),
        Some("root"),
        "a subagent reply is routed to the inheritance tree root"
    );
    assert_eq!(event.payload["request_id"], json!(receipt.request.id));
    assert_eq!(event.payload["outcome"], json!("approved"));
    assert_eq!(event.payload["reply"], json!("once"));
    assert!(event.payload["revision"].as_u64().unwrap() >= 1);
    assert!(
        event.payload.get("identity").is_none(),
        "the tree stays internal: {}",
        event.payload
    );

    // 长期授权结果：以发布方构造的迁移后信封形态直接发出。
    context
        .emit::<PermissionRequestEffectResolved>(
            PermissionRequestEffectResolved::envelope(
                "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e24".into(),
                "2026-12-08T02:08:03.407Z".into(),
                Some("root"),
                None,
                PermissionRequestEffectResolvedProperties {
                    request_id: receipt.request.id.clone(),
                    extras: Default::default(),
                    outcome: PermissionEffectOutcome::Applied,
                    effective_reply: Some(PermissionReply::Always),
                    reason: None,
                    revision: 2,
                    identity: None,
                },
            ),
        )
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission-approval/request.effect_resolved");
    assert_eq!(event.session_id.as_deref(), Some("root"));
    assert_eq!(
        event.payload,
        json!({
            "request_id": receipt.request.id,
            "outcome": "applied",
            "effective_reply": "always",
            "revision": 2
        })
    );
}

/// SDV for root-owned asks and message attribution.
/// # Brief
/// A root agent's own ask keeps its own session, a missing `message_id` is completed from the
/// session message that owns the tool call, an existing one is kept, and an unknown tool call
/// stays without attribution.
#[tokio::test]
async fn root_asks_keep_their_session_and_complete_the_message_id() {
    let (_runtime, scopes, _clock, m, mut events) =
        mount_approval_events(ApprovalLimits::default()).await;
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("permission-approval-root-asks")
            .to_string_lossy(),
    )
    .unwrap();
    let _root = scopes
        .0
        .bind_session("root", &workspace, 1, SessionVisibility::Public)
        .unwrap();

    m.create_permission_ask(root_ask("root-completed", "c-1"))
        .await
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.event_type, "permission-approval/request.asked");
    assert_eq!(event.session_id.as_deref(), Some("root"));
    assert_eq!(event.payload["message_id"], json!("m-2"));

    let mut kept = root_ask("root-kept", "c-1");
    kept.presentation.details["tool_call"] = json!({ "callID": "c-1", "messageID": "m-9" });
    m.create_permission_ask(kept).await.unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.payload["message_id"], json!("m-9"));

    let unknown = m
        .create_permission_ask(root_ask("root-unknown", "c-unknown"))
        .await
        .unwrap();
    let event = next_event(&mut events).await;
    assert_eq!(event.payload["request_id"], json!(unknown.request.id));
    assert!(event.payload.get("message_id").is_none());
}

/// SDV for terminal-event routing.
/// # Brief
/// A subagent's timeout and terminal state are routed to the inheritance tree root, and the tree
/// stays out of the ledger payload.
#[tokio::test]
async fn subagent_terminal_events_reach_the_root_session_without_the_tree() {
    let (_runtime, scopes, clock, m, mut events) = mount_approval_events(ApprovalLimits {
        default_timeout: Some(Duration::from_secs(5)),
        ..Default::default()
    })
    .await;
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("permission-approval-terminal-events")
            .to_string_lossy(),
    )
    .unwrap();
    let _root = scopes
        .0
        .bind_session("root", &workspace, 1, SessionVisibility::Public)
        .unwrap();
    let _child = scopes
        .0
        .bind_session("child", &workspace, 2, SessionVisibility::Public)
        .unwrap();

    let receipt = m
        .create_permission_ask(subagent_ask("bus-expire", "c-1"))
        .await
        .unwrap();
    let asked = next_event(&mut events).await;
    assert_eq!(asked.event_type, "permission-approval/request.asked");

    clock.advance(5_000);
    m.wait_permission_approval(receipt.request.id.clone())
        .await
        .unwrap();
    let timeout = next_event(&mut events).await;
    assert_eq!(timeout.event_type, "permission-approval/request.timed_out");
    assert_eq!(
        timeout.session_id.as_deref(),
        Some("root"),
        "a subagent timeout is routed to the inheritance tree root"
    );
    assert_eq!(timeout.payload["request_id"], json!(receipt.request.id));
    assert!(
        timeout.payload.get("inheritance_tree").is_none(),
        "the tree stays internal: {}",
        timeout.payload
    );
    let resolved = next_event(&mut events).await;
    assert_eq!(resolved.event_type, "permission-approval/request.resolved");
    assert_eq!(
        resolved.session_id.as_deref(),
        Some("root"),
        "a subagent terminal state is routed to the inheritance tree root"
    );
    assert_eq!(resolved.payload["outcome"], json!("expired"));
    assert!(
        resolved.payload.get("inheritance_tree").is_none(),
        "the tree stays internal: {}",
        resolved.payload
    );
}
