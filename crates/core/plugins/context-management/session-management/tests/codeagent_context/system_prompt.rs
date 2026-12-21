//! 会话级系统提示词替换链：`set_system_prompt` / `append_system_prompt` 对请求组装的影响。
//!
//! 替换链在 `context-prompt` 组装出基线之后求值：替换整体取代基线，追加段接在末尾，两项互相独立。
//! 输入随实例配置带来的参数由 `agent.loop_start` 订阅者写进替换链，见文末用例。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{AgentContext, SubmissionId};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentLoopStart, AgentLoopStartEvent,
};
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use context_management_contracts::context::ContextContext;
use context_management_contracts::context::system_prompt_request::SYSTEM_PROMPT_REQUEST_KEY;
use cordis_plugin_sdk::{DispatchMode, EventRouting, sdk::PropertyContextExt};

/// 主用例的会话标识。
const SESSION: &str = "s";

/// 挂载默认替身并取到会话 [`SESSION`] 的上下文句柄；同时登记第二个会话用于隔离断言。
async fn mounted_handle() -> (
    Runtime,
    Context,
    Arc<ContextService>,
    Arc<support::FakeSession>,
    ContextContext,
) {
    let fake = Arc::new(support::FakeSession::new());
    fake.set_messages(vec![msg("m1", Message::User)]);
    let (runtime, root, context) = mounted(Arc::clone(&fake)).await;
    let handle = context
        .api
        .create_session_context(&SessionId::from(SESSION))
        .await
        .unwrap();
    (runtime, root, context, fake, handle)
}

/// 取出会话当前的系统提示段文本。
async fn prompt_of(handle: &ContextContext, session: &str) -> Vec<String> {
    let request = handle
        .get_request_context(
            &SessionId::from(session),
            None,
            model(),
            query_source(),
            None,
        )
        .await
        .unwrap();
    request
        .system
        .iter()
        .map(|block| block.text.clone())
        .collect()
}

#[tokio::test]
async fn set_system_prompt_replaces_the_assembled_baseline() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    // 基线只有 FakePrompt 的 `SYS`：替换后整段被取代，不保留原有分段。
    assert_eq!(prompt_of(&handle, SESSION).await, ["CUSTOM"]);
}

#[tokio::test]
async fn append_system_prompt_keeps_the_baseline() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .append_system_prompt(&session, Some("APPEND".into()))
        .await
        .unwrap();

    // 只追加不替换：基线原样保留，追加段作为最后一段。
    assert_eq!(prompt_of(&handle, SESSION).await, ["SYS", "APPEND"]);
}

#[tokio::test]
async fn replace_and_append_compose_replace_first_then_append() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .append_system_prompt(&session, Some("APPEND".into()))
        .await
        .unwrap();
    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    // 注册顺序不影响求值顺序：始终先替换、后追加。
    assert_eq!(prompt_of(&handle, SESSION).await, ["CUSTOM", "APPEND"]);
}

#[tokio::test]
async fn blank_text_clears_the_registered_entry() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();
    // 空白文本与 `None` 同义：都表示清除该项，回到默认组装。
    handle
        .set_system_prompt(&session, Some("   ".into()))
        .await
        .unwrap();

    assert_eq!(prompt_of(&handle, SESSION).await, ["SYS"]);
}

#[tokio::test]
async fn clearing_one_entry_keeps_the_other() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);

    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();
    handle
        .append_system_prompt(&session, Some("APPEND".into()))
        .await
        .unwrap();
    // 只清追加：替换必须保留，两项互相独立。
    handle.append_system_prompt(&session, None).await.unwrap();

    assert_eq!(prompt_of(&handle, SESSION).await, ["CUSTOM"]);
}

#[tokio::test]
async fn overrides_are_scoped_to_their_session() {
    let (_runtime, _root, context, fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);
    let second = SessionId::from("s2");
    fake.register(&second);
    context.api.create_session_context(&second).await.unwrap();

    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    // 另一个会话不受影响：替换链按会话登记。
    assert_eq!(prompt_of(&handle, SESSION).await, ["CUSTOM"]);
    assert_eq!(prompt_of(&handle, "s2").await, ["SYS"]);
}

#[tokio::test]
async fn deleting_the_context_clears_the_override() {
    let (_runtime, _root, context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);
    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    context.api.delete_session_context(&session).await.unwrap();
    let restored = context.api.create_session_context(&session).await.unwrap();

    // 替换链属于会话上下文：释放后重新登记不应沿用旧提示词。
    assert_eq!(prompt_of(&restored, SESSION).await, ["SYS"]);
}

#[tokio::test]
async fn closing_the_session_clears_the_override() {
    let (_runtime, root, context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);
    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    root.emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
        &session,
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
    wait_unregistered(&context, &session).await;
    let restored = context.api.create_session_context(&session).await.unwrap();

    assert_eq!(prompt_of(&restored, SESSION).await, ["SYS"]);
}

#[tokio::test]
async fn deleting_an_unopened_session_clears_the_override() {
    let (_runtime, root, context, _fake, handle) = mounted_handle().await;
    let session = SessionId::from(SESSION);
    handle
        .set_system_prompt(&session, Some("CUSTOM".into()))
        .await
        .unwrap();

    // 未打开的会话删除只发布 deleted 事件，没有 closed。
    root.emit::<SessionDeletedEvent>(envelope_for::<SessionDeletedEvent, _>(
        &session,
        SessionDeletedPayload {
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
    wait_unregistered(&context, &session).await;
    let restored = context.api.create_session_context(&session).await.unwrap();

    assert_eq!(prompt_of(&restored, SESSION).await, ["SYS"]);
}

#[tokio::test]
async fn writing_an_override_on_an_unregistered_session_reports_session_not_found() {
    let (_runtime, _root, _context, _fake, handle) = mounted_handle().await;
    let ghost = SessionId::from("ghost");

    assert!(matches!(
        handle
            .set_system_prompt(&ghost, Some("CUSTOM".into()))
            .await,
        Err(ViewError::SessionNotFound)
    ));
    assert!(matches!(
        handle
            .append_system_prompt(&ghost, Some("APPEND".into()))
            .await,
        Err(ViewError::SessionNotFound)
    ));
}

/// 像运行时一样，为会话发布一次 `agent.loop_start`，实例配置里带上给定的扩展字段。
async fn loop_starts(root: &Context, session: &str, extras: Option<serde_json::Value>) {
    let agent_context = AgentContext {
        extras: extras.map(|value| serde_json::from_value(value).unwrap()),
        ..AgentContext::default()
    };
    let start = AgentLoopStart {
        session_id: SessionId::from(session),
        submission_id: SubmissionId::from("submission-1"),
        agent_context,
    };
    root.with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<AgentLoopStartEvent>(
            DispatchMode::Parallel,
            support::agent_runtime_events::loop_start_event(start),
        )
        .unwrap()
        .collect()
        .await
        .unwrap();
}

/// 实例配置里的一次系统提示词请求：没给的项不出现在对象里。
fn request(system: Option<&str>, append: Option<&str>) -> serde_json::Value {
    let mut fields = serde_json::Map::new();
    if let Some(system) = system {
        fields.insert("system".into(), system.into());
    }
    if let Some(append) = append {
        fields.insert("append".into(), append.into());
    }
    serde_json::json!({ SYSTEM_PROMPT_REQUEST_KEY: fields })
}

#[tokio::test]
async fn loop_start_writes_the_request_carried_by_the_instance() {
    let (_runtime, root, _context, _fake, handle) = mounted_handle().await;

    loop_starts(
        &root,
        SESSION,
        Some(request(Some("CUSTOM"), Some("APPEND"))),
    )
    .await;

    // 替换取代基线，追加段接在末尾：与直接调用两个接口的结果一致。
    assert_eq!(prompt_of(&handle, SESSION).await, ["CUSTOM", "APPEND"]);
}

#[tokio::test]
async fn loop_start_writes_only_the_entries_that_were_given() {
    let (_runtime, root, _context, _fake, handle) = mounted_handle().await;

    loop_starts(&root, SESSION, Some(request(None, Some("APPEND")))).await;

    // 只追加：基线原样保留，替换链的替换项不被触碰。
    assert_eq!(prompt_of(&handle, SESSION).await, ["SYS", "APPEND"]);
}

#[tokio::test]
async fn loop_start_without_a_usable_request_leaves_the_prompt_untouched() {
    let (_runtime, root, _context, _fake, handle) = mounted_handle().await;

    loop_starts(&root, SESSION, None).await;
    loop_starts(
        &root,
        SESSION,
        Some(serde_json::json!({ SYSTEM_PROMPT_REQUEST_KEY: "not-a-request" })),
    )
    .await;

    // 没带参数、或参数格式不符：都不触碰替换链。
    assert_eq!(prompt_of(&handle, SESSION).await, ["SYS"]);
}

#[tokio::test]
async fn loop_start_for_an_unregistered_session_does_not_touch_other_sessions() {
    let (_runtime, root, _context, _fake, handle) = mounted_handle().await;

    loop_starts(&root, "ghost", Some(request(Some("CUSTOM"), None))).await;

    // 按会话归因：未登记会话上的写入失败只留痕，不影响别的会话，分发照常完成。
    assert_eq!(prompt_of(&handle, SESSION).await, ["SYS"]);
}
