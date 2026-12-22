//! 消息端点带参查询（limit / before / after / around / role）在流式快路径上的分页语义回归：
//! 结果必须与缺省全量响应按同一规则裁剪完全一致，包括重复消息 ID 合并、附件不改变归属与游标。

#[path = "support/mod.rs"]
mod support;

use std::fs;

use agent_plugin_http::Method;
use axum::body::Body;
use axum::extract::Request;
use context_management_contracts::SessionId;
use context_management_contracts::session::MessageBlock;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use support::http::{RecordedRoutes, wait_for_routes};
use support::real_process::{append, boot, create_session};
use tower::ServiceExt;

const SESSION_ID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
const SESSION_ROUTES: usize = 8;
const MESSAGE_ROUTE: (Method, &str) = (Method::GET, "/api/v1/session/{sessionID}/message");

async fn message_call(routes: &RecordedRoutes, query: &str) -> (u16, Value) {
    let router = routes
        .router(MESSAGE_ROUTE.0.clone(), MESSAGE_ROUTE.1)
        .expect("the session plugin registers the message endpoint");
    let uri = if query.is_empty() {
        format!("/api/v1/session/{SESSION_ID}/message")
    } else {
        format!("/api/v1/session/{SESSION_ID}/message?{query}")
    };
    let request = Request::builder()
        .method(MESSAGE_ROUTE.0)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "the message endpoint returns JSON ({error}): {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value)
}

fn ids(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| entry["info"]["id"].as_str().unwrap_or("").to_owned())
        .collect()
}

#[tokio::test]
async fn message_queries_paginate_and_filter_the_same_streamed_list() {
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let routes = RecordedRoutes::default();
    let process = boot(home.path(), Some(routes.clone())).await;
    assert!(wait_for_routes(&routes, SESSION_ROUTES).await);
    create_session(&process, &session_id, &workspace).await;

    for (id, text) in [("u1", "first"), ("u2", "second"), ("u3", "third")] {
        append(&process, &session_id, support::user_message(id, text)).await;
    }
    append(
        &process,
        &session_id,
        support::message(
            "a1",
            context_management_contracts::session::Message::Assistant,
            vec![MessageBlock::Text {
                text: "thinking part".into(),
            }],
        ),
    )
    .await;
    append(
        &process,
        &session_id,
        support::message(
            "a1",
            context_management_contracts::session::Message::Assistant,
            vec![MessageBlock::Text {
                text: "final part".into(),
            }],
        ),
    )
    .await;
    append(
        &process,
        &session_id,
        support::text_attachment("note", "attachment keeps parent"),
    )
    .await;
    append(&process, &session_id, support::user_message("u4", "fourth")).await;

    let (status, full) = message_call(&routes, "").await;
    assert_eq!(status, 200, "{full}");
    let all = full["data"].as_array().unwrap();
    assert_eq!(ids(all), ["u1", "u2", "u3", "a1", "attachment-note", "u4"]);
    assert_eq!(full["cursor"], json!({"previous": null, "next": null}));
    assert_eq!(
        all.iter()
            .find(|entry| entry["info"]["id"] == "a1")
            .unwrap()["parts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    for (query, expected_ids, previous, next) in [
        (
            "limit=2",
            vec!["attachment-note", "u4"],
            Some("attachment-note"),
            None,
        ),
        ("limit=0", vec![], None, None),
        (
            "before=a1&limit=2",
            vec!["u2", "u3"],
            Some("u2"),
            Some("u3"),
        ),
        ("before=u1&limit=2", vec![], None, None),
        ("after=u2&limit=2", vec!["u3", "a1"], Some("u3"), Some("a1")),
        ("after=u4&limit=2", vec![], None, None),
        (
            "around=a1&limit=3",
            vec!["u3", "a1", "attachment-note"],
            Some("u3"),
            Some("attachment-note"),
        ),
        (
            "around=u4&limit=2",
            vec!["attachment-note", "u4"],
            Some("attachment-note"),
            None,
        ),
        (
            "role=user",
            vec!["u1", "u2", "u3", "attachment-note", "u4"],
            None,
            None,
        ),
        (
            "role=user&limit=2",
            vec!["attachment-note", "u4"],
            Some("attachment-note"),
            None,
        ),
        (
            "role=user&before=u4&limit=2",
            vec!["u3", "attachment-note"],
            Some("u3"),
            Some("attachment-note"),
        ),
        (
            "role=all&skipGlobalScan=false&expandSubagent=false",
            vec!["u1", "u2", "u3", "a1", "attachment-note", "u4"],
            None,
            None,
        ),
    ] {
        let (status, body) = message_call(&routes, query).await;
        assert_eq!(status, 200, "{query}: {body}");
        assert_eq!(
            ids(body["data"].as_array().unwrap()),
            expected_ids,
            "{query}"
        );
        assert_eq!(
            body["cursor"],
            json!({"previous": previous, "next": next}),
            "{query}"
        );
    }

    let (status, body) = message_call(&routes, "before=missing").await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = message_call(&routes, "role=unknown").await;
    assert_eq!(status, 400, "{body}");
    process.shutdown().await;
}
