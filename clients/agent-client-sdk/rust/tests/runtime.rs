use bytes::Bytes;
use codeagent_sdk::{
    CancellationToken, ClientOptions, Directory, FetchClient, InterceptorSet, Interceptors,
    RequestInterceptor, RequestOptions, ResponseInterceptor, SdkError, Transport, TransportBody,
    TransportError, v2,
};
use futures_util::future::BoxFuture;
use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

type Handler = Arc<
    dyn Fn(Request<Bytes>) -> BoxFuture<'static, Result<Response<Bytes>, TransportError>>
        + Send
        + Sync,
>;

type ErrorContextLog = Arc<Mutex<Vec<(String, Option<StatusCode>)>>>;

struct MockTransport(Handler);

impl Transport for MockTransport {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'_, Result<Response<TransportBody>, TransportError>> {
        let handler = self.0.clone();
        Box::pin(async move {
            let response = handler(request).await?;
            Ok(response.map(|body| Full::new(body).map_err(TransportError::from).boxed_unsync()))
        })
    }
}

fn json_response(status: StatusCode, body: Value) -> Response<Bytes> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Bytes::from(body.to_string()))
        .unwrap()
}

fn error_envelope(status: StatusCode, code: &str) -> Response<Bytes> {
    json_response(status, json!({"error": {"code": code, "message": code}}))
}

/// Wraps a handler with the admission endpoint so client factories succeed.
fn admitting(handler: Handler) -> Handler {
    Arc::new(move |request| {
        let handler = handler.clone();
        Box::pin(async move {
            if matches!(
                request.uri().path(),
                "/api/v1/auth/validate" | "/api/v2/auth/validate"
            ) {
                return Ok(json_response(
                    StatusCode::OK,
                    json!({"success": true, "message": "OK"}),
                ));
            }
            handler(request).await
        })
    })
}

async fn fetch_client(handler: Handler) -> FetchClient {
    fetch_client_with_options(base_options(handler)).await
}

async fn fetch_client_with_options(options: ClientOptions) -> FetchClient {
    codeagent_sdk::create_code_agent_client_fetch(options)
        .await
        .unwrap()
}

async fn fields_client(options: ClientOptions) -> v2::Client {
    v2::create_code_agent_client(options).await.unwrap()
}

fn base_options(handler: Handler) -> ClientOptions {
    let mut options = ClientOptions::new("http://127.0.0.1:1", "fixture", "fixture-key");
    options.fetch = Some(Arc::new(MockTransport(admitting(handler))));
    options
}

fn immediate(body: Value) -> Handler {
    Arc::new(move |_| {
        let body = body.clone();
        Box::pin(async move { Ok(json_response(StatusCode::OK, body)) })
    })
}

fn recording(seen: Arc<Mutex<Vec<Request<Bytes>>>>, reply: Response<Bytes>) -> Handler {
    Arc::new(move |request| {
        let seen = seen.clone();
        let reply = reply.clone();
        Box::pin(async move {
            seen.lock().unwrap().push(request);
            Ok(reply)
        })
    })
}

#[tokio::test]
async fn fetch_client_sends_every_raw_verb_with_the_expected_method() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reply = Response::builder()
        .status(StatusCode::OK)
        .body(Bytes::new())
        .unwrap();
    let client = fetch_client(recording(seen.clone(), reply)).await;
    client.get("/probe", None, None).await.unwrap();
    client.post("/probe", None, None).await.unwrap();
    client.put("/probe", None, None).await.unwrap();
    client.patch("/probe", None, None).await.unwrap();
    client.delete("/probe", None, None).await.unwrap();
    client.head("/probe", None, None).await.unwrap();
    client.options("/probe", None, None).await.unwrap();
    client.connect("/probe", None, None).await.unwrap();
    client.trace("/probe", None, None).await.unwrap();
    let seen = seen.lock().unwrap();
    let methods: Vec<Method> = seen
        .iter()
        .map(|request| request.method().clone())
        .collect();
    assert_eq!(
        methods,
        [
            "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "CONNECT", "TRACE",
        ]
        .iter()
        .map(|name| Method::from_bytes(name.as_bytes()))
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    );
    for request in seen.iter() {
        assert_eq!(request.uri().path(), "/api/v2/probe");
    }
}

#[tokio::test]
async fn build_url_joins_paths_queries_and_deep_objects_without_injecting_directory() {
    let client = fetch_client(immediate(json!({}))).await;
    assert_eq!(
        client.build_url("/session", None).unwrap(),
        "http://127.0.0.1:1/api/v2/session"
    );
    assert_eq!(
        client
            .build_url("/session", Some(&json!({"x": 1, "skip": None::<()>})))
            .unwrap(),
        "http://127.0.0.1:1/api/v2/session?x=1"
    );
    assert_eq!(
        client
            .build_url(
                "/echo",
                Some(&json!({"a": {"b": 1, "c": "d", "skip": None::<()>}}))
            )
            .unwrap(),
        "http://127.0.0.1:1/api/v2/echo?a%5Bb%5D=1&a%5Bc%5D=d"
    );
    assert!(client.build_url("session", None).is_err());

    // Real requests on a routed template inject the directory parameter; the
    // pure URL builder does not.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reply = Response::builder()
        .status(StatusCode::OK)
        .body(Bytes::new())
        .unwrap();
    let mut options = base_options(recording(seen.clone(), reply));
    options.directory = Some(Directory::Fixed("/demo project".into()));
    let routed = fetch_client_with_options(options).await;
    routed.get("/session", None, None).await.unwrap();
    assert_eq!(
        seen.lock().unwrap()[0].uri().query().unwrap(),
        "directory=%2Fdemo+project"
    );
    assert_eq!(
        routed.build_url("/session", None).unwrap(),
        "http://127.0.0.1:1/api/v2/session"
    );
}

#[tokio::test]
async fn object_query_parameters_use_deep_object_encoding_on_real_requests() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reply = Response::builder()
        .status(StatusCode::OK)
        .body(Bytes::new())
        .unwrap();
    let client = fetch_client(recording(seen.clone(), reply)).await;
    client
        .get("/echo", Some(&json!({"a": {"b": 1, "c": "d"}})), None)
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen[0]
            .uri()
            .query()
            .unwrap()
            .split('&')
            .collect::<Vec<_>>(),
        ["a%5Bb%5D=1", "a%5Bc%5D=d"]
    );
}

#[tokio::test]
async fn request_interceptors_rewrite_the_outbound_request() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reply = Response::builder()
        .status(StatusCode::OK)
        .body(Bytes::new())
        .unwrap();
    let options = base_options(recording(seen.clone(), reply));
    options.interceptors.request.r#use(Arc::new(|mut request| {
        let uri = request.uri().to_string();
        let separator = if uri.contains('?') { '&' } else { '?' };
        *request.uri_mut() = format!("{uri}{separator}injected=1").parse().unwrap();
        request
            .headers_mut()
            .insert("x-sdk-test", HeaderValue::from_static("intercepted"));
        Ok(request)
    }));
    let client = fetch_client_with_options(options).await;
    client
        .get("/probe", Some(&json!({"base": 1})), None)
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    let request = seen
        .iter()
        .find(|request| request.uri().path().contains("probe"))
        .expect("probe request was recorded");
    assert_eq!(
        request
            .uri()
            .query()
            .unwrap()
            .split('&')
            .collect::<Vec<_>>(),
        ["base=1", "injected=1"]
    );
    assert_eq!(request.headers()["x-sdk-test"], "intercepted");
}

#[tokio::test]
async fn response_interceptors_observe_the_status_and_error_interceptors_transform_the_error() {
    let observed: Arc<Mutex<Vec<StatusCode>>> = Arc::new(Mutex::new(Vec::new()));
    let contexts: ErrorContextLog = Arc::new(Mutex::new(Vec::new()));
    let options = base_options(Arc::new(move |request| {
        Box::pin(async move {
            if request.uri().path() == "/api/v2/session" {
                return Ok(error_envelope(StatusCode::NOT_FOUND, "not_found"));
            }
            Ok(json_response(StatusCode::OK, json!({})))
        })
    }));
    let statuses = observed.clone();
    options
        .interceptors
        .response
        .r#use(Arc::new(move |response, _request| {
            statuses.lock().unwrap().push(response.status());
            Ok(response)
        }));
    let recorded = contexts.clone();
    options
        .interceptors
        .error
        .r#use(Arc::new(move |error, response, request| {
            recorded.lock().unwrap().push((
                request
                    .map(|request| request.uri().path().to_owned())
                    .unwrap_or_default(),
                response.map(|response| response.status()),
            ));
            match error {
                SdkError::Api { status, .. } => SdkError::Admission {
                    message: format!("transformed from {status}"),
                    error_code: None,
                },
                other => other,
            }
        }));
    let client = fields_client(options).await;
    let receipt = client.session_list(None).await.unwrap();
    assert!(matches!(
        receipt.error,
        Some(SdkError::Admission { ref message, .. }) if message == "transformed from 404 Not Found"
    ));
    // Admission succeeds first, then the failing session request.
    assert_eq!(
        *observed.lock().unwrap(),
        vec![StatusCode::OK, StatusCode::NOT_FOUND]
    );
    assert_eq!(
        contexts.lock().unwrap().as_slice(),
        [("/api/v2/session".to_owned(), Some(StatusCode::NOT_FOUND))]
    );
}

#[test]
fn interceptor_sets_support_use_eject_update_and_clear_with_per_list_ids() {
    let set: InterceptorSet<RequestInterceptor> = InterceptorSet::default();
    let noop: RequestInterceptor = Arc::new(Ok);
    let first = set.r#use(noop.clone());
    let second = set.r#use(noop.clone());
    assert_eq!(set.len(), 2);
    assert!(set.exists(first) && set.exists(second));
    set.eject(first);
    assert!(!set.exists(first));
    assert!(set.exists(second));
    assert_eq!(set.len(), 1);
    set.update(first, noop.clone());
    assert!(!set.exists(first));
    set.update(second, noop.clone());
    assert!(set.exists(second));
    set.clear();
    assert!(set.is_empty());

    // Ids are scoped per list: ejecting a request id never touches response slots.
    let interceptors = Interceptors::default();
    let request_id = interceptors.request.r#use(noop.clone());
    let response: ResponseInterceptor = Arc::new(|response, _request| Ok(response));
    let response_id = interceptors.response.r#use(response);
    interceptors.request.eject(request_id);
    assert!(!interceptors.request.exists(request_id));
    assert!(interceptors.response.exists(response_id));
}

#[derive(Clone, Default)]
struct AccessLog {
    started: Arc<Mutex<HashMap<String, Instant>>>,
    entries: Arc<Mutex<Vec<(String, Duration, StatusCode)>>>,
}

impl AccessLog {
    fn install(&self, options: &mut ClientOptions) {
        let log = self.clone();
        options.interceptors.request.r#use(Arc::new(move |request| {
            log.started
                .lock()
                .unwrap()
                .insert(request.uri().path().to_owned(), Instant::now());
            Ok(request)
        }));
        let log = self.clone();
        options
            .interceptors
            .response
            .r#use(Arc::new(move |response, request| {
                let path = request.uri().path().to_owned();
                let started = log.started.lock().unwrap().remove(&path);
                let elapsed = started
                    .map(|start| start.elapsed())
                    .unwrap_or_else(|| Duration::from_secs(0));
                log.entries
                    .lock()
                    .unwrap()
                    .push((path, elapsed, response.status()));
                Ok(response)
            }));
        let log = self.clone();
        options
            .interceptors
            .error
            .r#use(Arc::new(move |error, _response, request| {
                if let Some(request) = request {
                    log.started.lock().unwrap().remove(request.uri().path());
                }
                error
            }));
    }
}

#[tokio::test(start_paused = true)]
async fn access_log_interceptor_records_request_durations_like_the_ts_helper() {
    let log = AccessLog::default();
    let mut options = base_options(Arc::new(|request| {
        Box::pin(async move {
            if request.uri().path() == "/api/v2/session" {
                return Ok(error_envelope(StatusCode::NOT_FOUND, "not_found"));
            }
            Ok(json_response(
                StatusCode::OK,
                json!({"healthy": true, "version": "fixture"}),
            ))
        })
    }));
    log.install(&mut options);
    let client = fields_client(options).await;
    client.global_health().await.unwrap().data.unwrap();
    let receipt = client.session_list(None).await.unwrap();
    assert!(receipt.error.is_some());

    let entries = log.entries.lock().unwrap();
    // Admission plus the two observable requests.
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].0, "/api/v2/auth/validate");
    assert_eq!(entries[0].2, StatusCode::OK);
    let (health_path, health_duration, health_status) = &entries[1];
    let (session_path, session_duration, session_status) = &entries[2];
    assert_eq!(health_path, "/api/v2/global/health");
    assert_eq!(*health_status, StatusCode::OK);
    assert_eq!(session_path, "/api/v2/session");
    assert_eq!(*session_status, StatusCode::NOT_FOUND);
    assert!(*health_duration >= Duration::ZERO && *session_duration >= Duration::ZERO);
    assert!(log.started.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cancelling_a_slow_request_returns_cancelled_without_waiting() {
    let handler: Handler = Arc::new(|request| {
        Box::pin(async move {
            if request.uri().path() == "/api/v2/global/health" {
                tokio::time::sleep(Duration::from_secs(30)).await;
                return Ok(json_response(
                    StatusCode::OK,
                    json!({"healthy": true, "version": "fixture"}),
                ));
            }
            Ok(json_response(StatusCode::OK, json!({})))
        })
    });
    let token = CancellationToken::new();
    let options = base_options(handler);
    let request_options = RequestOptions {
        cancellation: Some(token.clone()),
        ..Default::default()
    };
    let client = fields_client(options).await;
    let task = tokio::spawn(async move {
        client
            .global_health_with_options(Some(&request_options))
            .await
    });
    token.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("cancelled request returns promptly")
        .unwrap();
    assert!(matches!(outcome, Err(SdkError::Cancelled)));
}

#[tokio::test]
async fn per_request_throw_on_error_overrides_the_client_default() {
    let handler: Handler = Arc::new(|request| {
        Box::pin(async move {
            if request.uri().path() == "/api/v2/session" {
                return Ok(error_envelope(StatusCode::NOT_FOUND, "not_found"));
            }
            Ok(json_response(StatusCode::OK, json!({})))
        })
    });
    let mut options = base_options(handler);
    options.throw_on_error = true;
    let client = fields_client(options).await;
    assert!(matches!(
        client.session_list(None).await,
        Err(SdkError::Api { .. })
    ));
    let request_options = RequestOptions {
        throw_on_error: Some(false),
        ..Default::default()
    };
    let receipt = client
        .session_list_with_options(None, Some(&request_options))
        .await
        .unwrap();
    assert!(receipt.data.is_none());
    assert!(matches!(receipt.error, Some(SdkError::Api { .. })));
    assert_eq!(receipt.response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn per_request_headers_override_the_client_defaults() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reply = Response::builder()
        .status(StatusCode::OK)
        .body(Bytes::new())
        .unwrap();
    let client = fetch_client(recording(seen.clone(), reply)).await;
    let mut request_options = RequestOptions::default();
    request_options
        .headers
        .insert("x-trace-id", HeaderValue::from_static("trace-42"));
    request_options
        .headers
        .insert(header::ACCEPT, HeaderValue::from_static("text/plain"));
    request_options
        .headers
        .append(header::ACCEPT, HeaderValue::from_static("text/html"));
    client
        .request(Method::GET, "/probe", None, None, Some(&request_options))
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    let request = &seen[0];
    assert_eq!(request.headers()["x-trace-id"], "trace-42");
    assert_eq!(request.headers()[header::ACCEPT], "text/plain");
    assert_eq!(
        request
            .headers()
            .get_all(header::ACCEPT)
            .iter()
            .collect::<Vec<_>>(),
        ["text/plain", "text/html"]
    );
}

#[tokio::test]
async fn response_validator_failures_surface_in_the_fields_envelope() {
    let handler: Handler = Arc::new(|request| {
        Box::pin(async move {
            if request.uri().path() == "/api/v2/global/health" {
                return Ok(json_response(
                    StatusCode::OK,
                    json!({"healthy": true, "version": "fixture"}),
                ));
            }
            Ok(json_response(StatusCode::OK, json!({})))
        })
    });
    let mut options = base_options(handler);
    options.response_validator = Some(Arc::new(|_response| {
        Err(SdkError::InvalidInput("response rejected"))
    }));
    let client = fields_client(options).await;
    let receipt = client.global_health().await.unwrap();
    assert!(receipt.data.is_none());
    assert!(matches!(
        receipt.error,
        Some(SdkError::InvalidInput("response rejected"))
    ));
}

#[tokio::test]
async fn response_transformer_rewrites_the_decoded_payload() {
    let handler: Handler = Arc::new(|request| {
        Box::pin(async move {
            if request.uri().path() == "/api/v2/global/health" {
                return Ok(json_response(
                    StatusCode::OK,
                    json!({"healthy": true, "version": "fixture"}),
                ));
            }
            Ok(json_response(StatusCode::OK, json!({})))
        })
    });
    let mut options = base_options(handler);
    options.response_validator = Some(Arc::new(|value| {
        if let Some(version) = value.get("version") {
            assert_eq!(version, "fixture");
        }
        Ok(())
    }));
    options.response_transformer = Some(Arc::new(|mut value| {
        if value.get("version").is_some() {
            value["healthy"] = json!(false);
            value["version"] = json!("transformed");
        }
        Ok(value)
    }));
    let client = fields_client(options).await;
    let health = client.global_health().await.unwrap();
    let data = health.data.unwrap();
    assert!(!data.healthy);
    assert_eq!(data.version, "transformed");
}

#[tokio::test]
async fn request_validator_rejects_the_outbound_request_before_sending() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let handler: Handler = Arc::new(move |request| {
        let counted = counted.clone();
        Box::pin(async move {
            counted.fetch_add(1, Ordering::Relaxed);
            if request.uri().path() == "/api/v2/auth/validate" {
                return Ok(json_response(
                    StatusCode::OK,
                    json!({"success": true, "message": "OK"}),
                ));
            }
            Ok(json_response(StatusCode::OK, json!({})))
        })
    });
    let mut options = ClientOptions::new("http://127.0.0.1:1", "fixture", "fixture-key");
    options.fetch = Some(Arc::new(MockTransport(handler)));
    options.request_validator = Some(Arc::new(|request| {
        if request.uri().path().contains("health") {
            return Err(SdkError::InvalidInput("request rejected"));
        }
        Ok(())
    }));
    let client = fields_client(options).await;
    assert!(matches!(
        client.global_health().await,
        Err(SdkError::InvalidInput("request rejected"))
    ));
    // Admission was sent; the rejected request never reached the transport.
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn sse_interceptor_observes_handshake_and_preserves_events() {
    use futures_util::StreamExt;
    let reply = Response::new(Bytes::from_static(b"data: 7\n\n"));
    let client = fetch_client(recording(Default::default(), reply)).await;
    client
        .interceptors()
        .response
        .r#use(Arc::new(|mut head, _| {
            assert_eq!(head.status(), StatusCode::OK);
            head.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream"),
            );
            Ok(head)
        }));
    let mut events = client
        .sse_get(
            "/events",
            None,
            codeagent_sdk::SseOptions {
                max_retries: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(events.next().await, Some(Ok(codeagent_sdk::EventData::Known(value))) if value == json!(7))
    );
}

#[cfg(windows)]
#[tokio::test]
async fn batch_launcher_warns_about_the_cmd_wrapper() {
    use codeagent_sdk::{LogLevel, ServerOptions, create_code_agent_server};
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fixture.bat");
    std::fs::write(&binary, "@echo off\r\nexit /b 1\r\n").unwrap();
    let mut options = ServerOptions::new(dir.path(), dir.path());
    options.binary_path = Some(binary);
    let messages = Arc::new(Mutex::new(Vec::new()));
    let logged = messages.clone();
    options.on_log = Some(Arc::new(move |level, message| {
        if matches!(level, LogLevel::Warn) {
            logged.lock().unwrap().push(message.to_owned());
        }
    }));
    assert!(create_code_agent_server(options).await.is_err());
    let messages = messages.lock().unwrap();
    let failed = messages.iter().any(|msg| msg.contains("Could not bind"));
    let wrapper = messages.iter().find(|msg| msg.contains("cmd.exe")).unwrap();
    assert_eq!(wrapper.contains("without a bound Job Object"), failed);
    assert_eq!(wrapper.contains("Job Object tracks cmd.exe"), !failed);
}

struct FramedTransport;

impl Transport for FramedTransport {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'_, Result<Response<TransportBody>, TransportError>> {
        Box::pin(async move {
            if request.uri().path().ends_with("/auth/validate") {
                let response =
                    json_response(StatusCode::OK, json!({"success":true,"message":"OK"}));
                return Ok(
                    response.map(|b| Full::new(b).map_err(TransportError::from).boxed_unsync())
                );
            }
            let stall = request.uri().path().ends_with("/slow");
            let frames = async_stream::stream! {
                yield Ok(hyper::body::Frame::data(Bytes::from_static(b"first")));
                if stall {
                    std::future::pending::<()>().await;
                }
                yield Err(TransportError::from(std::io::Error::other("broken body")));
            };
            Ok(Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(http_body_util::StreamBody::new(frames).boxed_unsync())
                .unwrap())
        })
    }
}

fn framed_options() -> ClientOptions {
    let mut options = ClientOptions::new("http://localhost:1", "fixture", "key");
    options.fetch = Some(Arc::new(FramedTransport));
    options
}

#[tokio::test(start_paused = true)]
async fn raw_body_streams_with_response_hooks_and_cancels_after_first_frame() {
    let client = fetch_client_with_options(framed_options()).await;
    client
        .interceptors()
        .response
        .r#use(Arc::new(|response, _| Ok(response)));
    let token = CancellationToken::new();
    let options = RequestOptions {
        cancellation: Some(token.clone()),
        ..Default::default()
    };
    let mut body = tokio::time::timeout(
        Duration::from_secs(1),
        client.request(Method::GET, "/slow", None, None, Some(&options)),
    )
    .await
    .unwrap()
    .unwrap()
    .into_body();
    assert_eq!(
        body.frame().await.unwrap().unwrap().into_data().unwrap(),
        "first"
    );
    token.cancel();
    let error = tokio::time::timeout(Duration::from_secs(1), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<SdkError>(),
        Some(SdkError::Cancelled)
    ));
}

#[tokio::test]
async fn body_errors_each_run_the_error_hook_once() {
    let options = framed_options();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    options
        .interceptors
        .error
        .r#use(Arc::new(move |error, response, request| {
            assert!(matches!(error, SdkError::Body(_)));
            assert_eq!(response.unwrap().status(), StatusCode::OK);
            assert!(request.is_some());
            count.fetch_add(1, Ordering::Relaxed);
            SdkError::InvalidInput("mapped body error")
        }));
    let raw = fetch_client_with_options(options.clone()).await;
    let mut body = raw.get("/broken", None, None).await.unwrap().into_body();
    assert!(body.frame().await.unwrap().is_ok());
    let error = body.frame().await.unwrap().unwrap_err();
    assert!(matches!(
        error.downcast_ref::<SdkError>(),
        Some(SdkError::InvalidInput("mapped body error"))
    ));
    let fields = fields_client(options).await;
    assert!(matches!(
        fields.global_health().await,
        Err(SdkError::InvalidInput("mapped body error"))
    ));
    use futures_util::StreamExt;
    let mut events = raw
        .sse_get(
            "/broken",
            None,
            codeagent_sdk::SseOptions {
                max_retries: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        events.next().await,
        Some(Err(SdkError::InvalidInput("mapped body error")))
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 3);
}

#[tokio::test(start_paused = true)]
async fn timeout_before_headers_is_distinct_from_caller_cancellation() {
    let mut options = base_options(Arc::new(|_| Box::pin(std::future::pending())));
    options.timeout = Some(Duration::from_secs(300));
    let client = fields_client(options).await;
    let start = tokio::time::Instant::now();
    let overrides = RequestOptions {
        timeout: Some(Duration::from_secs(2)),
        ..Default::default()
    };
    assert!(matches!(
        client.global_health_with_options(Some(&overrides)).await,
        Err(SdkError::Timeout)
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(2));
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let overrides = RequestOptions {
        cancellation: Some(cancelled),
        timeout: Some(Duration::ZERO),
        ..Default::default()
    };
    assert!(matches!(
        client.global_health_with_options(Some(&overrides)).await,
        Err(SdkError::Cancelled)
    ));
}

struct DelayedEventTransport;
impl Transport for DelayedEventTransport {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'_, Result<Response<TransportBody>, TransportError>> {
        Box::pin(async move {
            if request.uri().path().ends_with("/auth/validate") {
                return Ok(
                    json_response(StatusCode::OK, json!({"success":true,"message":"OK"}))
                        .map(|b| Full::new(b).map_err(TransportError::from).boxed_unsync()),
                );
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            let frames = async_stream::stream! {
                tokio::time::sleep(Duration::from_secs(4)).await;
                yield Ok(hyper::body::Frame::data(Bytes::from_static(b"data: {}\n\n")));
            };
            Ok(Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(http_body_util::StreamBody::new(frames).boxed_unsync())
                .unwrap())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn deadline_spans_headers_and_body_for_generated_and_raw_requests_only() {
    use futures_util::StreamExt;
    let mut options = ClientOptions::new("http://localhost:1", "fixture", "key");
    options.fetch = Some(Arc::new(DelayedEventTransport));
    options.timeout = Some(Duration::from_secs(5));
    let raw = fetch_client_with_options(options.clone()).await;
    let generated = fields_client(options).await;
    let start = tokio::time::Instant::now();
    assert!(matches!(
        generated.global_health().await,
        Err(SdkError::Timeout)
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    let start = tokio::time::Instant::now();
    let mut response = raw
        .request_checked(Method::GET, "/slow", None, None, None)
        .await
        .unwrap();
    assert_eq!(start.elapsed(), Duration::from_secs(3));
    let err = response.body_mut().frame().await.unwrap().unwrap_err();
    assert!(matches!(
        err.downcast_ref::<SdkError>(),
        Some(SdkError::Timeout)
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    let mut sse = raw
        .sse_get(
            "/slow",
            None,
            codeagent_sdk::SseOptions {
                max_retries: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(sse.next().await.unwrap().is_ok());
}

#[tokio::test]
async fn checked_requests_share_error_envelopes_and_correlate_hooks_without_sending_ids() {
    #[derive(Clone)]
    struct LocalId(usize);
    let options = base_options(Arc::new(|req| {
        Box::pin(async move {
            tokio::task::yield_now().await;
            assert!(!req.headers().contains_key("x-request-id"));
            Ok(if req.uri().path().ends_with("/large") {
                Response::builder()
                    .status(502)
                    .body(Bytes::from(vec![b'x'; 65536]))
                    .unwrap()
            } else {
                error_envelope(StatusCode::NOT_FOUND, "route_missing")
            })
        })
    }));
    let raw = fetch_client_with_options(options).await;
    let ids = AtomicUsize::new(1);
    raw.interceptors().request.r#use(Arc::new(move |mut req| {
        req.extensions_mut()
            .insert(LocalId(ids.fetch_add(1, Ordering::Relaxed)));
        Ok(req)
    }));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let headers = seen.clone();
    raw.interceptors()
        .response
        .r#use(Arc::new(move |resp, req| {
            headers
                .lock()
                .unwrap()
                .insert(req.extensions().get::<LocalId>().unwrap().0, resp.status());
            Ok(resp)
        }));
    let errors = seen.clone();
    raw.interceptors()
        .error
        .r#use(Arc::new(move |err, resp, req| {
            let req = req.unwrap();
            let resp = resp.unwrap();
            assert_eq!(req.method(), Method::GET);
            assert_eq!(
                errors
                    .lock()
                    .unwrap()
                    .remove(&req.extensions().get::<LocalId>().unwrap().0),
                Some(resp.status())
            );
            assert!(resp.body().len() <= 8192);
            err
        }));
    let call = || raw.request_checked(Method::GET, "/missing", None, None, None);
    let (first, second) = tokio::join!(call(), call());
    for result in [first, second] {
        assert!(
            matches!(result, Err(SdkError::Api {status, envelope}) if status == 404 && envelope.error.code == "route_missing")
        );
    }
    assert!(
        matches!(raw.request_checked(Method::GET, "/large", None, None, None).await,
        Err(SdkError::HttpResponse {status, body}) if status == 502 && body.len() == 8192)
    );
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(raw.get("/missing", None, None).await.unwrap().status(), 404);
}

#[tokio::test]
async fn config_update_respects_explicit_workspace_and_directory_selectors() {
    use codeagent_sdk::types::requests::config::{ConfigPatch, ConfigUpdateQuery};

    let body = json!({"promptSuggestionEnabled": true});
    let patch: ConfigPatch = serde_json::from_value(body.clone()).unwrap();
    let mut options = base_options(immediate(body.clone()));
    options.directory = Some(Directory::Fixed("/default".into()));
    let old = codeagent_sdk::v1::create_code_agent_client(options.clone())
        .await
        .unwrap();
    let current = fields_client(options).await;
    for (workspace, directory, expected_directory) in [
        (Some("other"), None, None),
        (Some("other"), Some("/explicit"), Some("/explicit")),
        (None, Some("/explicit"), Some("/explicit")),
        (None, None, Some("/default")),
    ] {
        let query = ConfigUpdateQuery {
            workspace: workspace.map(str::to_owned),
            directory: directory.map(str::to_owned),
        };
        for (version, result) in [
            ("v1", old.config_update(Some(&query), &patch).await.unwrap()),
            (
                "v2",
                current.config_update(Some(&query), &patch).await.unwrap(),
            ),
        ] {
            let request = result.request;
            assert_eq!(request.method(), Method::PATCH);
            assert_eq!(request.uri().path(), format!("/api/{version}/config"));
            assert_eq!(
                serde_json::from_slice::<Value>(request.body()).unwrap(),
                body
            );
            let mut pairs: Vec<_> =
                form_urlencoded::parse(request.uri().query().unwrap().as_bytes())
                    .into_owned()
                    .collect();
            pairs.sort();
            let expected: Vec<_> = [("directory", expected_directory), ("workspace", workspace)]
                .into_iter()
                .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value.to_owned())))
                .collect();
            assert_eq!(pairs, expected);
        }
    }
}

#[tokio::test]
async fn raw_directory_is_explicit_on_custom_routes_and_absent_from_feedback_and_perf() {
    let mut options = base_options(Arc::new(|req| {
        Box::pin(async move {
            let query = req.uri().query();
            match req.uri().path().rsplit('/').next().unwrap() {
                "custom" | "file" => assert_eq!(query, Some("directory=explicit")),
                "config" | "providers" => {
                    assert_eq!(query, Some("workspace=other&directory=default"))
                }
                "feedback" | "timeline" | "hotspots" => assert_eq!(query, None),
                _ => {}
            }
            Ok(json_response(StatusCode::OK, json!({})))
        })
    }));
    options.directory = Some(Directory::Fixed("default".into()));
    for raw in [
        fetch_client_with_options(options.clone()).await,
        codeagent_sdk::v1::create_code_agent_client_fetch(options)
            .await
            .unwrap(),
    ] {
        for path in ["/feedback", "/perf/timeline", "/perf/hotspots"] {
            raw.get(path, None, None).await.unwrap();
        }
        for path in ["/custom", "/file"] {
            raw.get(path, Some(&json!({"directory":"explicit"})), None)
                .await
                .unwrap();
        }
        for path in ["/config", "/config/providers"] {
            raw.get(path, Some(&json!({"workspace":"other"})), None)
                .await
                .unwrap();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_raw_body_reports_timeout_once_after_headers() {
    let mut options = framed_options();
    options.timeout = Some(Duration::from_secs(300));
    let client = fetch_client_with_options(options).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let errors = calls.clone();
    client
        .interceptors()
        .error
        .r#use(Arc::new(move |error, response, request| {
            assert!(matches!(error, SdkError::Timeout));
            assert_eq!(response.unwrap().status(), StatusCode::OK);
            assert!(request.unwrap().uri().path().ends_with("/slow"));
            errors.fetch_add(1, Ordering::Relaxed);
            error
        }));
    let start = tokio::time::Instant::now();
    let mut body = client.get("/slow", None, None).await.unwrap().into_body();
    assert!(body.frame().await.unwrap().is_ok());
    let err = body.frame().await.unwrap().unwrap_err();
    assert!(matches!(
        err.downcast_ref::<SdkError>(),
        Some(SdkError::Timeout)
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(300));
    assert!(body.frame().await.is_none());
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn call_keeps_path_query_and_json_body_independent() {
    for mask in 0..8 {
        let has_path = mask & 1 != 0;
        let query = mask & 2 != 0;
        let body = mask & 4 != 0;
        let mut options = base_options(Arc::new(move |req| {
            Box::pin(async move {
                if req.uri().path() == "/api/v2/sdk/operations/tickets.test" {
                    return Ok(json_response(
                        StatusCode::OK,
                        json!([
                            "POST",
                            if has_path {
                                "/tickets/{project}/{id}"
                            } else {
                                "/tickets"
                            }
                        ]),
                    ));
                }
                assert_eq!(req.headers()["x-codeagent-operation-id"], "tickets.test");
                assert_eq!(
                    req.uri().path(),
                    if has_path {
                        "/api/v2/tickets/a%2Fb/42"
                    } else {
                        "/api/v2/tickets"
                    }
                );
                assert_eq!(
                    req.uri().query(),
                    query.then_some("filter%5Bactive%5D=true&tag=a&tag=b")
                );
                assert_eq!(req.body().as_ref(), if body { &b"null"[..] } else { &[] });
                Ok(json_response(StatusCode::OK, json!(true)))
            })
        }));
        options.request_validator = Some(Arc::new(|req| {
            assert_eq!(
                req.method(),
                Method::POST,
                "discovery invoked a business validator"
            );
            Ok(())
        }));
        let client = v2::create_code_agent_client_data(options).await.unwrap();
        let result: bool = client
            .call(
                "tickets.test",
                codeagent_sdk::CallArgs {
                    path: has_path.then(|| json!({"project":"a/b","id":42})),
                    query: query.then(|| json!({"filter":{"active":true},"tag":["a","b"]})),
                    body: body.then_some(Value::Null),
                },
            )
            .await
            .unwrap();
        assert!(result);
    }
}
