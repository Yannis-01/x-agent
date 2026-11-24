//! 导出回执绑定原会话与版本，ZIP 只从固定回环路由取得。

use super::*;
use axum::{
    extract::Path,
    http::{StatusCode, header},
};

#[tokio::test]
async fn export_validates_the_scope_and_rejects_foreign_urls_or_downloads() {
    let token = "ab".repeat(32);
    let archive = b"PK\x03\x04isolated-zip-fixture";
    let app = Router::new()
        .route("/api/v1/sessions/{session}/export", post({
            let token = token.clone();
            move |Path(session): Path<String>, Json(command): Json<serde_json::Value>| {
                let token = token.clone();
                async move {
                    assert_eq!(command["request_id"], "export-request");
                    assert_eq!(command["idempotency_key"], "export-key");
                    assert_eq!(command["state_version"], 4);
                    let body = if command.get("confirmation_token").is_none() {
                        let owner = if session == "wrong-session" { "foreign" } else { &session };
                        json!({"session_id":owner,"state":"confirmation_required","state_version":4,
                            "confirmation_token":token,"expires_at_unix_seconds":2_000_000_000_u64})
                    } else {
                        assert_eq!(command["confirmation_token"], token);
                        let handle = "ce".repeat(32);
                        let path = match session.as_str() {
                            "demo.v/二" => format!("/api/v1/sessions/demo.v%2F%E4%BA%8C/exports/{handle}"),
                            "wrong-url" => format!("https://elsewhere.test/exports/{handle}"),
                            "wrong-handle" => format!("/api/v1/sessions/wrong-handle/exports/{}", "ef".repeat(32)),
                            _ => format!("/api/v1/sessions/{session}/exports/{handle}"),
                        };
                        let advertised = archive.len() + usize::from(session == "wrong-size");
                        json!({"session_id":session,"state":"ready","state_version":4,"export_id":handle,
                            "download_path":path,"size_bytes":advertised,"expires_at_unix_seconds":2_000_000_000_u64})
                    };
                    (StatusCode::ACCEPTED, Json(body))
                }
            }
        }))
        .route("/api/v1/sessions/{session}/exports/{id}", get(
            move |Path((session, id)): Path<(String, String)>, headers: axum::http::HeaderMap| async move {
                assert_eq!(headers[header::ACCEPT], "application/zip");
                assert_eq!(id, "ce".repeat(32));
                let content_type = if session == "wrong-type" { "application/json" } else { "application/zip" };
                ([(header::CONTENT_TYPE, content_type)], archive.as_slice())
            }
        ));
    let (address, task) = listen(app).await;
    let client = Client::connect(address, None).await.unwrap();
    let command = SessionLifecycleCommand {
        request_id: "export-request".into(),
        idempotency_key: "export-key".into(),
        state_version: 4,
    };
    assert!(matches!(
        client
            .prepare_session_export(&"wrong-session".into(), &command)
            .await,
        Err(ClientError::Protocol(_))
    ));
    for id in [
        "demo.v/二",
        "wrong-url",
        "wrong-handle",
        "wrong-size",
        "wrong-type",
    ] {
        let session: SessionId = id.into();
        let confirmation = client
            .prepare_session_export(&session, &command)
            .await
            .unwrap();
        assert!(!format!("{confirmation:?}").contains(&token));
        let ready = client.confirm_session_export(&confirmation).await;
        if matches!(id, "wrong-url" | "wrong-handle") {
            assert!(matches!(ready, Err(ClientError::Protocol(_))));
            continue;
        }
        let ready = ready.unwrap();
        assert_eq!(ready.session_id(), &session);
        assert!(matches!(
            client
                .download_session_export(&"other".into(), &ready)
                .await,
            Err(ClientError::Protocol(_))
        ));
        let body = client.download_session_export(&session, &ready).await;
        if id == "demo.v/二" {
            assert_eq!(body.unwrap().as_ref(), archive);
        } else {
            assert!(matches!(body, Err(ClientError::Protocol(_))));
        }
    }
    task.abort();
}
