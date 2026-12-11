//! 附件消息在消息接口上的显示：片段由消息上的片段类型和元数据按固定规则得到，不需要登记。
//!
//! 附件的元数据只存一份：有片段类型的附件在接口里表现为 user 消息加一条片段，元数据本身不出现在
//! 接口返回里；没有片段类型、或者元数据与片段类型对不上的附件不出现在接口里。
//! `is_mute` 为真的消息（例如运行时自己产生的任务通知）不让上层感知，接口不返回它。

use super::codeagent_session::mount_all_with_http;
use super::support;
use agent_plugin_http::Method;
use axum::{body::Body, extract::Request};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use context_management_contracts::context::context_attachments::attachment_subtype;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::MessageHeadExt;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::session::{
    AttachmentMessage, Message, MessageHead, MessageId, PartKind,
};
use cordis_plugin_sdk::Runtime;
use core_contracts::SessionId;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

/// 转录存储只接受 UUID 形状的会话 ID。
const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

/// 会话插件在 v1 与 v2 各注册 4 个端点。
const SESSION_ROUTES: usize = 4 * 2;

const MESSAGES: (Method, &str) = (Method::GET, "/api/v1/session/{session_id}/message");

/// 向消息端点发请求，返回状态码与 JSON 响应体。
async fn list_messages(
    routes: &support::http::RecordedRoutes,
    session_id: &SessionId,
) -> (u16, Value) {
    let router = routes
        .router(MESSAGES.0.clone(), MESSAGES.1)
        .expect("the session plugin registers the message endpoint");
    let request = Request::builder()
        .method(MESSAGES.0)
        .uri(format!("/api/v1/session/{session_id}/message"))
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "message endpoint returns JSON ({error}): {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value)
}

/// 挂载真实插件栈与记录路由的假 HTTP 服务，并建好一个会话。
async fn mount_with_session() -> (
    tempfile::TempDir,
    support::http::RecordedRoutes,
    Runtime,
    Arc<SessionService>,
    SessionId,
) {
    let dir = tempfile::tempdir().unwrap();
    let routes = support::http::RecordedRoutes::default();
    let (runtime, _fibers, _seen) = mount_all_with_http(
        dir.path(),
        support::test_config(dir.path()),
        Some(routes.clone()),
    )
    .await;
    assert!(
        support::http::wait_for_routes(&routes, SESSION_ROUTES).await,
        "session plugin did not register its endpoints"
    );
    let sessions = runtime
        .context()
        .service_snapshot::<SessionService>()
        .expect("the session plugin publishes its service");
    let session_id = SessionId::from(SESSION_ID);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            ..Default::default()
        })
        .await
        .expect("the session is created");
    (dir, routes, runtime, sessions, session_id)
}

/// 一条附件消息：`id` 同时作为消息 ID 与 `uuid`。
fn attachment(id: &str, content: Value, part_kind: Option<PartKind>) -> Message {
    Message::Attachment(AttachmentMessage {
        head: MessageHead {
            id: MessageId(id.into()),
            uuid: id.into(),
            ..MessageHead::new()
        },
        subtype: attachment_subtype::STEER.to_owned(),
        content,
        part_kind,
    })
}

/// 把一条消息追加进会话。
async fn append(sessions: &SessionService, session_id: &SessionId, message: Message) {
    sessions
        .api
        .append_message(session_id, message, None)
        .await
        .expect("the message is appended");
}

/// 文本附件在接口里是一条 user 消息加一条文本片段：标识字段由接口规则补齐，返回里没有别的字段。
#[tokio::test]
async fn a_text_attachment_is_listed_with_one_text_part() {
    let (_dir, routes, _runtime, sessions, session_id) = mount_with_session().await;
    append(
        &sessions,
        &session_id,
        attachment("steer-1", json!("先看这个"), Some(PartKind::Text)),
    )
    .await;

    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200_u16, "{body}");
    let data = body["data"].as_array().expect("data is an array");
    assert_eq!(data.len(), 1_usize, "{body}");
    assert_eq!(data[0]["info"]["id"], "steer-1", "{body}");
    assert_eq!(data[0]["info"]["sessionID"], SESSION_ID, "{body}");
    assert_eq!(data[0]["info"]["role"], "user", "{body}");
    assert_eq!(
        data[0]["parts"],
        json!([{
            "id": "steer-1-0",
            "sessionID": SESSION_ID,
            "messageID": "steer-1",
            "type": "text",
            "text": "先看这个",
        }]),
        "{body}"
    );
}

/// 片段类型是推理时，字符串内容是一条带起始时间的推理片段；没有起始时间它不是合法的线上片段。
#[tokio::test]
async fn a_reasoning_attachment_is_listed_with_a_start_time() {
    let (_dir, routes, _runtime, sessions, session_id) = mount_with_session().await;
    append(
        &sessions,
        &session_id,
        attachment("note-1", json!("想一想"), Some(PartKind::Reasoning)),
    )
    .await;

    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200_u16, "{body}");
    let data = body["data"].as_array().expect("data is an array");
    assert_eq!(data.len(), 1_usize, "{body}");
    let part = &data[0]["parts"][0];
    assert_eq!(part["type"], "reasoning", "{body}");
    assert_eq!(part["text"], "想一想", "{body}");
    assert!(part["time"]["start"].is_number(), "{body}");
}

/// 片段类型是对象类片段时，元数据的字段就是片段的字段。
#[tokio::test]
async fn an_object_attachment_carries_its_fields_into_the_part() {
    let (_dir, routes, _runtime, sessions, session_id) = mount_with_session().await;
    append(
        &sessions,
        &session_id,
        attachment(
            "file-1",
            json!({ "mime": "text/plain", "filename": "a.txt", "url": "file:///a.txt" }),
            Some(PartKind::File),
        ),
    )
    .await;

    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(
        body["data"][0]["parts"][0],
        json!({
            "id": "file-1-0",
            "sessionID": SESSION_ID,
            "messageID": "file-1",
            "type": "file",
            "mime": "text/plain",
            "filename": "a.txt",
            "url": "file:///a.txt",
        }),
        "{body}"
    );
}

/// 没有片段类型的附件、以及元数据与片段类型对不上的附件（字符串配文件片段、缺字段的文本片段、
/// 不合法的片段字段）都不出现在接口里。
#[tokio::test]
async fn attachments_without_a_usable_part_are_not_listed() {
    let (_dir, routes, _runtime, sessions, session_id) = mount_with_session().await;
    for (id, content, part_kind) in [
        ("hidden-1", json!("先看这个"), None),
        ("hidden-2", json!("a.txt"), Some(PartKind::File)),
        ("hidden-3", json!({"level": 2}), Some(PartKind::Text)),
        (
            "hidden-4",
            json!({ "text": "先看这个", "extra": true }),
            Some(PartKind::Text),
        ),
    ] {
        append(&sessions, &session_id, attachment(id, content, part_kind)).await;
    }

    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body["data"], json!([]), "{body}");
    assert!(
        !body.to_string().contains("先看这个"),
        "attachment content is not exposed: {body}"
    );
}

/// `is_mute` 为真的消息不让上层感知：消息接口不返回它，前后没有被静音的消息照常返回。
#[tokio::test]
async fn muted_messages_are_not_listed() {
    let (_dir, routes, _runtime, sessions, session_id) = mount_with_session().await;
    append(
        &sessions,
        &session_id,
        attachment("steer-1", json!("先看这个"), Some(PartKind::Text)),
    )
    .await;
    let mut muted = attachment(
        "steer-2",
        json!("[task.notification] done"),
        Some(PartKind::Text),
    );
    muted.head_mut().is_mute = true;
    append(&sessions, &session_id, muted).await;
    append(
        &sessions,
        &session_id,
        attachment("steer-3", json!("再看这个"), Some(PartKind::Text)),
    )
    .await;

    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200_u16, "{body}");
    let ids: Vec<&str> = body["data"]
        .as_array()
        .expect("data is an array")
        .iter()
        .map(|message| message["info"]["id"].as_str().expect("info.id"))
        .collect();
    assert_eq!(ids, ["steer-1", "steer-3"], "{body}");
    assert!(
        !body.to_string().contains("task.notification"),
        "静音消息的内容不出现在接口返回里：{body}"
    );
}

/// 元数据里的标识字段不生效：`id`、`sessionID`、`messageID`、`type` 以接口规则补齐的为准。
#[tokio::test]
async fn identity_fields_in_the_content_are_replaced() {
    let (_dir, routes, _runtime, sessions, session_id) = mount_with_session().await;
    append(
        &sessions,
        &session_id,
        attachment(
            "steer-1",
            json!({
                "id": "spoofed",
                "sessionID": "spoofed",
                "messageID": "spoofed",
                "type": "reasoning",
                "text": "先看这个",
            }),
            Some(PartKind::Text),
        ),
    )
    .await;

    let (status, body) = list_messages(&routes, &session_id).await;
    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body["data"][0]["parts"][0]["id"], "steer-1-0", "{body}");
    assert_eq!(
        body["data"][0]["parts"][0]["sessionID"], SESSION_ID,
        "{body}"
    );
    assert_eq!(body["data"][0]["parts"][0]["type"], "text", "{body}");
}
