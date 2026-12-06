#[path = "question_routes.rs"]
mod question_routes;
use agent_plugin_http::{ApiError, ApiErrorCode, Json, Method, Path, RequestDirectory, StatusCode};
use axum::{
    Router,
    extract::Request,
    middleware::{self, Next},
    response::IntoResponse,
};
use codeagent_plugin_http_server::{HttpServerPlugin, HttpServerService};
use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::{
    ForwardRoute, SdkHttpAdapterPlugin, conversions,
};
use cordis_plugin_sdk::{FiberHandle, InjectSpec, Plugin, PluginRunContext, Runtime};
use std::{convert::Infallible, io, path::PathBuf};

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
        // 会话模块 v1 更新端点的替身：回显实际生效的权限模式，正文不合法时返回错误信封。
        registrar.register(
            &ctx,
            Method::PATCH,
            "/api/v1/session/{sessionID}",
            |Path(session): Path<String>, Json(body): Json<serde_json::Value>| async move {
                let mode = body.get("permission_mode").cloned();
                match mode {
                    Some(mode) if mode.is_string() => Json(serde_json::json!({
                        "id": session,
                        "directory": "project",
                        "projectID": "project",
                        "title": serde_json::Value::Null,
                        "metadata": {},
                        "time": {"created": 1.0, "updated": 1.0},
                        "permission_mode": mode,
                    }))
                    .into_response(),
                    _ => ApiError::invalid_request(
                        "session.invalid_request",
                        "session update field is not supported",
                    )
                    .into_response(),
                }
            },
        )?;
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
                if uri.query() == Some("scope=locked") {
                    return ApiError::new(
                        StatusCode::CONFLICT,
                        ApiErrorCode::Conflict,
                        "Workspace is locked",
                    )
                    .unwrap()
                    .with_error_code("question.workspace_locked")
                    .with_details(
                        [("workspace".into(), "locked".into())]
                            .into_iter()
                            .collect(),
                    )
                    .into_response();
                }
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

fn forwarding_routes() -> Vec<ForwardRoute> {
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
    let mut custom = lookup.clone();
    custom.path = "/sdk/custom-error";
    custom.request = Some(|_| {
        Box::pin(async {
            Err(
                agent_plugin_http::ApiError::invalid_request("question.custom", "Custom rejection")
                    .into_response(),
            )
        })
    });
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
        custom,
    ]);
    routes
}

pub(super) struct TestHost {
    _runtime: Runtime,
    pub(super) app: Router,
    pub(super) backend: FiberHandle,
    pub(super) adapter: FiberHandle,
    pub(super) host: FiberHandle,
}

impl TestHost {
    pub(super) async fn start() -> Self {
        Self::with_routes(forwarding_routes()).await
    }

    pub(super) async fn with_routes(routes: Vec<ForwardRoute>) -> Self {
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
        let adapter = ctx.plugin(SdkHttpAdapterPlugin, routes).await.unwrap();
        adapter.ready().await.unwrap();

        let http = ctx.get::<HttpServerService>().unwrap();
        // Exercise the actual plugin table without starting the HTTP accept loop.
        let app = http
            .call(|service, _| service.0.clone().with_plugin_routes(Router::new()))
            .unwrap()
            .layer(middleware::from_fn(
                |mut req: Request, next: Next| async move {
                    if !(req.method() == Method::PATCH || req.method() == Method::POST
                        || (req.method() == Method::GET
                            && matches!(
                                req.uri().path(),
                                "/sdk/lookup"
                                    | "/sdk/misconfigured-lookup"
                                    | "/sdk/custom-error"
                                    | "/api/v2/question"
                                    | "/internal/questions/pending"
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
        Self {
            _runtime: runtime,
            app,
            backend,
            adapter,
            host,
        }
    }

    pub(super) async fn stop(self) {
        self.backend.dispose().await.unwrap();
        self.adapter.dispose().await.unwrap();
        self.host.dispose().await.unwrap();
    }
}
