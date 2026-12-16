//! `range-compress` 的整机注册验证：真实工具运行时里可发现并调用该工具。
//!
//! 工具运行时用它自己的根作用域登记工具；会话用内存版 `SessionService`。这条用例回答的是
//! 「插件挂载后工具真的出现在工具目录里、经由运行时能执行」——业务逻辑细节见单元测试。

use crate::support;

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_session_management::plugin::codeagent::compact_range::{
    CompactRangeConfig, CompactRangePlugin,
};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageExt, MessageHead,
    MessageHeadExt, MessageId,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{AgentId, CallContext, SessionId, ToolCallId};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolGateway, ToolName, ToolOutcome,
    ToolPreparation, ToolRuntimeError, ToolRuntimeService,
};

fn limits() -> ToolRuntimeLimits {
    let n = |value| NonZeroUsize::new(value).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

fn recorder() -> observability_service_contracts::OperationRecorder {
    let n = |value| NonZeroUsize::new(value).unwrap();
    OperationRecordsHost::new(OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    })
    .unwrap()
    .recorder()
}

fn conversation(id: &str, wrap: fn(ConversationMessage) -> Message, text: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: text.to_owned(),
    }]);
    body.head = MessageHead {
        id: MessageId(id.to_owned()),
        ..MessageHead::new()
    };
    wrap(body)
}

/// 发起本轮调用的 assistant 消息：带一个 `range-compress` 工具调用块。
fn tool_call(id: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::ToolUse {
        id: ToolCallId::new("call-1"),
        name: "range-compress".to_owned(),
        input: serde_json::json!({}),
    }]);
    body.head = MessageHead {
        id: MessageId(id.to_owned()),
        ..MessageHead::new()
    };
    Message::Assistant(body)
}

/// 真实工具运行时 + `compact-range` 插件；返回运行时、作用域与已登记会话的消息。
struct Mounted {
    authority: Arc<ToolAuthority>,
    service: Arc<ToolRuntimeService>,
    session: Arc<support::FakeSession>,
    _fiber: cordis_plugin_sdk::FiberHandle,
    _runtime: Runtime,
}

async fn mount() -> Mounted {
    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let session = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("s1");
    session.register(&session_id);
    session.set_messages(vec![
        conversation("m1", Message::User, "first"),
        conversation("m2", Message::Assistant, "second"),
        tool_call("m3"),
    ]);
    root.plugin(support::FakeSessionPlugin, Arc::clone(&session))
        .await
        .unwrap();
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                CompactRangePlugin,
                CompactRangeConfig::enabled().with_tool_scope(Some(authority.root_scope())),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        !matches!(fiber.state().state, cordis_plugin_sdk::FiberState::Failed),
        "the range tool must mount: {:?}",
        fiber.state()
    );
    Mounted {
        authority,
        service,
        session,
        _fiber: fiber,
        _runtime: runtime,
    }
}

impl Mounted {
    fn context(&self) -> ToolCallContext {
        let caller = self
            .authority
            .caller(
                AgentId::from("agent".to_owned()),
                SessionId::from("s1".to_owned()),
                Vec::new(),
            )
            .unwrap();
        let access =
            ToolAccessPolicy::new(caller, self.authority.root_scope(), None, BTreeSet::new())
                .unwrap();
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(10),
            "alice".into(),
        );
        request.session_id = Some(SessionId::from("s1".to_owned()));
        request.tool_message_id = Some("m3".to_owned());
        ToolCallContext::new(request, access).unwrap()
    }

    async fn call(&self, arguments: serde_json::Value) -> serde_json::Value {
        let call = ToolCall {
            call_id: ToolCallId::from("call-1".to_owned()),
            name: ToolName::new("range-compress").unwrap(),
            arguments,
        };
        let prepared = match self.service.prepare(call, self.context()).await.unwrap() {
            ToolPreparation::Ready(prepared) => prepared,
            ToolPreparation::Finished(result) => match result.outcome() {
                Err(error) => panic!("the runtime rejected the call: {error}"),
                Ok(outcome) => panic!("the call finished during preparation: {outcome:?}"),
            },
        };
        let result = self.service.invoke(prepared).await.unwrap();
        let Ok(ToolOutcome::Completed(completed)) = result.outcome() else {
            panic!("the tool did not complete: {:?}", result.outcome())
        };
        completed
            .clone()
            .structured
            .expect("range-compress returns structured output")
    }
}

/// GT for 工具可见性：注册后能按名字发现并成功执行，历史区间被替换成摘要。
#[tokio::test]
async fn range_compress_is_registered_and_replaces_the_range() {
    let mounted = mount().await;

    let result = mounted
        .call(serde_json::json!({
            "ranges": [{
                "startId": "m1",
                "endId": "m2",
                "summary": "the first two messages"
            }]
        }))
        .await;

    assert_eq!(result["status"], "compressed");
    assert_eq!(result["replacedMessages"], 2);
    let messages = mounted.session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].head().id.0, "compress-m1-m2");
    assert_eq!(messages[1].head().id.0, "m3");
}

/// GT for 关闭开关：未开启时不登记工具，调用按「工具不存在」被拒绝。
#[tokio::test]
async fn range_compress_is_absent_when_disabled() {
    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let session = Arc::new(support::FakeSession::new());
    session.register(&SessionId::from("s1"));
    root.plugin(support::FakeSessionPlugin, Arc::clone(&session))
        .await
        .unwrap();
    root.spawn(
        PreparedPlugin::prepare(
            CompactRangePlugin,
            CompactRangeConfig::disabled().with_tool_scope(Some(authority.root_scope())),
        )
        .unwrap(),
    )
    .await
    .unwrap();

    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    let call = ToolCall {
        call_id: ToolCallId::from("call-1".to_owned()),
        name: ToolName::new("range-compress").unwrap(),
        arguments: serde_json::json!({ "ranges": [] }),
    };
    let caller = authority
        .caller(
            AgentId::from("agent".to_owned()),
            SessionId::from("s1".to_owned()),
            Vec::new(),
        )
        .unwrap();
    let access =
        ToolAccessPolicy::new(caller, authority.root_scope(), None, BTreeSet::new()).unwrap();
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "alice".into(),
    );
    request.session_id = Some(SessionId::from("s1".to_owned()));
    let context = ToolCallContext::new(request, access).unwrap();
    let prepared = service.prepare(call, context).await.unwrap();
    match prepared {
        ToolPreparation::Finished(result) => assert!(
            matches!(result.outcome(), Err(ToolRuntimeError::NotFound { .. })),
            "the disabled tool must be reported as not found: {:?}",
            result.outcome()
        ),
        ToolPreparation::Ready(_) => panic!("the disabled tool must not be callable"),
    }
}
