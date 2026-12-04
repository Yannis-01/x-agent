#[path = "support/question_routes.rs"]
mod question_routes;
use agent_plugin_http::{Json, Method, Path, RequestDirectory, StatusCode};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    middleware::{self, Next},
    response::IntoResponse,
};
use codeagent_plugin_http_server::{HttpServerPlugin, HttpServerService};
use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::{
    ForwardRoute, SdkHttpAdapterPlugin, conversions,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io, path::PathBuf};
use tower::ServiceExt;

#[derive(Clone)]
struct Caller(&'static str);

struct Answers;
impl Plugin for Answers {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.answers"
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<HttpServerService>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        registrar.register(
            &ctx,
            Method::GET,
            "/internal/items/{item}",
            |Path(item): Path<String>,
             caller: axum::Extension<Caller>,
             uri: axum::extract::OriginalUri| async move {
                assert_eq!(item, "q /?#");
                assert_eq!(uri.query(), Some("workspace=x"));
                caller.0.0
            },
        )?;
        registrar.register(
            &ctx,
            Method::GET,
            "/internal/search/{term}",
            |Path(term): Path<String>,
             uri: axum::extract::OriginalUri,
             headers: axum::http::HeaderMap,
             body: String| async move {
                assert_eq!(term, "a/b?c#d");
                assert_eq!(uri.query(), Some("filter=yes&filter=id"));
                assert!(body.is_empty());
                assert!(!headers.contains_key("content-type"));
                "found"
            },
        )?;
        registrar.register(
            &ctx,
            Method::GET,
            "/internal/questions/pending",
            |uri: axum::extract::OriginalUri, body: String| async move {
                assert!(body.is_empty());
                if uri.query() == Some("scope=empty") {
                    return StatusCode::NO_CONTENT.into_response();
                }
                if uri.query() == Some("chunk=first") {
                    return (
                        StatusCode::PARTIAL_CONTENT,
                        [("content-range", "bytes 0-2/10")],
                        "abc",
                    )
                        .into_response();
                }
                let mut result = Json(serde_json::json!({"pending":[]})).into_response();
                if let Some(query) = uri.query() {
                    result
                        .headers_mut()
                        .insert("x-test-target-query", query.parse().unwrap());
                }
                result
            },
        )?;
        registrar.register(
            &ctx,
            Method::DELETE,
            "/internal/questions/{ticket}",
            |Path(ticket): Path<String>, uri: axum::extract::OriginalUri, body: String| async move {
                assert!(uri.query().is_none());
                assert!(body.is_empty());
                match ticket.as_str() {
                    "completed" => StatusCode::NO_CONTENT.into_response(),
                    "reset" => StatusCode::RESET_CONTENT.into_response(),
                    "q 42" => (
                        StatusCode::CREATED,
                        Json(serde_json::json!({"rejected":false})),
                    )
                        .into_response(),
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            },
        )?;
        registrar.register(
            &ctx,
            Method::PUT,
            "/internal/questions/{ticket}/answers",
            |Path(ticket): Path<String>,
             dir: RequestDirectory,
             uri: axum::extract::OriginalUri,
             Json(body): Json<serde_json::Value>| async move {
                assert_eq!(ticket, "q 42");
                assert_eq!(uri.query(), Some("scope=main%26x"));
                assert_eq!(dir.as_path(), std::path::Path::new("project"));
                assert_eq!(
                    body,
                    serde_json::json!({"directory":"project","choices":[["yes"]]})
                );
                Json(serde_json::json!({"accepted":true}))
            },
        )
    }
}

#[tokio::test]
async fn authorized_entry_dispatches_to_the_live_target_without_a_listener_round_trip() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let host = ctx
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap()).unwrap(),
            (),
        )
        .await
        .unwrap();
    let backend = ctx.plugin(Answers, ()).await.unwrap();
    backend.ready().await.unwrap();
    let cycle = ForwardRoute::alias(Method::POST, "/loop", Method::POST, "/loop");
    let dynamic = ForwardRoute::alias(
        Method::POST,
        "/sdk/items/{id}",
        Method::GET,
        "/internal/items/{id}",
    )
    .inherit_extension::<Caller>();
    let mut search = ForwardRoute::alias(
        Method::POST,
        "/sdk/search/{id}",
        Method::GET,
        "/internal/search/{term}",
    );
    search.request = Some(|req| {
        use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json::{
            TargetRequest, request_to,
        };
        use std::collections::BTreeMap;
        request_to(
            req,
            |id: String,
             query: BTreeMap<String, String>,
             body: core_wire::requests::question::QuestionReplyBody| TargetRequest {
                path: [("term", query["term"].clone())].into(),
                query: [("filter", body.answers[0][0].clone()), ("filter", id)],
                body: None::<()>,
            },
        )
    });
    let mut lookup = ForwardRoute::alias(
        Method::GET,
        "/sdk/lookup",
        Method::GET,
        "/internal/search/{term}",
    );
    lookup.request = Some(|req| {
        use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::json::{
            TargetRequest, request_from,
        };
        #[derive(serde::Deserialize)]
        struct Lookup {
            term: String,
        }
        request_from(
            req,
            |axum::extract::Query(q): axum::extract::Query<Lookup>| TargetRequest {
                path: [("term", q.term)].into(),
                query: [("filter", "yes"), ("filter", "id")],
                body: None::<()>,
            },
        )
    });
    let mut misconfigured_lookup = lookup.clone();
    misconfigured_lookup.path = "/sdk/misconfigured-lookup";
    misconfigured_lookup.target_path = "/internal/search/{wrong_name}";
    let mut routes = conversions::routes();
    assert!(
        routes
            .iter()
            .all(|r| !r.path.starts_with("/api/v2/question")
                && !r.path.starts_with("/examples/question"))
    );
    routes.extend(question_routes::routes());
    routes.extend([
        ForwardRoute::alias(
            Method::POST,
            "/sdk/raw-questions",
            Method::GET,
            "/internal/questions/pending",
        ),
        cycle,
        dynamic,
        search,
        lookup,
        misconfigured_lookup,
    ]);
    let adapter = ctx.plugin(SdkHttpAdapterPlugin, routes).await.unwrap();
    adapter.ready().await.unwrap();

    let http = ctx.get::<HttpServerService>().unwrap();
    // Exercise the actual plugin table without starting the HTTP accept loop.
    let app = http
        .call(|service, _| service.0.clone().with_plugin_routes(Router::new()))
        .unwrap()
        .layer(middleware::from_fn(
            |mut req: Request, next: Next| async move {
                if !(req.method() == Method::POST
                    || (req.method() == Method::GET
                        && matches!(
                            req.uri().path(),
                            "/sdk/lookup" | "/sdk/misconfigured-lookup" | "/api/v2/question"
                        )))
                    || !req.headers().contains_key("authorization")
                {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                req.extensions_mut().insert(Caller("alice"));
                RequestDirectory::insert(
                    req.extensions_mut(),
                    Some(PathBuf::from("project")),
                    None,
                );
                next.run(req).await
            },
        ));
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
    let missing_list = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v2/question?workspace=empty")
                .header("authorization", "Bearer test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_list.status(), StatusCode::BAD_GATEWAY);
    let get_lookup = |uri| {
        app.clone().oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", "Bearer test")
                .body(Body::empty())
                .unwrap(),
        )
    };
    assert_eq!(
        get_lookup("/sdk/lookup?term=").await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get_lookup("/sdk/misconfigured-lookup?term=value")
            .await
            .unwrap()
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let lookup = get_lookup("/sdk/lookup?term=a%2Fb%3Fc%23d").await.unwrap();
    assert_eq!(lookup.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(lookup.into_body(), 64).await.unwrap()[..],
        b"found"
    );
    let call = |uri, authorized| {
        let mut req = Request::builder().method(Method::POST).uri(uri);
        if authorized {
            req = req.header("authorization", "Bearer test");
        }
        app.clone().oneshot(
            req.header("content-type", "application/json")
                .body(Body::from(r#"{"answers":[["yes"]]}"#))
                .unwrap(),
        )
    };
    assert_eq!(
        call(
            "/api/v2/question/q%2042/reply?workspace=main%26x&directory=project",
            false
        )
        .await
        .unwrap()
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let search = call("/sdk/search/id?term=a%2Fb%3Fc%23d", true)
        .await
        .unwrap();
    assert_eq!(search.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(search.into_body(), 64).await.unwrap()[..],
        b"found"
    );
    let response = call("/sdk/items/q%20%2F%3F%23?workspace=x", true)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(response.into_body(), 64).await.unwrap()[..],
        b"alice"
    );
    let res = call(
        "/api/v2/question/q%2042/reply?workspace=main%26x&directory=project",
        true,
    )
    .await
    .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(&to_bytes(res.into_body(), 64).await.unwrap()[..], b"true");
    assert_eq!(
        call("/loop", true).await.unwrap().status(),
        StatusCode::LOOP_DETECTED
    );
    backend.dispose().await.unwrap();
    assert_eq!(
        call(
            "/api/v2/question/q%2042/reply?workspace=main%26x&directory=project",
            true
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
    adapter.dispose().await.unwrap();
    assert_eq!(
        call("/loop", true).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    host.dispose().await.unwrap();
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
    assert_eq!(result.status(), StatusCode::GATEWAY_TIMEOUT);
}
