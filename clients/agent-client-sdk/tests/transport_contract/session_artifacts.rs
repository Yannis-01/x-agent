//! 托管产物目录只交换会话内的摘要和有界分页游标。

use super::*;
use agent_client_sdk::SessionArtifactEntry;
use axum::{
    extract::{OriginalUri, Path},
    http::{HeaderMap, StatusCode, header},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn id(value: u32) -> String {
    format!("{value:064x}")
}

fn entry(value: u32) -> Value {
    json!({"artifact_id": id(value), "content_digest": "c".repeat(64)})
}

#[tokio::test]
async fn follows_full_artifact_page_without_letting_session_change_request_path() {
    let (address, task) = listen(Router::new().route(
        "/api/v1/sessions/{id}/artifacts",
        get(|Path(session): Path<String>, OriginalUri(uri): OriginalUri, headers: HeaderMap| async move {
            assert_eq!(session, "s/../x?y=%2F#名");
            assert_eq!(uri.path(), "/api/v1/sessions/s%2F..%2Fx%3Fy%3D%252F%23%E5%90%8D/artifacts");
            assert_eq!(headers["authorization"], "Bearer artifact-token");
            Json(match uri.query() {
                None => json!({"artifacts":(1..=50).map(entry).collect::<Vec<_>>(), "next_after":id(50)}),
                Some(query) => {
                    assert_eq!(query, format!("after={}", id(50)));
                    json!({"artifacts":[entry(51)], "next_after":null})
                }
            })
        }),
    )).await;
    let session = SessionId::from("s/../x?y=%2F#名");
    let client = Client::connect(address, Some("artifact-token"))
        .await
        .unwrap();
    let page = client.list_session_artifacts(&session, None).await.unwrap();
    assert_eq!(page.artifacts.len(), 50);
    assert_eq!(page.artifacts[0].content_digest, "c".repeat(64));
    assert_eq!(page.next_after, Some(id(50)));
    let tail = client
        .list_session_artifacts(&session, page.next_after.as_deref())
        .await
        .unwrap();
    assert_eq!(tail.artifacts[0].artifact_id, id(51));
    assert!(tail.next_after.is_none());
    task.abort();
}

#[tokio::test]
async fn ignores_additive_artifact_fields_without_using_or_returning_paths() {
    const CONTENT: &str = "托管产物\n";
    let digest = format!("{:x}", Sha256::digest(CONTENT.as_bytes()));
    let known_fields =
        json!({"artifacts":[{"artifact_id":id(42),"content_digest":digest}],"next_after":null});
    let mut extended = known_fields.clone();
    extended["page_info"] = json!({"path":"/api/v1/sessions/foreign/artifacts"});
    extended["artifacts"][0]["summary"] = json!("新版本扩展");
    extended["artifacts"][0]["path"] = json!("/api/v1/sessions/foreign/artifacts/../outside");
    let app = Router::new()
        .route(
            "/api/v1/sessions/owned/artifacts",
            get(move || {
                let extended = extended.clone();
                async move { Json(extended) }
            }),
        )
        .route(
            "/api/v1/sessions/{session}/artifacts/{artifact}",
            get(
                |Path((session, artifact)): Path<(String, String)>, headers: HeaderMap| async move {
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer artifact-token");
                    assert_eq!(session, "owned");
                    assert_eq!(artifact, id(42));
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                        .header(
                            header::CONTENT_DISPOSITION,
                            format!("attachment; filename=\"{artifact}.txt\""),
                        )
                        .body(Body::from(CONTENT))
                        .unwrap()
                },
            ),
        );
    let (address, task) = listen(app).await;
    let client = Client::connect(address, Some("artifact-token"))
        .await
        .unwrap();
    let session = SessionId::from("owned");
    let page = client.list_session_artifacts(&session, None).await.unwrap();
    assert_eq!(serde_json::to_value(&page).unwrap(), known_fields);
    assert_eq!(
        client
            .read_session_artifact(&session, &page.artifacts[0])
            .await
            .unwrap(),
        CONTENT
    );
    task.abort();
}

#[tokio::test]
async fn rejects_invalid_or_incomplete_artifact_pages() {
    let (address, task) = listen(Router::new().route(
        "/api/v1/sessions/{id}/artifacts",
        get(|Path(session): Path<String>| async move {
            Json(match session.as_str() {
                "duplicate" => json!({"artifacts":[entry(2), entry(2)], "next_after":null}),
                "reordered" => json!({"artifacts":[entry(3), entry(2)], "next_after":null}),
                "uppercase" => json!({"artifacts":[{"artifact_id":"F".repeat(64),"content_digest":id(1)}],"next_after":null}),
                "digest" => json!({"artifacts":[{"artifact_id":id(1),"content_digest":"../../outside"}],"next_after":null}),
                "oversized" => json!({"artifacts":(1..=51).map(entry).collect::<Vec<_>>(),"next_after":null}),
                "short" => json!({"artifacts":[entry(1)],"next_after":id(1)}),
                "stale" => json!({"artifacts":[entry(1)],"next_after":null}),
                "wrong-tail" => json!({"artifacts":(1..=50).map(entry).collect::<Vec<_>>(),"next_after":id(51)}),
                "missing-page" => json!({"next_after":null}),
                "missing-id" => json!({"artifacts":[{"content_digest":id(2),"path":"../outside"}],"next_after":null}),
                "missing-digest" => json!({"artifacts":[{"artifact_id":id(1)}],"next_after":null}),
                "missing-tail" => json!({"artifacts":[]}),
                _ => json!({"artifacts":[],"next_after":null}),
            })
        }),
    )).await;
    let client = Client::connect(address, None).await.unwrap();
    let boundary = id(1);
    for invalid in [
        "duplicate",
        "reordered",
        "uppercase",
        "digest",
        "oversized",
        "short",
        "stale",
        "wrong-tail",
    ] {
        assert!(
            matches!(
                client
                    .list_session_artifacts(
                        &SessionId::from(invalid),
                        (invalid == "stale").then_some(boundary.as_str()),
                    )
                    .await,
                Err(ClientError::Protocol(_))
            ),
            "{invalid}"
        );
    }
    for invalid in [
        "missing-page",
        "missing-id",
        "missing-digest",
        "missing-tail",
    ] {
        assert!(
            matches!(
                client
                    .list_session_artifacts(&SessionId::from(invalid), None)
                    .await,
                Err(ClientError::Decode(_))
            ),
            "{invalid}"
        );
    }
    assert!(
        client
            .list_session_artifacts(&SessionId::from("empty"), None)
            .await
            .unwrap()
            .artifacts
            .is_empty()
    );
    task.abort();
}

#[tokio::test]
async fn rejects_artifact_cursor_injection_before_sending_a_request() {
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    let (address, task) = listen(Router::new().route(
        "/api/v1/sessions/{id}/artifacts",
        get(move || {
            counter.fetch_add(1, Ordering::Relaxed);
            async { Json(json!({"artifacts":[],"next_after":null})) }
        }),
    ))
    .await;
    let client = Client::connect(address, None).await.unwrap();
    for cursor in ["", "../outside", "abc&after=repeat", "%2f", &"A".repeat(64)] {
        assert!(matches!(
            client
                .list_session_artifacts(&SessionId::from("session"), Some(cursor))
                .await,
            Err(ClientError::Protocol(_))
        ));
    }
    for session in [".", "..", "s\nheader"] {
        assert!(matches!(
            client
                .list_session_artifacts(&SessionId::from(session), None)
                .await,
            Err(ClientError::Protocol(_))
        ));
    }
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    task.abort();
}

#[tokio::test]
async fn reads_only_bounded_verified_utf8_from_the_authorized_artifact_endpoint() {
    const CONTENT: &str = "\u{feff}构建结果\n";
    const LIMIT: usize = 16 * 1024;
    let (address, task) = listen(Router::new().route(
        "/api/v1/sessions/{id}/artifacts/{artifact}",
        get(
            |Path((session, artifact)): Path<(String, String)>,
             OriginalUri(uri): OriginalUri,
             headers: HeaderMap| async move {
                assert_eq!(headers[header::ACCEPT], "text/plain");
                assert_eq!(headers[header::AUTHORIZATION], "Bearer artifact-token");
                assert_eq!(artifact, id(42));
                if session == "s/?名" {
                    assert_eq!(
                        uri.path(),
                        format!("/api/v1/sessions/s%2F%3F%E5%90%8D/artifacts/{artifact}")
                    );
                }
                let mut response = Response::builder()
                    .header(
                        header::CONTENT_TYPE,
                        if session == "media" {
                            "text/html"
                        } else {
                            "text/plain; charset=utf-8"
                        },
                    )
                    .header(
                        header::CONTENT_DISPOSITION,
                        if session == "filename" {
                            "attachment; filename=other.txt".into()
                        } else {
                            format!("attachment; filename=\"{artifact}.txt\"")
                        },
                    );
                let body = match session.as_str() {
                    "oversize" => Body::from_stream(stream::iter([
                        Ok::<_, Infallible>(Bytes::from(vec![b'a'; LIMIT])),
                        Ok(Bytes::from_static(b"b")),
                    ])),
                    "limit" => Body::from(vec![b'a'; LIMIT]),
                    "invalid-utf8" => Body::from(vec![0xff]),
                    "empty" => Body::empty(),
                    "partial" => {
                        response = response.status(StatusCode::PARTIAL_CONTENT);
                        Body::from(CONTENT)
                    }
                    "unauthorized" => {
                        return Response::builder()
                            .status(StatusCode::UNAUTHORIZED)
                            .body(Body::empty())
                            .unwrap();
                    }
                    _ => Body::from(CONTENT),
                };
                response.body(body).unwrap()
            },
        ),
    ))
    .await;
    let client = Client::connect(address, Some("artifact-token"))
        .await
        .unwrap();
    let entry_for = |body: &[u8]| SessionArtifactEntry {
        artifact_id: id(42),
        content_digest: format!("{:x}", Sha256::digest(body)),
    };
    for (session, body) in [
        ("s/?名", CONTENT.as_bytes()),
        ("empty", b""),
        ("limit", &vec![b'a'; LIMIT]),
    ] {
        let actual = client
            .read_session_artifact(&SessionId::from(session), &entry_for(body))
            .await
            .unwrap();
        assert_eq!(actual.as_bytes(), body);
    }
    for (session, digest_body) in [
        ("media", CONTENT.as_bytes()),
        ("filename", CONTENT.as_bytes()),
        ("invalid-utf8", &[0xff]),
        ("digest", b"unrelated"),
    ] {
        assert!(
            matches!(
                client
                    .read_session_artifact(&SessionId::from(session), &entry_for(digest_body))
                    .await,
                Err(ClientError::Protocol(_))
            ),
            "{session}"
        );
    }
    let entry = entry_for(CONTENT.as_bytes());
    for (session, status) in [("partial", 206), ("unauthorized", 401)] {
        assert!(
            matches!(client.read_session_artifact(&SessionId::from(session), &entry).await, Err(ClientError::HttpStatus(actual)) if actual == status)
        );
    }
    assert!(matches!(
        client
            .read_session_artifact(&SessionId::from("oversize"), &entry)
            .await,
        Err(ClientError::ResponseTooLarge)
    ));
    for invalid in [
        SessionArtifactEntry {
            artifact_id: "../outside".into(),
            ..entry.clone()
        },
        SessionArtifactEntry {
            content_digest: "invalid".into(),
            ..entry.clone()
        },
    ] {
        assert!(matches!(
            client
                .read_session_artifact(&SessionId::from("session"), &invalid)
                .await,
            Err(ClientError::Protocol(_))
        ));
    }
    assert!(matches!(
        client
            .read_session_artifact(&SessionId::from(".."), &entry)
            .await,
        Err(ClientError::Protocol(_))
    ));
    task.abort();
}
