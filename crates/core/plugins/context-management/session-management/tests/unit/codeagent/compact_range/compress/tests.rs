//! `range-compress` 业务逻辑的单元测试：区间校验、多区间提交、修订冲突与子 agent 判定。
//!
//! 用内存版 `SessionService` 验证：合法区间被替换成摘要消息、非法区间只返回工具错误。

use super::*;
use crate::codeagent::compact_range::state::RangeState;
use crate::support::{FakeSession, FakeSessionPlugin};
use cordis_plugin_sdk::{Context, FiberHandle, InjectSpec, PluginRunContext, sdk::FunctionPlugin};
use core_contracts::ToolCallId;
use std::convert::Infallible;
use std::sync::Mutex;

/// 挂载一个只依赖会话服务的空插件，取出它的运行上下文。
async fn run_context(context: &Context) -> (PluginRunContext, FiberHandle) {
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    let fiber = context
        .plugin(
            FunctionPlugin::new(
                "test.compact-range.run-context",
                move |run: PluginRunContext, _: Arc<()>| {
                    let _ = send.lock().unwrap().take().unwrap().send(run);
                    async { Ok::<(), Infallible>(()) }
                },
            )
            .inject(InjectSpec::none().require::<SessionService>()),
            (),
        )
        .await
        .unwrap();
    let run = receive.await.unwrap();
    (run, fiber)
}

/// 挂载测试会话并构造引用状态。
async fn mounted_with(
    messages: Vec<Message>,
) -> (
    cordis_plugin_sdk::Runtime,
    Arc<FakeSession>,
    SessionId,
    CompactRange,
    FiberHandle,
    FiberHandle,
) {
    let (runtime, root) = crate::support::runtime();
    let fake = Arc::new(FakeSession::new());
    let session_id = SessionId::from("s1");
    fake.register(&session_id);
    fake.set_messages(messages.clone());
    let session_plugin = root
        .plugin(FakeSessionPlugin, Arc::clone(&fake))
        .await
        .unwrap();
    let (run, run_plugin) = run_context(&root).await;
    let state = Arc::new(RangeState::default());
    state.rebuild(&session_id, &messages);
    let tool = CompactRange::new(run, state);
    (runtime, fake, session_id, tool, session_plugin, run_plugin)
}

/// 默认测试会话：两条历史消息 + 一条发起本轮调用的 assistant 消息。
async fn mounted() -> (
    cordis_plugin_sdk::Runtime,
    Arc<FakeSession>,
    SessionId,
    CompactRange,
    FiberHandle,
    FiberHandle,
) {
    mounted_with(vec![
        conversation("m1", Message::User, "first"),
        conversation("m2", Message::Assistant, "second"),
        tool_call("m3"),
    ])
    .await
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
        name: RANGE_COMPRESS_TOOL_NAME.to_owned(),
        input: json!({}),
    }]);
    body.head = MessageHead {
        id: MessageId(id.to_owned()),
        ..MessageHead::new()
    };
    Message::Assistant(body)
}

/// 只有 tool_use、没有配对 tool_result 的 assistant 消息。
fn tool_use(id: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::ToolUse {
        id: ToolCallId::new("call-0"),
        name: "Bash".to_owned(),
        input: json!({}),
    }]);
    body.head = MessageHead {
        id: MessageId(id.to_owned()),
        ..MessageHead::new()
    };
    Message::Assistant(body)
}

fn spec(start_id: &str, end_id: &str) -> RangeSpecInput {
    RangeSpecInput {
        start_id: start_id.to_owned(),
        end_id: end_id.to_owned(),
        summary: "the compressed part".to_owned(),
    }
}

fn input(ranges: Vec<RangeSpecInput>) -> CompressRangeInput {
    CompressRangeInput {
        ranges,
        topic: None,
    }
}

/// UT for 合法区间：替换成一条 `compress-{start}-{end}` 摘要消息，工具结果报告条数。
#[tokio::test]
async fn compress_replaces_range_with_summary() {
    let (_runtime, fake, session_id, tool, _session_plugin, _run_plugin) = mounted().await;

    let result = tool
        .compress_range(&session_id, input(vec![spec("msg-1", "msg-2")]), Some("m3"))
        .await
        .unwrap();

    assert_eq!(result["status"], "compressed");
    assert_eq!(result["replacedMessages"], 2);
    assert_eq!(result["ranges"][0]["messageId"], "compress-msg-1-msg-2");
    let messages = fake.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].head().id.0, "compress-msg-1-msg-2");
    assert!(matches!(
        messages[0].conversation(),
        Some(body) if matches!(
            body.content.as_slice(),
            [MessageBlock::Text { text }] if text == "Compressed range\nthe compressed part"
        )
    ));
    assert_eq!(messages[1].head().id.0, "m3");
}

/// UT for 原始消息标识：`msg-N` 解析不到时按消息标识定位。
#[tokio::test]
async fn compress_accepts_raw_message_ids() {
    let (_runtime, fake, session_id, tool, _session_plugin, _run_plugin) = mounted().await;

    let result = tool
        .compress_range(&session_id, input(vec![spec("m1", "m2")]), Some("m3"))
        .await
        .unwrap();

    assert_eq!(result["status"], "compressed");
    assert_eq!(fake.messages_snapshot().len(), 2);
}

/// UT for 多区间：一次调用替换多段，按起点倒序写入。
#[tokio::test]
async fn compress_commits_multiple_ranges_in_one_call() {
    let (_runtime, fake, session_id, tool, _session_plugin, _run_plugin) = mounted_with(vec![
        conversation("m1", Message::User, "first"),
        conversation("m2", Message::Assistant, "second"),
        conversation("m3", Message::User, "third"),
        conversation("m4", Message::Assistant, "fourth"),
        tool_call("m5"),
    ])
    .await;

    let result = tool
        .compress_range(
            &session_id,
            input(vec![spec("msg-1", "msg-2"), spec("msg-3", "msg-4")]),
            Some("m5"),
        )
        .await
        .unwrap();

    assert_eq!(result["status"], "compressed");
    assert_eq!(result["replacedMessages"], 4);
    let messages = fake.messages_snapshot();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].head().id.0, "compress-msg-1-msg-2");
    assert_eq!(messages[1].head().id.0, "compress-msg-3-msg-4");
    assert_eq!(messages[2].head().id.0, "m5");
}

/// UT for 重叠区间：返回 `invalid_range`，会话不变。
#[tokio::test]
async fn compress_rejects_overlapping_ranges() {
    let (_runtime, fake, session_id, tool, _session_plugin, _run_plugin) = mounted_with(vec![
        conversation("m1", Message::User, "first"),
        conversation("m2", Message::Assistant, "second"),
        conversation("m3", Message::User, "third"),
        tool_call("m4"),
    ])
    .await;

    let result = tool
        .compress_range(
            &session_id,
            input(vec![spec("msg-1", "msg-2"), spec("msg-2", "msg-3")]),
            Some("m4"),
        )
        .await
        .unwrap();

    assert_eq!(result["code"], "invalid_range");
    assert_eq!(fake.messages_snapshot().len(), 4);
}

/// UT for 端点不存在：返回 `not_found`，会话不变。
#[tokio::test]
async fn compress_rejects_unknown_endpoint() {
    let (_runtime, fake, session_id, tool, _session_plugin, _run_plugin) = mounted().await;

    let result = tool
        .compress_range(&session_id, input(vec![spec("msg-1", "msg-9")]), Some("m3"))
        .await
        .unwrap();

    assert_eq!(result["status"], "error");
    assert_eq!(result["code"], "not_found");
    assert_eq!(fake.messages_snapshot().len(), 3);
}

/// UT for 顺序倒置：返回 `invalid_range`，会话不变。
#[tokio::test]
async fn compress_rejects_reversed_range() {
    let (_runtime, fake, session_id, tool, _session_plugin, _run_plugin) = mounted().await;

    let result = tool
        .compress_range(&session_id, input(vec![spec("msg-2", "msg-1")]), Some("m3"))
        .await
        .unwrap();

    assert_eq!(result["code"], "invalid_range");
    assert_eq!(fake.messages_snapshot().len(), 3);
}

/// UT for 吞掉本轮调用：区间包含发起调用的 assistant 消息时拒绝。
#[tokio::test]
async fn compress_rejects_range_covering_current_call() {
    let (_runtime, fake, session_id, tool, _session_plugin, _run_plugin) = mounted().await;

    let result = tool
        .compress_range(&session_id, input(vec![spec("msg-1", "m3")]), Some("m3"))
        .await
        .unwrap();

    assert_eq!(result["code"], "invalid_range");
    assert_eq!(fake.messages_snapshot().len(), 3);
}

/// UT for 配对断开：区间里只有 tool_use 没有配对 tool_result 时拒绝。
#[tokio::test]
async fn compress_rejects_split_tool_pair() {
    let (_runtime, fake, session_id, tool, _session_plugin, _run_plugin) = mounted_with(vec![
        conversation("m1", Message::User, "first"),
        tool_use("m2"),
        conversation("m3", Message::Assistant, "result follows"),
        tool_call("m4"),
    ])
    .await;

    let result = tool
        .compress_range(&session_id, input(vec![spec("m2", "m2")]), Some("m4"))
        .await
        .unwrap();

    assert_eq!(result["code"], "invalid_range");
    assert!(result["error"].as_str().unwrap().contains("tool_use"));
    assert_eq!(fake.messages_snapshot().len(), 4);
}

/// UT for 修订冲突：读取到的修订始终过期时重试耗尽，返回 `write_failed`。
#[tokio::test]
async fn compress_retries_then_reports_write_failure() {
    let (_runtime, fake, session_id, tool, _session_plugin, _run_plugin) = mounted().await;
    fake.fail_commits_with_revision_conflict();

    let result = tool
        .compress_range(&session_id, input(vec![spec("msg-1", "msg-2")]), Some("m3"))
        .await
        .unwrap();

    assert_eq!(result["code"], "write_failed");
    assert_eq!(fake.messages_snapshot().len(), 3);
}

/// UT for 子 agent 判定：身份里声明了父代理就是子 agent，主代理不是。
#[test]
fn subagent_detection_uses_the_parent_agent() {
    use core_contracts::AgentIdentity;

    let child = AgentIdentity {
        agent_id: "child".into(),
        main_agent_id: "root".into(),
        main_session_id: "root".into(),
        session_id: "child".into(),
        parent_agent_id: Some("root".into()),
        parent_session_id: Some("root".into()),
        ..AgentIdentity::default()
    };
    assert!(is_subagent(Some(&child)));

    let root = AgentIdentity {
        agent_id: "root".into(),
        main_agent_id: "root".into(),
        main_session_id: "root".into(),
        session_id: "root".into(),
        ..AgentIdentity::default()
    };
    assert!(!is_subagent(Some(&root)));
    assert!(!is_subagent(None));
}
