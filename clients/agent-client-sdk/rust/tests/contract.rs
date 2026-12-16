use axum::{
    Json, Router,
    extract::{OriginalUri, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use codeagent_sdk::{
    CancellationToken, ClientOptions, Directory, EventData, SdkError, SseOptions,
    types::requests::{event::EventSubscribeQuery, prompt::PromptAsyncRequest},
    v1, v2,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[tokio::test]
async fn generated_clients_use_versioned_paths_and_shared_error_envelope() {
    let admissions = Arc::new(AtomicUsize::new(0));
    let validate = post(
        |State(admissions): State<Arc<AtomicUsize>>, Json(body): Json<Value>| async move {
            admissions.fetch_add(1, Ordering::Relaxed);
            assert_eq!(body["appId"], "fixture");
            if body["apiKey"] == "unavailable" {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if body["apiKey"] == "rejected" {
                return Json(
                    json!({"success": false, "message": "Invalid application ID or API key", "errorCode": "INVALID_CREDENTIALS"}),
                ).into_response();
            }
            assert_eq!(body["apiKey"], "fixture-key");
            Json(json!({"success": true, "message": "OK"})).into_response()
        },
    );
    let app = Router::new()
        .route("/api/v1/auth/validate", validate.clone())
        .route("/api/v2/auth/validate", validate)
        .route("/api/v1/global/health", get(|| async {
            Json(json!({"healthy": true, "version": "test"}))
        }))
        .route("/api/v1/models", get(|OriginalUri(uri): OriginalUri| async move {
            assert_eq!(uri.path(), "/api/v1/models");
            Json(json!({"providers": [], "default": {}}))
        }))
        .route("/api/v2/global/health", get(|| async {
            (StatusCode::BAD_GATEWAY, "gateway failure")
        }))
        .route("/api/v2/session/{id}/prompt_async", post(|Path(id): Path<String>, headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(id, "a/b");
            assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture-token");
            assert_eq!(headers["x-app-id"], "fixture");
            assert!(headers[header::USER_AGENT].to_str().unwrap().starts_with("codeagent-sdk/"));
            assert_eq!(headers[header::CONNECTION], "close");
            assert_eq!(body, json!({"parts": []}));
            (StatusCode::ACCEPTED, Json(json!({
                "session_id": id, "workspace_id": "w", "prompt_id": "p",
                "message_id": "m", "status": "started"
            })))
        }))
        .route("/api/v2/session", get(|OriginalUri(uri): OriginalUri| async move {
            let query: Vec<_> = form_urlencoded::parse(uri.query().unwrap().as_bytes()).collect();
            assert_eq!(query, [("directory".into(), "/demo project".into())]);
            (StatusCode::NOT_FOUND, Json(json!({
                "error": {"code": "not_found", "error_code": "session.not_found", "message": "Missing"}
            })))
        }))
        .with_state(admissions.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut options = ClientOptions::new(format!("http://{addr}"), "fixture", "fixture-key");
    options.auth_token = Some("fixture-token".into());
    options.directory = Some(Directory::Fixed("/demo project".into()));
    let old = v1::create_code_agent_client(options.clone()).await.unwrap();
    options.base_url = format!("http://{addr}/api/v1");
    assert!(matches!(
        v2::create_code_agent_client(options.clone()).await,
        Err(SdkError::InvalidInput("base URL API version"))
    ));
    options.base_url = format!("http://{addr}/api/v2/");
    let current = v2::create_code_agent_client(options.clone()).await.unwrap();
    assert!(old.global_health().await.unwrap().data.unwrap().healthy);
    assert!(
        old.models_list(None)
            .await
            .unwrap()
            .data
            .unwrap()
            .providers
            .is_empty()
    );
    let body: PromptAsyncRequest = serde_json::from_value(json!({"parts": []})).unwrap();
    let receipt = current
        .session_prompt_async("a/b", None, &body)
        .await
        .unwrap();
    assert_eq!(receipt.response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        receipt.request.uri().path(),
        "/api/v2/session/a%2Fb/prompt_async"
    );
    assert_eq!(receipt.data.unwrap().prompt_id, "p");
    let SdkError::Api { status, envelope } =
        current.session_list(None).await.unwrap().error.unwrap()
    else {
        panic!("expected a structured API error");
    };
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        envelope.error.error_code.as_deref(),
        Some("session.not_found")
    );
    assert_eq!(admissions.load(Ordering::Relaxed), 2);

    options.api_key = "unavailable".into();
    v2::create_code_agent_client(options.clone()).await.unwrap();
    options.base_url = format!("http://{addr}");
    v1::create_code_agent_client(options.clone()).await.unwrap();
    assert_eq!(admissions.load(Ordering::Relaxed), 4);

    options.api_key = "rejected".into();
    assert!(matches!(
        v2::create_code_agent_client(options.clone()).await,
        Err(SdkError::Admission { error_code: Some(code), .. }) if code == "INVALID_CREDENTIALS"
    ));
    assert_eq!(admissions.load(Ordering::Relaxed), 5);
    options.api_key = "fixture-key".into();
    let fields = v2::create_code_agent_client(options.clone()).await.unwrap();
    let failure = fields.session_list(None).await.unwrap();
    assert!(failure.data.is_none());
    assert!(matches!(failure.error, Some(SdkError::Api { .. })));
    assert_eq!(failure.response.status(), StatusCode::NOT_FOUND);
    assert!(!failure.response.body().is_empty());

    let data = v2::create_code_agent_client_data(options.clone())
        .await
        .unwrap();
    assert!(matches!(
        data.session_list(None).await,
        Err(SdkError::Api { .. })
    ));
    assert!(matches!(data.global_health().await,
        Err(SdkError::HttpResponse { status: StatusCode::BAD_GATEWAY, body })
        if body.as_ref() == b"gateway failure"));
    let raw = v2::create_code_agent_client_fetch(options).await.unwrap();
    assert_eq!(
        raw.get("/session", None, None).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(admissions.load(Ordering::Relaxed), 8);
    let mut options = ClientOptions::new(format!("http://{addr}"), "fixture", "fixture-key");
    options.directory = Some(Directory::Fixed("/demo project".into()));
    options.throw_on_error = true;
    let throwing = v2::create_code_agent_client(options).await.unwrap();
    assert!(matches!(
        throwing.session_list(None).await,
        Err(SdkError::Api { .. })
    ));
    assert!(matches!(
        v2::create_code_agent_client(ClientOptions::new(format!("http://{addr}"), "", "")).await,
        Err(SdkError::InvalidInput(_)),
    ));
    server.abort();
}

#[tokio::test]
async fn reconnects_with_the_last_complete_sse_cursor_and_keeps_raw_frames() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route("/api/v2/event", get(
        |State(calls): State<Arc<AtomicUsize>>, OriginalUri(uri): OriginalUri, headers: HeaderMap| async move {
            let query: Vec<_> = form_urlencoded::parse(uri.query().unwrap().as_bytes()).collect();
            assert_eq!(query, [("workspace".into(), "/project".into())]);
            assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture-token");
            let count = calls.fetch_add(1, Ordering::Relaxed);
            if count == 0 {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"error":{"code":"conflict","error_code":"events.backlog_truncated","message":"Expired"}})),
                ).into_response();
            }
            let body = if count == 1 {
                assert!(headers.get("last-event-id").is_none());
                "id: event-1\r\ndata: {\"id\":\"event-1\",\"type\":\"server.connected\",\"properties\":{}}\r\n\r\nid: interrupted\r\ndata: incomplete\r\n"
            } else {
                assert_eq!(headers["last-event-id"], "event-1");
                "data: {\"type\":\"event.added.later\"}\n\ndata: future data\n\n"
            };
            ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
        }
    )).route("/api/v2/auth/validate", post(|| async {
        Json(json!({"success": true, "message": "OK"}))
    })).with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut options = ClientOptions::new(format!("http://{addr}"), "fixture", "fixture-key");
    options.auth_token = Some("fixture-token".into());
    let client = v2::create_code_agent_client(options).await.unwrap();
    let query = EventSubscribeQuery {
        workspace: Some("/project".into()),
        directory: None,
        cursor: None,
    };
    let mut stream = client
        .event_subscribe(
            Some(&query),
            SseOptions {
                initial_retry: Duration::from_millis(1),
                max_retries: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(matches!(stream.next().await, Some(Ok(EventData::Known(_)))));
    assert!(
        matches!(stream.next().await, Some(Ok(EventData::Json(value))) if value["type"] == "event.added.later")
    );
    assert!(matches!(stream.next().await, Some(Ok(EventData::Raw(data))) if data == "future data"));
    assert!(stream.next().await.is_none());
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    let cancellation = CancellationToken::new();
    let mut cancelled = client
        .event_subscribe(
            Some(&query),
            SseOptions {
                cancellation: Some(cancellation.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    cancellation.cancel();
    assert!(cancelled.next().await.is_none());
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    server.abort();
}

#[tokio::test]
async fn injected_transport_handles_admission_and_api_requests() {
    use bytes::Bytes;
    use codeagent_sdk::{Transport, TransportBody, TransportError};
    use futures_util::future::BoxFuture;
    use http::{Request, Response};
    use http_body_util::{BodyExt, Full};

    struct Fixture(AtomicUsize);
    impl Transport for Fixture {
        fn send(
            &self,
            request: Request<Bytes>,
        ) -> BoxFuture<'_, Result<Response<TransportBody>, TransportError>> {
            Box::pin(async move {
                let call = self.0.fetch_add(1, Ordering::Relaxed);
                let body = match (call, request.method().as_str(), request.uri().path()) {
                    (0, "POST", "/api/v2/auth/validate") => {
                        let body: Value = serde_json::from_slice(request.body()).unwrap();
                        assert_eq!(body, json!({"appId": "fixture", "apiKey": "fixture-key"}));
                        json!({"success": true, "message": "OK"})
                    }
                    (1, "GET", "/api/v2/global/health") => {
                        json!({"healthy": true, "version": "fixture"})
                    }
                    _ => panic!("unexpected request"),
                };
                let body = Full::new(Bytes::from(body.to_string()))
                    .map_err(TransportError::from)
                    .boxed_unsync();
                Ok(Response::new(body))
            })
        }
    }

    let fixture = Arc::new(Fixture(AtomicUsize::new(0)));
    let mut options = ClientOptions::new("http://127.0.0.1:1", "fixture", "fixture-key");
    options.fetch = Some(fixture.clone());
    let client = codeagent_sdk::create_code_agent_client(options)
        .await
        .unwrap();
    assert_eq!(
        client.global_health().await.unwrap().data.unwrap().version,
        "fixture"
    );
    assert_eq!(fixture.0.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn bug_log_returns_a_structured_error_or_delegates_to_the_uploader() {
    use codeagent_sdk::{
        BugLogMetadata, BugLogPhase, BugLogUploadResult, set_bug_log_uploader, upload_bug_log,
    };

    let metadata: BugLogMetadata = serde_json::from_value(json!({
        "sessionId":"s", "userId":"u", "bugType":"fixture", "model":"m",
        "startTime":"s", "lastUpdated":"t", "description":"d", "responsibleTeam":"r",
        "platform":"p", "userEnv":"e", "reportType":"r", "clientType":"c",
        "version":"v", "fileType":"f"
    }))
    .unwrap();
    let result = upload_bug_log("report.zip", metadata.clone()).await;
    let error = result.error.unwrap();
    assert!(!result.ok);
    assert!(matches!(error.phase, BugLogPhase::Init));
    assert_eq!(error.message, "bugLog upload provider not configured");
    set_bug_log_uploader(Some(Arc::new(|path, metadata| {
        Box::pin(async move {
            assert_eq!(path, std::path::Path::new("report.zip"));
            assert_eq!(metadata.session_id, "s");
            BugLogUploadResult {
                ok: true,
                part_count: 1,
                total_bytes: 10,
                error: None,
            }
        })
    })));
    let result = upload_bug_log("report.zip", metadata).await;
    set_bug_log_uploader(None);
    assert!(result.ok);
    assert_eq!(result.part_count, 1);
}

#[test]
fn credential_debug_is_redacted_and_duplicate_wire_keys_are_rejected() {
    use codeagent_sdk::types::requests::auth::ValidateRequest;

    let mut request = ValidateRequest {
        app_id: "fixture-app".into(),
        api_key: "fixture-private-key".into(),
        additional_properties: Default::default(),
    };
    let debug = format!("{request:?}");
    assert!(debug.contains("fixture-app"));
    assert!(!debug.contains("fixture-private-key"));
    assert_eq!(
        serde_json::to_value(&request).unwrap()["apiKey"],
        "fixture-private-key"
    );
    request
        .additional_properties
        .insert("apiKey".into(), json!("duplicate"));
    assert!(serde_json::to_string(&request).is_err());
}

#[tokio::test]
async fn sse_reports_expired_cursors_and_oversized_frames() {
    let app = Router::new()
        .route(
            "/api/v2/event",
            get(|headers: HeaderMap| async move {
                if headers.contains_key("last-event-id") {
                    return StatusCode::CONFLICT.into_response();
                }
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    "id: first\ndata: true\n\n",
                )
                    .into_response()
            }),
        )
        .route(
            "/api/v2/global/event",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    "data: 1\ndata: 2\ndata: 3\n\n",
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = ClientOptions::new(
        format!("http://{}", listener.local_addr().unwrap()),
        "fixture",
        "key",
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = v2::create_code_agent_client_fetch(options).await.unwrap();
    let options = SseOptions {
        initial_retry: Duration::from_millis(1),
        max_frame_bytes: 23,
        ..Default::default()
    };
    let mut stream = client.sse("/event", None, options.clone()).await.unwrap();
    assert!(matches!(
        stream.next().await,
        Some(Ok(EventData::Known(Value::Bool(true))))
    ));
    assert!(matches!(
        stream.next().await,
        Some(Err(SdkError::SseCursorExpired))
    ));
    assert!(stream.next().await.is_none());
    let mut stream = client.sse("/global/event", None, options).await.unwrap();
    assert!(matches!(
        stream.next().await,
        Some(Err(SdkError::SseFrameTooLarge(23)))
    ));
    assert!(stream.next().await.is_none());
    server.abort();
}

#[test]
fn plugin_configuration_preserves_large_integer_values() {
    use codeagent_sdk::types::responses::config::{
        ConfigInfoPluginConfigsValueMcpServersValueValue, ConfigInfoPluginConfigsValueOptionsValue,
    };

    let input = "9007199254740993";
    let option: ConfigInfoPluginConfigsValueOptionsValue = serde_json::from_str(input).unwrap();
    let mcp: ConfigInfoPluginConfigsValueMcpServersValueValue =
        serde_json::from_str(input).unwrap();
    assert_eq!(serde_json::to_string(&option).unwrap(), input);
    assert_eq!(serde_json::to_string(&mcp).unwrap(), input);
}

#[tokio::test]
async fn find_files_encodes_directories_as_repeated_query_keys() {
    use codeagent_sdk::types::requests::find::{FindFilesQuery, FindFilesQueryDirs};

    let app = Router::new().route(
        "/api/v2/find/file",
        get(|OriginalUri(uri): OriginalUri| async move {
            let dirs: Vec<_> = form_urlencoded::parse(uri.query().unwrap().as_bytes())
                .filter_map(|(key, value)| (key == "dirs").then_some(value.into_owned()))
                .collect();
            Json(dirs)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let options = ClientOptions::new(format!("http://{address}"), "fixture", "key");
    let client = v2::create_code_agent_client_data(options).await.unwrap();
    let mut query = FindFilesQuery {
        directory: None,
        workspace: None,
        query: "file".into(),
        dirs: Some(FindFilesQueryDirs::Variant1(vec![
            "a b".into(),
            "c+d".into(),
        ])),
        field_type: None,
        limit: None,
    };
    assert_eq!(client.find_files(&query).await.unwrap(), ["a b", "c+d"]);
    query.dirs = Some(FindFilesQueryDirs::Variant2("single".into()));
    assert_eq!(client.find_files(&query).await.unwrap(), ["single"]);
    server.abort();
}

#[tokio::test]
async fn internal_types_work_with_a_handwritten_http_request() {
    use codeagent_sdk::types::internal::{
        requests::session::{
            SessionRemoveDirectoryBody, SessionRemoveDirectoryPath, SessionRemoveDirectoryQuery,
        },
        responses::session::SessionRemoveDirectoryResponse200,
    };
    use http_body_util::BodyExt;
    let app = Router::new().route(
        "/api/v2/auth/validate",
        post(|| async { Json(json!({"success": true, "message": "OK"})) }),
    ).route(
        "/api/v2/session/{id}/working-directory",
        axum::routing::delete(|Path(id): Path<String>, OriginalUri(uri): OriginalUri, Json(body): Json<Value>| async move {
            assert_eq!(id, "s1");
            assert_eq!(uri.query(), Some("workspace=w1"));
            assert_eq!(body, json!({"path": "/old"}));
            Json(json!({"directories":[]}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = ClientOptions::new(
        format!("http://{}", listener.local_addr().unwrap()),
        "fixture",
        "key",
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fetch = v2::create_code_agent_client_fetch(options).await.unwrap();
    let path = SessionRemoveDirectoryPath {
        session_id: "s1".into(),
    };
    let query = SessionRemoveDirectoryQuery {
        directory: None,
        workspace: Some("w1".into()),
    };
    let body = SessionRemoveDirectoryBody {
        path: "/old".into(),
        persist: None,
    };
    let response = fetch
        .delete(
            &format!("/session/{}/working-directory", path.session_id),
            Some(&json!(query)),
            Some(&json!(body)),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let result: SessionRemoveDirectoryResponse200 = serde_json::from_slice(&bytes).unwrap();
    assert!(result.directories.is_empty());
    server.abort();
}

#[test]
fn internal_types_decode_sse_frames_and_reuse_public_components() {
    use codeagent_sdk::types::{internal, responses};
    let event: internal::events::update::UpdateDownloadEvent200TextEventStream =
        serde_json::from_str(r#"{"type":"progress","percent":25,"downloaded":1,"total":4}"#)
            .unwrap();
    assert!(
        matches!(event, internal::events::update::UpdateDownloadEvent::UpdateDownloadProgressFrame(frame) if frame.percent == 25.0_f64)
    );
    let shared: internal::responses::command::CommandInfoArray = Vec::new();
    let _: responses::command::CommandInfoArray = shared;
}

#[test]
fn global_event_generated_type_requires_a_directory_property_and_accepts_process_null() {
    use codeagent_sdk::types::events::global::GlobalEvent;
    let payload = json!({"id": "journal:1", "type": "global.config.updated", "properties": {"info": {}, "patch": {}}});
    let event: GlobalEvent =
        serde_json::from_value(json!({"directory": null, "payload": payload})).unwrap();
    assert!(event.directory.is_none());
    assert!(serde_json::from_value::<GlobalEvent>(json!({"payload": payload})).is_err());
    let notification = json!({"directory": null, "payload": {
        "id": "journal:2", "type": "CatalogUpdated", "properties": {}
    }});
    let event: GlobalEvent = serde_json::from_value(notification.clone()).unwrap();
    assert_eq!(serde_json::to_value(event).unwrap(), notification);
}

#[tokio::test]
async fn v2_model_patch_uses_the_body_and_preserves_patch_tristate() {
    use codeagent_sdk::types::requests::session::{SessionCreateRequest, SessionUpdateRequestV2};
    let model = json!({"providerID":"server","id":"vendor/chat"});
    let create: SessionCreateRequest = serde_json::from_value(json!({"model":model})).unwrap();
    let update: SessionUpdateRequestV2 = serde_json::from_value(json!({"model":model})).unwrap();
    let restore: SessionUpdateRequestV2 = serde_json::from_value(json!({"model":null})).unwrap();
    let unchanged: SessionUpdateRequestV2 = serde_json::from_value(json!({})).unwrap();
    assert_eq!(serde_json::to_value(unchanged).unwrap(), json!({}));
    let handle = |OriginalUri(uri): OriginalUri, Json(body): Json<Value>| async move {
        assert!(uri.query().unwrap_or_default().is_empty(), "{uri}");
        let target = json!({"providerID":"server","id":"vendor/chat"});
        let mut response = json!({
            "id":"s","slug":"demo","projectID":"p","directory":"/demo","title":"Demo",
            "version":"1","time":{"created":0},"model":target,
        });
        if body == json!({"model":null}) {
            assert_eq!(uri.path(), "/api/v2/session/s");
            response["model"] = json!({"providerID":"server","id":"default"});
        } else {
            assert_eq!(body, json!({"model":target}));
            if uri.path() == "/api/v2/session/s" {
                response["metadata"] =
                    json!({"model_sync":{"user":true,"project":false,"preference":true}});
            }
        }
        Json(response)
    };
    let app = Router::new()
        .route(
            "/api/v2/auth/validate",
            post(|| async { Json(json!({"success":true,"message":"OK"})) }),
        )
        .route("/api/v2/session", post(handle))
        .route("/api/v2/session/s", axum::routing::patch(handle));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut options = ClientOptions::new(format!("http://{addr}"), "fixture", "key");
    options.auth_token = Some("test-token".into());
    let client = v2::create_code_agent_client_data(options).await.unwrap();
    let created = client.session_create(None, &create).await.unwrap();
    assert_eq!(created.model_sync(), None);
    let updated = client
        .session_update(&created.id, None, &update)
        .await
        .unwrap();
    assert_eq!(updated.model.as_ref().unwrap().id, "vendor/chat");
    assert_eq!(
        updated.model_sync(),
        Some(codeagent_sdk::ModelSync {
            preference: true,
            user: true,
            project: false,
        })
    );
    let restored = client
        .session_update(&created.id, None, &restore)
        .await
        .unwrap();
    assert_eq!(restored.model_sync(), None);
    assert_eq!(restored.model.unwrap().id, "default");
    server.abort();
}
