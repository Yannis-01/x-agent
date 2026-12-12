//! `showPreCompactMessages` 设置的作用范围：只管 `/message` 的**展示**消息列表。
//!
//! 展示列表与模型视图是两份数据：会话恢复（以及 `get_session_messages`、模型上下文组装）
//! 永远按压缩后的正常消息列表演算；设置打开时 `/message` 另外从转录按「压缩不执行消息替换」
//! 读一遍，压缩前的消息因此也出现在展示里。设置经真实配置模块登记与读取（本插件拥有的字段，
//! 默认 `true`），转录走真实 jsonl 后端。环境变量用例改动进程级开关，因此本文件的用例统一持
//! [`env_lock`] 串行。

#[path = "support/mod.rs"]
mod support;

use axum::{body::Body, extract::Request};
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::session::{Message, MessageBlock, MessageId, MessageRange};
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
        Message::User,
        vec![MessageBlock::Text {
            text: text.to_owned(),
        }],
    )
}

/// 压缩边界消息：会话层从消息写转录时它就是普通 system 消息，投影后仍是
/// `Message::CompactBoundary`。
fn boundary(id: &str) -> Message {
    support::compact_boundary(id)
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

/// 用 `messages` 替换闭区间内的当前消息。
async fn replace(
    stack: &Stack,
    session_id: &SessionId,
    range: (&str, &str),
    messages: Vec<Message>,
) {
    stack
        .service::<SessionService>()
        .api
        .replace_message(
            session_id,
            MessageRange {
                start: MessageId(range.0.into()),
                end: MessageId(range.1.into()),
            },
            messages,
            None,
        )
        .await
        .expect("the compacted range should be replaced");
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

/// 恢复后的消息视图元素标识（模型视图）。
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
        .map(|message| message.head().id.0.clone())
        .collect()
}

/// 关闭会话：之后的读取都从转录恢复。
async fn close(stack: &Stack, session_id: &SessionId) {
    stack
        .service::<SessionService>()
        .api
        .close_session(session_id, None)
        .await
        .expect("the session should be closed");
}

/// 在真实转录上做一次压缩：`replace_message` 把「压缩前两条」替换为「压缩边界 + 摘要」，
/// 落盘是一条 `op{compact}`。
async fn seed_compacted_history(stack: &Stack, session_id: &SessionId) {
    append(stack, session_id, conversation("m1", "first")).await;
    append(stack, session_id, conversation("m2", "second")).await;
    replace(
        stack,
        session_id,
        ("m1", "m2"),
        vec![boundary("cb1"), conversation("summary1", "summary text")],
    )
    .await;
}

/// 连着压缩两次：第二次压缩把上一次的边界、摘要与之后的消息一起换掉。
async fn seed_twice_compacted_history(stack: &Stack, session_id: &SessionId) {
    seed_compacted_history(stack, session_id).await;
    append(stack, session_id, conversation("m3", "third")).await;
    replace(
        stack,
        session_id,
        ("cb1", "m3"),
        vec![boundary("cb2"), conversation("summary2", "summary text")],
    )
    .await;
}

#[tokio::test]
async fn messages_endpoint_shows_pre_compact_messages_by_default() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    // 空的用户设置：注册登记里的默认值（true）生效。
    let stack = mount_stack_with_http(dir.path(), Some("{}")).await;
    let session_id = create_session(&stack).await;
    seed_compacted_history(&stack, &session_id).await;

    // 展示读取按「压缩不执行消息替换」读转录：压缩前的两条还在，压缩边界不作为消息渲染。
    let body = messages(&stack, &session_id).await;

    assert_eq!(ids(&body), ["m1", "m2", "summary1"], "{body}");
}

#[tokio::test]
async fn messages_endpoint_hides_pre_compact_messages_when_the_setting_is_false() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let stack = mount_stack_with_http(dir.path(), Some(HIDE_PRE_COMPACT)).await;
    let session_id = create_session(&stack).await;
    seed_compacted_history(&stack, &session_id).await;

    // 关闭时展示直接用模型视图，也就是压缩后的消息列表。
    let body = messages(&stack, &session_id).await;

    assert_eq!(ids(&body), ["summary1"], "{body}");
}

#[tokio::test]
async fn messages_endpoint_shows_every_compaction_after_two_compactions() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let stack = mount_stack_with_http(dir.path(), Some("{}")).await;
    let session_id = create_session(&stack).await;
    seed_twice_compacted_history(&stack, &session_id).await;

    // 每一次压缩都不执行替换：两次压缩前的消息与两个摘要按发生顺序排列，不会只剩下
    // 「最后一次压缩与上一次压缩之间」的那一段。
    let body = messages(&stack, &session_id).await;

    assert_eq!(
        ids(&body),
        ["m1", "m2", "summary1", "m3", "summary2"],
        "{body}"
    );
}

#[tokio::test]
async fn the_model_view_stays_compacted_whatever_the_setting_says() {
    let _case = env_lock();
    for setting in ["{}", HIDE_PRE_COMPACT] {
        let dir = tempfile::tempdir().unwrap();
        let stack = mount_stack(dir.path(), Some(setting), None).await;
        let session_id = create_session(&stack).await;
        seed_twice_compacted_history(&stack, &session_id).await;
        close(&stack, &session_id).await;

        // 模型视图与展示设置无关：恢复出的列表就是最后一次压缩后的消息列表。
        assert_eq!(
            restored_ids(&stack, &session_id).await,
            ["cb2", "summary2"],
            "setting = {setting}"
        );
    }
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
    close(&stack, &session_id).await;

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
async fn the_env_kill_switch_forces_the_display_to_keep_pre_compact_messages() {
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

    assert_eq!(ids(&body), ["m1", "m2", "summary1"], "{body}");
}

#[tokio::test]
async fn an_uncompacted_session_shows_exactly_its_messages() {
    let _case = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let stack = mount_stack_with_http(dir.path(), Some("{}")).await;
    let session_id = create_session(&stack).await;
    append(&stack, &session_id, conversation("m1", "first")).await;
    append(&stack, &session_id, conversation("m2", "second")).await;

    // 没有压缩边界时展示与模型视图相同，不需要额外的转录读。
    let body = messages(&stack, &session_id).await;

    assert_eq!(ids(&body), ["m1", "m2"], "{body}");
}
