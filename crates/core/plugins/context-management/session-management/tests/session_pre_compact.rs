//! `showPreCompactMessages` 设置对 compact 前消息可见性的作用：message HTTP 端点展示与转录恢复。
//!
//! 设置经真实配置模块登记与读取（`session_management` 拥有的字段，默认 `true`），转录走真实
//! jsonl 后端。渲染视图取「最后一个 CompactBoundary 之前的消息丢弃」，恢复视图取
//! `keep_pre_compact`。环境变量用例改动进程级开关，因此本文件的用例统一持 [`env_lock`] 串行。

#[path = "support/mod.rs"]
mod support;

use axum::{body::Body, extract::Request};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRange, MessageRole,
};
use core_contracts::SessionId;
use http_body_util::BodyExt;
use serde_json::Value;
use support::env_lock::env_lock;
use support::mount::{Stack, mount_stack, mount_stack_with_http};
use tower::ServiceExt;

/// 用户设置：关闭 compact 前消息展示。
const HIDE_PRE_COMPACT: &str = r#"{"showPreCompactMessages": false}"#;

/// 进程级 kill switch：为真值时禁用 preCompact 跳过。
const DISABLE_SKIP: &str = "CODEAGENT3_DISABLE_PRECOMPACT_SKIP";

fn conversation(id: &str, text: &str) -> Message {
    support::message(
        id,
        MessageRole::User,
        MessageKind::Conversation,
        vec![MessageBlock::Text(text.to_owned())],
    )
}

/// 压缩边界消息：会话层从消息写转录时它就是普通 system 消息，投影后仍是
/// [`MessageKind::CompactBoundary`]。
fn boundary() -> Message {
    support::message(
        "cb1",
        MessageRole::System,
        MessageKind::CompactBoundary,
        Vec::new(),
    )
}

async fn create_session(stack: &Stack) -> SessionId {
    stack
        .service::<SessionService>()
        .api
        .create_session(CreateSessionParams::default())
        .await
        .expect("the session should be created")
        .context
        .session_id
}

async fn append(stack: &Stack, session_id: &SessionId, message: Message) {
    stack
        .service::<SessionService>()
        .api
        .append_message(session_id, message, None)
        .await
        .expect("the message should be appended");
}

/// 消息端点返回的 `info.id` 序列。
fn ids(body: &Value) -> Vec<&str> {
    body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("messages response has no data array: {body}"))
        .iter()
        .filter_map(|message| message["info"]["id"].as_str())
        .collect()
}

/// 向 `/api/v1/session/{id}/message` 发请求并返回 JSON 响应体。
async fn messages(stack: &Stack, session_id: &SessionId) -> Value {
    let routes = stack.http.as_ref().expect("the stack has an http service");
    let router = routes
        .router(
            agent_plugin_http::Method::GET,
            "/api/v1/session/{session_id}/message",
        )
        .expect("the message endpoint should be registered");
    let request = Request::builder()
        .method("GET")
        .uri(format!("/api/v1/session/{session_id}/message"))
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 200, "unexpected status");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

/// 恢复后的消息视图元素标识。
async fn restored_ids(stack: &Stack, session_id: &SessionId) -> Vec<String> {
    let service = stack.service::<SessionService>();
    service
        .api
        .open_session(session_id, None, None)
        .await
        .expect("the session should be restored");
    service
        .api
        .get_session_messages(session_id, None)
        .expect("the restored session has a message view")
        .messages
        .iter()
        .map(|message| message.id.0.clone())
        .collect()
}

/// 在真实转录上做一次压缩并关闭会话：`replace_message` 把「压缩前两条」替换为
/// 「压缩边界 + 摘要」，落盘是一条 `op{compact}`（v2 的压缩写入序列固定是这个顺序）。
async fn seed_compacted_history(stack: &Stack, session_id: &SessionId) {
    let service = stack.service::<SessionService>();
    append(stack, session_id, conversation("m1", "first")).await;
    append(stack, session_id, conversation("m2", "second")).await;
    service
        .api
        .replace_message(
            session_id,
            MessageRange {
                start: MessageId("m1".into()),
                end: MessageId("m2".into()),
            },
            vec![boundary(), conversation("summary", "summary text")],
            None,
        )
        .await
        .expect("the compacted range should be replaced");
    service
        .api
        .close_session(session_id)
        .await
        .expect("the session should be closed");
}

#[tokio::test]
async fn messages_endpoint_shows_pre_compact_messages_by_default() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    // 空的用户设置：注册登记里的默认值（true）生效。
    let stack = mount_stack_with_http(dir.path(), Some("{}")).await;
    let session_id = create_session(&stack).await;
    seed_compacted_history(&stack, &session_id).await;

    // 端点首次读取会话会先从转录恢复：默认保留压缩前消息，压缩边界不作为消息渲染。
    let body = messages(&stack, &session_id).await;

    assert_eq!(ids(&body), ["m1", "m2", "summary"], "{body}");
}

#[tokio::test]
async fn messages_endpoint_hides_pre_compact_messages_when_the_setting_is_false() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let stack = mount_stack_with_http(dir.path(), Some(HIDE_PRE_COMPACT)).await;
    let session_id = create_session(&stack).await;
    seed_compacted_history(&stack, &session_id).await;

    let body = messages(&stack, &session_id).await;

    assert_eq!(ids(&body), ["summary"], "{body}");
}

#[tokio::test]
async fn restored_history_keeps_pre_compact_messages_by_default() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let stack = mount_stack(dir.path(), Some("{}"), None).await;
    let session_id = create_session(&stack).await;
    seed_compacted_history(&stack, &session_id).await;

    assert_eq!(
        restored_ids(&stack, &session_id).await,
        ["m1", "m2", "cb1", "summary"]
    );
}

#[tokio::test]
async fn restored_history_drops_pre_compact_messages_when_the_setting_is_false() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let stack = mount_stack(dir.path(), Some(HIDE_PRE_COMPACT), None).await;
    let session_id = create_session(&stack).await;
    seed_compacted_history(&stack, &session_id).await;

    // 压缩边界本身作为视图起点保留（HTTP 投影不渲染 system 消息），压缩前的两条不在视图里。
    assert_eq!(restored_ids(&stack, &session_id).await, ["cb1", "summary"]);
}

#[tokio::test]
async fn a_compacted_session_still_reports_its_recorded_directory() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let stack = mount_stack(dir.path(), Some("{}"), None).await;
    let session_id = create_session(&stack).await;
    let cwd = stack
        .service::<SessionService>()
        .api
        .get_cwd(&session_id)
        .expect("the session records its working directory");
    seed_compacted_history(&stack, &session_id).await;

    // 会话身份（目录、父会话、版本）来自 init 条目，与「展示是否包含压缩前消息」无关：
    // 压缩边界切断链之后，读 init 仍必须回溯到压缩前。
    let restored = stack
        .service::<SessionService>()
        .api
        .get_session(&session_id)
        .await
        .expect("the reclaimed session is still listed");

    assert_eq!(restored.info.directory, cwd);
}

#[tokio::test]
async fn the_env_kill_switch_overrides_the_setting() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let stack = mount_stack_with_http(dir.path(), Some(HIDE_PRE_COMPACT)).await;
    let session_id = create_session(&stack).await;
    seed_compacted_history(&stack, &session_id).await;

    // SAFETY: 本文件的用例全部持有环境锁，串行改动进程级开关。
    unsafe { std::env::set_var(DISABLE_SKIP, "1") };
    let body = messages(&stack, &session_id).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var(DISABLE_SKIP) };

    assert_eq!(ids(&body), ["m1", "m2", "summary"], "{body}");
}

#[tokio::test]
async fn the_env_kill_switch_keeps_pre_compact_history_on_restore() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let stack = mount_stack(dir.path(), Some(HIDE_PRE_COMPACT), None).await;
    let session_id = create_session(&stack).await;
    seed_compacted_history(&stack, &session_id).await;

    // SAFETY: 本文件的用例全部持有环境锁，串行改动进程级开关。
    unsafe { std::env::set_var(DISABLE_SKIP, "1") };
    let restored = restored_ids(&stack, &session_id).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var(DISABLE_SKIP) };

    assert_eq!(restored, ["m1", "m2", "cb1", "summary"]);
}
