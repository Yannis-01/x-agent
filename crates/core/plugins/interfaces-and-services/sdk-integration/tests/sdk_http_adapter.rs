#[path = "support/http_adapter_host.rs"]
mod http_adapter_host;
use agent_plugin_http::{Json, Method, Path, StatusCode};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    response::{IntoResponse, Response},
};
use http_adapter_host::TestHost;
use std::io;
use tower::ServiceExt;

async fn assert_sdk_error(
    response: axum::response::Response,
    status: StatusCode,
    code: &str,
    reason: &str,
) {
    assert_eq!(response.status(), status);
    assert_eq!(
        response.headers()["content-type"],
        "application/json; charset=utf-8"
    );
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(envelope["error"]["code"], code);
    assert_eq!(envelope["error"]["error_code"], reason);
    assert!(
        envelope["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty())
    );
}

async fn get(app: &Router, uri: &str) -> Response {
    app.clone()
        .oneshot(
            Request::get(uri)
                .header("authorization", "Bearer test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn post(app: &Router, uri: &str, authorized: bool) -> Response {
    let mut request = Request::post(uri).header("content-type", "application/json");
    if authorized {
        request = request.header("authorization", "Bearer test");
    }
    app.clone()
        .oneshot(
            request
                .body(Body::from(r#"{"answers":[["yes"]]}"#))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn authorized_entry_dispatches_to_the_live_target_without_a_listener_round_trip() {
    let fixture = TestHost::start().await;
    let app = &fixture.app;
    for (method, uri, expected, target_query) in [
        (
            Method::POST,
            "/examples/question/q%2042/reject",
            "false",
            None,
        ),
        (Method::GET, "/api/v2/question", "[]", None),
        (
            Method::POST,
            "/api/v2/question/completed/reject",
            "true",
            None,
        ),
        (Method::POST, "/api/v2/question/reset/reject", "true", None),
        (
            Method::GET,
            "/api/v2/question?workspace=",
            "[]",
            Some("scope="),
        ),
        (
            Method::GET,
            "/api/v2/question?directory=project&workspace=main",
            "[]",
            Some("scope=main&directory=project"),
        ),
        (
            Method::POST,
            "/api/v2/question/q%2042/reject",
            "false",
            None,
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("authorization", "Bearer test")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert_eq!(
            response
                .headers()
                .get("x-test-target-query")
                .map(|value| value.to_str().unwrap()),
            target_query,
            "{uri}"
        );
        assert_eq!(
            &to_bytes(response.into_body(), 64).await.unwrap()[..],
            expected.as_bytes(),
            "{uri}"
        );
    }
    let raw = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/sdk/raw-questions?chunk=first")
                .header("authorization", "Bearer test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(raw.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(raw.headers()["content-range"], "bytes 0-2/10");
    assert_eq!(&to_bytes(raw.into_body(), 3).await.unwrap()[..], b"abc");
    let lookup = get(app, "/sdk/lookup?term=a%2Fb%3Fc%23d").await;
    assert_eq!(lookup.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(lookup.into_body(), 64).await.unwrap()[..],
        b"found"
    );
    assert_eq!(
        post(
            app,
            "/api/v2/question/q%2042/reply?workspace=main%26x&directory=project",
            false
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let search = post(app, "/sdk/search/id?term=a%2Fb%3Fc%23d", true).await;
    assert_eq!(search.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(search.into_body(), 64).await.unwrap()[..],
        b"found"
    );
    let response = post(app, "/sdk/items/q%20%2F%3F%23?workspace=x", true).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(response.into_body(), 64).await.unwrap()[..],
        b"alice"
    );
    let res = post(
        app,
        "/api/v2/question/q%2042/reply?workspace=main%26x&directory=project",
        true,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(&to_bytes(res.into_body(), 64).await.unwrap()[..], b"true");
    fixture.stop().await;
}

#[tokio::test]
async fn adapter_errors_use_sdk_envelopes() {
    let fixture = TestHost::start().await;
    let app = &fixture.app;
    let missing_list = get(app, "/api/v2/question?workspace=empty").await;
    assert_sdk_error(
        missing_list,
        StatusCode::BAD_GATEWAY,
        "server_error",
        "http_adapter.invalid_target_response",
    )
    .await;
    assert_sdk_error(
        get(app, "/sdk/custom-error").await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "question.custom",
    )
    .await;
    for uri in ["/sdk/lookup", "/sdk/lookup?term="] {
        assert_sdk_error(
            get(app, uri).await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "http_adapter.invalid_request",
        )
        .await;
    }
    assert_sdk_error(
        get(app, "/sdk/misconfigured-lookup?term=value").await,
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "http_adapter.mapping_failed",
    )
    .await;
    for (body, media, status, reason) in [
        (
            "{}",
            "application/json",
            StatusCode::BAD_REQUEST,
            "permission.invalid_request",
        ),
        (
            "{}",
            "text/plain",
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "http.unsupported_media_type",
        ),
    ] {
        let rejected = app
            .clone()
            .oneshot(
                Request::post("/api/v2/question/not-forwarded/reply")
                    .header("authorization", "Bearer test")
                    .header("content-type", media)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_sdk_error(rejected, status, "invalid_request", reason).await;
    }
    assert_sdk_error(
        post(app, "/loop", true).await,
        StatusCode::LOOP_DETECTED,
        "server_error",
        "http_adapter.forwarding_loop",
    )
    .await;
    fixture.stop().await;
}

#[tokio::test]
async fn target_api_error_is_identical_directly_and_via_sdk_route() {
    let fixture = TestHost::start().await;
    let direct = get(&fixture.app, "/internal/questions/pending?scope=locked").await;
    let forwarded = get(&fixture.app, "/api/v2/question?workspace=locked").await;
    assert_eq!(direct.status(), StatusCode::CONFLICT);
    assert_eq!(forwarded.status(), direct.status());
    assert_eq!(forwarded.headers(), direct.headers());
    let expected = to_bytes(direct.into_body(), 4096).await.unwrap();
    let actual = to_bytes(forwarded.into_body(), 4096).await.unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&actual).unwrap(),
        serde_json::json!({
            "error": {
                "code": "conflict",
                "error_code": "question.workspace_locked",
                "message": "Workspace is locked",
                "details": {"workspace": "locked"}
            }
        })
    );
    fixture.stop().await;
}

#[tokio::test]
async fn target_errors_pass_through_and_unmounted_routes_return_not_found() {
    let fixture = TestHost::start().await;
    let app = &fixture.app;
    let from_target = post(app, "/api/v2/question/unknown/reject", true).await;
    assert_eq!(from_target.status(), StatusCode::NOT_FOUND);
    assert!(
        to_bytes(from_target.into_body(), 64)
            .await
            .unwrap()
            .is_empty()
    );
    fixture.backend.dispose().await.unwrap();
    assert_eq!(
        post(
            app,
            "/api/v2/question/q%2042/reply?workspace=main%26x&directory=project",
            true
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    fixture.adapter.dispose().await.unwrap();
    assert_eq!(
        post(app, "/loop", true).await.status(),
        StatusCode::NOT_FOUND
    );
    fixture.host.dispose().await.unwrap();
}

#[tokio::test]
async fn typed_response_mapping_preserves_status_and_rejects_malformed_plugin_data() {
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json;

    let response = (StatusCode::CREATED, Json(vec![1_u32, 2])).into_response();
    let mapped = json::response(response, |values: Vec<u32>| values.len()).await;
    assert_eq!(mapped.status(), StatusCode::CREATED);
    assert_eq!(&to_bytes(mapped.into_body(), 64).await.unwrap()[..], b"2");

    let response = Json("invalid").into_response();
    let mapped = json::response(response, |values: Vec<u32>| values.len()).await;
    assert_eq!(mapped.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn large_json_mapping_keeps_business_headers_and_discards_old_body_metadata() {
    use axum::http::{HeaderValue, header};
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json;
    let length = 3 * 1024 * 1024;
    let mut response = (StatusCode::CREATED, Json("x".repeat(length))).into_response();
    let headers = response.headers_mut();
    headers.insert(header::LOCATION, HeaderValue::from_static("/receipt/42"));
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    headers.append(header::SET_COOKIE, HeaderValue::from_static("a=1"));
    headers.append(header::SET_COOKIE, HeaderValue::from_static("b=2"));
    headers.insert(header::ETAG, HeaderValue::from_static("\"original\""));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length + 2));
    let mapped = json::response(response, |v: String| v.len()).await;
    assert_eq!(mapped.status(), StatusCode::CREATED);
    assert_eq!(mapped.headers()[header::LOCATION], "/receipt/42");
    assert_eq!(mapped.headers()[header::RETRY_AFTER], "5");
    assert_eq!(
        mapped.headers().get_all(header::SET_COOKIE).iter().count(),
        2
    );
    assert!(!mapped.headers().contains_key(header::ETAG));
    assert!(!mapped.headers().contains_key(header::CONTENT_LENGTH));
    assert_eq!(
        to_bytes(mapped.into_body(), 64).await.unwrap().as_ref(),
        length.to_string().as_bytes()
    );
}

#[tokio::test]
async fn mappings_extract_only_the_declared_path_query_and_body() {
    use axum::extract::{FromRequest, Query};
    use axum::routing::any;
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json::{
        TargetRequest, request_from,
    };

    #[derive(serde::Deserialize)]
    struct Filter {
        n: u32,
    }

    // Run each extractor through Axum routing so path captures exist on the request.
    async fn check<I, M>(path: &str, uri: &str, body: Option<&str>, map: fn(I) -> u32)
    where
        I: FromRequest<(), M> + Send + 'static,
        M: 'static,
    {
        let app = Router::new().route(
            path,
            any(move |req: Request| async move {
                match request_from(req, move |input| TargetRequest {
                    path: Default::default(),
                    query: (),
                    body: Some(map(input)),
                })
                .await
                {
                    Ok(req) => req.into_body().into_response(),
                    Err(response) => response,
                }
            }),
        );
        let mut request = Request::builder().uri(uri);
        if body.is_some() {
            request = request
                .method(Method::POST)
                .header("content-type", "application/json");
        }
        let response = app
            .oneshot(
                request
                    .body(Body::from(body.unwrap_or_default().to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert_eq!(
            &to_bytes(response.into_body(), 64).await.unwrap()[..],
            b"7",
            "{uri}"
        );
    }

    check("/a", "/a", None, |()| 7).await;
    check("/a/{id}", "/a/7", None, |Path(p): Path<u32>| p).await;
    check("/a", "/a?n=7", None, |Query(q): Query<Filter>| q.n).await;
    check("/a", "/a", Some("7"), |Json(b): Json<u32>| b).await;
    check(
        "/a/{id}",
        "/a/3?n=4",
        None,
        |(Path(p), Query(q)): (Path<u32>, Query<Filter>)| p + q.n,
    )
    .await;
    check(
        "/a/{id}",
        "/a/3",
        Some("4"),
        |(Path(p), Json(b)): (Path<u32>, Json<u32>)| p + b,
    )
    .await;
    check(
        "/a",
        "/a?n=3",
        Some("4"),
        |(Query(q), Json(b)): (Query<Filter>, Json<u32>)| q.n + b,
    )
    .await;
    check(
        "/a/{id}",
        "/a/1?n=2",
        Some("4"),
        |(Path(p), Query(q), Json(b)): (Path<u32>, Query<Filter>, Json<u32>)| p + q.n + b,
    )
    .await;
}

#[tokio::test]
async fn remapping_a_request_removes_body_metadata_and_preserves_caller_headers() {
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json::{
        TargetRequest, request_from,
    };
    for include_body in [false, true] {
        let old_headers = [
            "content-length",
            "content-encoding",
            "transfer-encoding",
            "trailer",
            "content-digest",
            "repr-digest",
            "content-md5",
            "digest",
            "content-range",
            "content-language",
            "content-location",
        ];
        let mut request = Request::builder()
            .header("content-type", "text/plain")
            .header("authorization", "Bearer test")
            .header("if-match", "v1");
        for name in old_headers {
            request = request.header(name, "1");
        }
        let req = request_from(request.body(Body::from("1")).unwrap(), move |()| {
            TargetRequest {
                path: Default::default(),
                query: (),
                body: include_body.then_some(42),
            }
        })
        .await
        .unwrap();
        for name in old_headers {
            assert!(!req.headers().contains_key(name), "{name}");
        }
        assert_eq!(req.headers()["authorization"], "Bearer test");
        assert_eq!(req.headers()["if-match"], "v1");
        assert_eq!(
            req.headers()
                .get("content-type")
                .map(|v| v.to_str().unwrap()),
            include_body.then_some("application/json")
        );
        assert_eq!(
            &to_bytes(req.into_body(), 32).await.unwrap()[..],
            if include_body { &b"42"[..] } else { b"" }
        );
    }
}

#[tokio::test]
async fn json_mapping_enforces_byte_limit_and_deadline_on_streamed_bodies() {
    use axum::{body::Bytes, response::Response};
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json::{
        ResponseLimits, response_with_limits,
    };
    use futures_util::stream;
    use std::time::Duration;
    let limits = ResponseLimits {
        max_bytes: 2,
        read_timeout: Duration::from_secs(1),
    };
    let json_response = |body| {
        Response::builder()
            .header("content-type", "application/json")
            .body(body)
            .unwrap()
    };
    for (chunk_count, status) in [(2, StatusCode::OK), (3, StatusCode::BAD_GATEWAY)] {
        let chunks = (0..chunk_count).map(|_| Ok::<_, io::Error>(Bytes::from_static(b"1")));
        let result = response_with_limits(
            json_response(Body::from_stream(stream::iter(chunks))),
            |n: u32| n,
            limits,
        )
        .await;
        assert_eq!(result.status(), status);
    }
    let stalled = Body::from_stream(stream::pending::<Result<Bytes, io::Error>>());
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        response_with_limits(
            json_response(stalled),
            |n: u32| n,
            ResponseLimits {
                read_timeout: Duration::from_millis(10),
                ..limits
            },
        ),
    )
    .await
    .unwrap();
    assert_sdk_error(
        result,
        StatusCode::GATEWAY_TIMEOUT,
        "gateway_timeout",
        "http_adapter.gateway_timeout",
    )
    .await;
}

#[tokio::test]
async fn custom_rejections_keep_conflict_range_and_sdk_envelopes() {
    use axum::{
        extract::FromRequestParts,
        http::{header, request::Parts},
        response::Response,
    };
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json::{
        TargetRequest, request_from,
    };

    const ENVELOPE: &str = r#"{"error":{"code":"invalid_request","error_code":"question.custom","message":"Choose another option","details":{"field":"option"}}}"#;
    struct Rejected;
    impl FromRequestParts<()> for Rejected {
        type Rejection = Response;
        async fn from_request_parts(parts: &mut Parts, _: &()) -> Result<Self, Response> {
            Err(match parts.uri.path() {
                "/text" => (StatusCode::UNPROCESSABLE_ENTITY, "Invalid choice").into_response(),
                "/empty" => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
                "/trailers" => {
                    use http_body_util::{BodyExt, Full};
                    let mut trailers = axum::http::HeaderMap::new();
                    trailers.insert("x-check", "complete".parse().unwrap());
                    let body = Full::new(axum::body::Bytes::from_static(ENVELOPE.as_bytes()))
                        .with_trailers(async move { Some(Ok(trailers)) });
                    Response::builder()
                        .status(StatusCode::UNPROCESSABLE_ENTITY)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::TRAILER, "x-check")
                        .body(Body::new(body))
                        .unwrap()
                }
                "/busy" => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::RETRY_AFTER, "1")],
                )
                    .into_response(),
                "/unsupported" => agent_plugin_http::ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    agent_plugin_http::ApiErrorCode::ServerOnlyUnsupported,
                    "Only supported on the server",
                )
                .unwrap()
                .with_error_code("question.unsupported")
                .into_response(),
                "/replaced-body" => agent_plugin_http::ApiError::invalid_request(
                    "question.custom",
                    "Choose another option",
                )
                .into_response()
                .map(|_| Body::from("invalid choice")),
                "/duplicate" => (
                    StatusCode::BAD_REQUEST,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"error":{"code":"invalid_request","message":"first","message":"last"}}"#,
                )
                    .into_response(),
                "/conflict" => StatusCode::CONFLICT.into_response(),
                "/range" => (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [
                        (header::CONTENT_RANGE, "bytes */128"),
                        (header::CONTENT_LENGTH, "0"),
                    ],
                )
                    .into_response(),
                "/outer-array" => (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!([
                        {"code":"invalid_request","message":"origin"}
                    ])),
                )
                    .into_response(),
                "/inner-array" => (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error":["invalid_request",null,"origin",null]
                    })),
                )
                    .into_response(),
                "/malformed" => (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": {"message": "missing code"}})),
                )
                    .into_response(),
                _ => (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
                    ENVELOPE,
                )
                    .into_response(),
            })
        }
    }
    let reject = |path| async move {
        request_from(
            Request::get(path).body(Body::empty()).unwrap(),
            |_: Rejected| TargetRequest::empty(),
        )
        .await
        .unwrap_err()
    };
    assert_sdk_error(
        reject("/conflict").await,
        StatusCode::CONFLICT,
        "conflict",
        "http_adapter.conflict",
    )
    .await;
    let busy = reject("/busy").await;
    assert_eq!(busy.headers()[header::RETRY_AFTER], "1");
    assert_sdk_error(
        busy,
        StatusCode::SERVICE_UNAVAILABLE,
        "service_unavailable",
        "http_adapter.unavailable",
    )
    .await;
    assert_sdk_error(
        reject("/unsupported").await,
        StatusCode::SERVICE_UNAVAILABLE,
        "server_only_unsupported",
        "question.unsupported",
    )
    .await;
    assert_sdk_error(
        reject("/duplicate").await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "http_adapter.invalid_request",
    )
    .await;
    let range = reject("/range").await;
    assert_eq!(range.headers()[header::CONTENT_RANGE], "bytes */128");
    assert_ne!(
        range
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some("0")
    );
    assert_sdk_error(
        range,
        StatusCode::RANGE_NOT_SATISFIABLE,
        "invalid_request",
        "http_adapter.invalid_request",
    )
    .await;
    for path in [
        "/malformed",
        "/outer-array",
        "/inner-array",
        "/replaced-body",
    ] {
        assert_sdk_error(
            reject(path).await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "http_adapter.invalid_request",
        )
        .await;
    }
    for path in ["/text", "/empty"] {
        assert_sdk_error(
            reject(path).await,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "http_adapter.invalid_request",
        )
        .await;
    }
    let response = reject("/trailers").await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(response.headers()[header::TRAILER], "x-check");
    let collected = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap();
    assert_eq!(collected.trailers().unwrap()["x-check"], "complete");
    assert_eq!(collected.to_bytes().as_ref(), ENVELOPE.as_bytes());
    let app = Router::new().route("/trailers", axum::routing::get(move || reject("/trailers")));
    assert_http1_trailer(app).await;
    let custom = reject("/custom").await;
    assert_eq!(custom.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        to_bytes(custom.into_body(), 4096).await.unwrap().as_ref(),
        ENVELOPE.as_bytes()
    );
}

async fn assert_http1_trailer(app: Router) {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let response = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(b"GET /trailers HTTP/1.1\r\nHost: localhost\r\nTE: trailers\r\nConnection: TE, close\r\n\r\n").await.unwrap();
        let mut wire = String::new();
        client.read_to_string(&mut wire).await.unwrap();
        wire
    }).await.unwrap();
    server.abort();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 422"));
    assert!(
        body.ends_with("\r\n0\r\nx-check: complete\r\n\r\n"),
        "{response}"
    );
}

#[tokio::test]
async fn unreadable_json_body_returns_the_same_sdk_error_directly_and_during_mapping() {
    use axum::{body::Bytes, routing::post};
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json::{
        TargetRequest, request_from,
    };

    let direct = post(|_: Json<u32>| async { StatusCode::OK });
    let adapted = post(|req: Request| async move {
        request_from(req, |_: Json<u32>| TargetRequest::empty())
            .await
            .unwrap_err()
    });
    for route in [direct, adapted] {
        let uri = "/api/v2/question";
        let stream = futures_util::stream::iter([
            Ok(Bytes::from_static(b"1")),
            Err(io::Error::other("test read failure")),
        ]);
        let req = Request::post(uri)
            .header("content-type", "application/json")
            .body(Body::from_stream(stream))
            .unwrap();
        let res = Router::new().route(uri, route).oneshot(req).await.unwrap();
        assert_sdk_error(
            res,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "permission.invalid_request",
        )
        .await;
    }
}

#[tokio::test]
async fn encoded_mapper_errors_preserve_the_wire_representation() {
    use axum::{body::Bytes, extract::FromRequest, http::header};
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json::{
        TargetRequest, request_from,
    };
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    struct Reject;
    impl FromRequest<()> for Reject {
        type Rejection = Response;
        async fn from_request(req: Request, _: &()) -> Result<Self, Response> {
            let (parts, body) = req.into_parts();
            let mut res = Response::new(body);
            *res.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
            *res.headers_mut() = parts.headers;
            Err(res)
        }
    }

    fn gzip(input: &[u8]) -> Bytes {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(input).unwrap();
        encoder.finish().unwrap().into()
    }
    let reject = |encodings: &[&str], bytes: Bytes| {
        let mut req = Request::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, bytes.len());
        for encoding in encodings {
            req = req.header(header::CONTENT_ENCODING, *encoding);
        }
        request_from(req.body(Body::from(bytes)).unwrap(), |_: Reject| {
            TargetRequest::empty()
        })
    };
    let envelope = br#"{"error":{"code":"invalid_request","error_code":"question.custom","message":"Invalid choice","details":{"field":"option"}}}"#;
    for (encodings, wire) in [
        (vec!["GZip"], gzip(envelope)),
        (vec!["example"], Bytes::from_static(b"opaque")),
        (vec!["gzip", "example"], Bytes::from_static(b"stacked")),
        (vec!["gzip, example"], Bytes::from_static(b"stacked")),
    ] {
        let res = reject(&encodings, wire.clone()).await.unwrap_err();
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            res.headers()
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .collect::<Vec<_>>(),
            encodings
        );
        assert_eq!(
            res.headers()[header::CONTENT_LENGTH],
            wire.len().to_string()
        );
        assert_eq!(to_bytes(res.into_body(), 4096).await.unwrap(), wire);
    }

    let mut oversized = envelope.to_vec();
    oversized.resize(16 * 1024 * 1024 + 1, b' ');
    for wire in [
        Bytes::from_static(b"broken gzip"),
        gzip(b"{}"),
        gzip(&oversized),
    ] {
        let res = reject(&["gzip"], wire).await.unwrap_err();
        assert!(!res.headers().contains_key(header::CONTENT_ENCODING));
        assert_sdk_error(
            res,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            "http_adapter.invalid_request",
        )
        .await;
    }
}

#[tokio::test]
async fn streaming_mapper_errors_send_headers_before_trailers() {
    use axum::http::{HeaderMap, header};
    use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::{
        ForwardRoute,
        json::{TargetRequest, request_from},
    };
    use http_body_util::{BodyExt, Full};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
        sync::Notify,
    };

    static RELEASE: Notify = Notify::const_new();
    const ENVELOPE: &str = r#"{"error":{"code":"service_unavailable","message":"Try later"}}"#;
    fn busy() -> Response {
        let body =
            Full::new(axum::body::Bytes::from_static(ENVELOPE.as_bytes())).with_trailers(async {
                RELEASE.notified().await;
                let mut trailers = HeaderMap::new();
                trailers.insert("x-check", "complete".parse().unwrap());
                Some(Ok(trailers))
            });
        Response::builder()
            .status(503)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::RETRY_AFTER, "7")
            .header(header::TRAILER, "x-check")
            .body(Body::new(body))
            .unwrap()
    }
    struct Rejected;
    impl axum::extract::FromRequest<()> for Rejected {
        type Rejection = Response;
        async fn from_request(_: Request, _: &()) -> Result<Self, Response> {
            Err(busy())
        }
    }
    let route = |path| {
        ForwardRoute::alias(
            Method::POST,
            path,
            Method::GET,
            "/internal/questions/pending",
        )
    };
    let mut early = route("/sdk/early").stream_sdk_errors();
    early.request = Some(|req| request_from(req, |_: Rejected| TargetRequest::empty()));
    let mut mapped = route("/sdk/mapped").stream_sdk_errors();
    mapped.response = Some(|res| {
        Box::pin(async move {
            assert!(res.status().is_success());
            busy()
        })
    });
    let fixture = TestHost::with_routes(vec![early, mapped]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = fixture.app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for path in ["/sdk/early", "/sdk/mapped"] {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let mut client=BufReader::new(TcpStream::connect(addr).await.unwrap());
            client.get_mut().write_all(format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer test\r\nTE: trailers\r\nConnection: TE, close\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
            let mut headers=String::new();
            while !headers.ends_with("\r\n\r\n") { assert_ne!(client.read_line(&mut headers).await.unwrap(),0); }
            assert!(headers.starts_with("HTTP/1.1 503"));
            assert!(headers.to_ascii_lowercase().contains("\r\nretry-after: 7\r\n"));
            RELEASE.notify_one();
            let mut body=String::new();
            client.read_to_string(&mut body).await.unwrap();
            assert!(body.contains(ENVELOPE));
            assert!(body.ends_with("\r\n0\r\nx-check: complete\r\n\r\n"));
        }).await.expect("headers must arrive before the client releases the trailers");
    }
    server.abort();
    fixture.stop().await;
}

/// `session.update`：v2 地址转给会话模块的 v1 端点，正文原样传递，
/// 响应符合 v2 的会话定义并保留实际生效的权限模式；v1 的错误信封原样返回。
#[tokio::test]
async fn session_update_forwards_to_the_session_module() {
    let host = TestHost::start().await;
    let session = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
    let path = format!("/api/v2/session/{session}");
    let updated = host
        .app
        .clone()
        .oneshot(
            Request::patch(&path)
                .header("authorization", "Bearer test")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "permission_mode": "plan" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    let body = to_bytes(updated.into_body(), 4096).await.unwrap();
    let session_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(session_json["id"], session, "{session_json}");
    assert_eq!(session_json["permission_mode"], "plan", "{session_json}");
    assert_eq!(session_json["directory"], "project", "{session_json}");

    let rejected = host
        .app
        .clone()
        .oneshot(
            Request::patch(&path)
                .header("authorization", "Bearer test")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "permission_mode": 1 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_sdk_error(
        rejected,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "session.invalid_request",
    )
    .await;
    host.stop().await;
}