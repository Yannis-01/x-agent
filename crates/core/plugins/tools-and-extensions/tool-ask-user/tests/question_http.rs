//! 通过真实插件路由核对问答接口的身份边界、归属校验与提交终态。

use codeagent_plugin_tool_ask_user::{
    AskUserQuestionConfig, AskUserQuestionToolPlugin, PendingQuestion, PendingQuestionStore,
    Question, QuestionDecision, QuestionOption,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{FiberState, Runtime, ServiceVisibility};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::oneshot;
use tower::ServiceExt;

const DEADLINE: Duration = Duration::from_secs(10);

/// 启动真实 HTTP 服务与真实问答插件，返回可直接调用的路由。
async fn start() -> (Runtime, axum::Router, PendingQuestionStore) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            codeagent_plugin_http_server::HttpServerPlugin::bind(
                "127.0.0.1:0".parse().expect("loopback address"),
            )
            .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    let store = PendingQuestionStore::new();
    let config = AskUserQuestionConfig {
        store: store.clone(),
        origin: codeagent_plugin_tool_ask_user::QuestionOrigin {
            directory: "/work".to_owned(),
            owner_id: "local-user".to_owned(),
        },
        ..AskUserQuestionConfig::default()
    };
    let plugin = context
        .plugin(AskUserQuestionToolPlugin, config)
        .await
        .expect("ask-user plugin");
    plugin.ready().await.expect("ask-user plugin ready");
    assert_eq!(plugin.state().state, FiberState::Active);
    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(axum::Router::new());
    (runtime, router, store)
}

/// 登记一条已经向客户端公开的提问，并返回等待方的终态接收端。
fn register(
    store: &PendingQuestionStore,
    id: &str,
    owner: &str,
) -> oneshot::Receiver<QuestionDecision> {
    let registered = store
        .register(PendingQuestion {
            id: id.to_owned(),
            session_id: "s1".to_owned(),
            directory: "/work".to_owned(),
            owner_id: owner.to_owned(),
            questions: vec![Question {
                question: "继续吗？".to_owned(),
                header: "确认".to_owned(),
                options: vec![QuestionOption {
                    label: "继续".to_owned(),
                    description: String::new(),
                    preview: None,
                }],
                multi_select: None,
                preview: None,
            }],
            tool: None,
            agent: None,
            turn_id: None,
        })
        .expect("register the pending question");
    assert!(store.mark_recorded(id));
    registered.decision
}

/// 发送一次路由请求；`principal` 为 `None` 时模拟没有宿主鉴别结果的请求。
async fn request(
    router: &axum::Router,
    method: axum::http::Method,
    path: &str,
    principal: Option<RequestPrincipal>,
    body: Option<Value>,
) -> axum::response::Response {
    let mut builder = axum::http::Request::builder().method(method).uri(path);
    if body.is_some() {
        builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(axum::body::Body::empty, |value| {
        axum::body::Body::from(value.to_string())
    });
    let mut request = builder.body(body).expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    tokio::time::timeout(DEADLINE, router.clone().oneshot(request))
        .await
        .expect("route answers within the deadline")
        .expect("route answers")
}

async fn body_json(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

fn cache_control(response: &axum::response::Response) -> Option<&str> {
    response
        .headers()
        .get(axum::http::header::CACHE_CONTROL)
        .and_then(|value| value.to_str().ok())
}

#[tokio::test]
async fn question_routes_reject_requests_without_a_principal() {
    let (_runtime, router, _store) = start().await;

    for path in ["/api/v1/question", "/api/v2/question"] {
        let response = request(&router, axum::http::Method::GET, path, None, None).await;
        assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
        assert_eq!(
            body_json(response).await["error"]["code"],
            json!("unauthorized")
        );
    }

    for path in [
        "/api/v1/question/missing/reply",
        "/api/v2/question/missing/reply",
        "/api/v1/question/missing/reject",
        "/api/v2/question/missing/reject",
    ] {
        let response = request(
            &router,
            axum::http::Method::POST,
            path,
            None,
            Some(json!({"answers": [["ok"]]})),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn launcher_and_devices_keep_the_old_question_semantics() {
    let (_runtime, router, store) = start().await;
    let decision = register(&store, "q1", "local-user");

    // 启动器读取挂起列表，响应带 no-store。
    let response = request(
        &router,
        axum::http::Method::GET,
        "/api/v1/question",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(cache_control(&response), Some("no-store"));
    let list = body_json(response).await;
    assert_eq!(list.as_array().expect("array body").len(), 1);
    assert_eq!(list[0]["id"], json!("q1"));
    assert_eq!(list[0]["sessionID"], json!("s1"));

    // 旧实现允许任何通过读写作用域校验的设备访问问答接口，不要求是常驻客户端。
    let response = request(
        &router,
        axum::http::Method::GET,
        "/api/v2/question",
        Some(RequestPrincipal::Device {
            owner_id: "local-user".to_owned(),
        }),
        None,
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(
        body_json(response)
            .await
            .as_array()
            .expect("array body")
            .len(),
        1
    );

    // 其他用户的设备看不到 local-user 的卡片。
    let response = request(
        &router,
        axum::http::Method::GET,
        "/api/v1/question",
        Some(RequestPrincipal::Device {
            owner_id: "other-user".to_owned(),
        }),
        None,
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(body_json(response).await, json!([]));

    // 归属校验同样覆盖拒绝接口：不是自己的提问返回 404。
    let response = request(
        &router,
        axum::http::Method::POST,
        "/api/v1/question/q1/reject",
        Some(RequestPrincipal::Device {
            owner_id: "other-user".to_owned(),
        }),
        None,
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    assert_eq!(
        body_json(response).await["error"]["error_code"],
        json!("question.not_found")
    );

    // 答案数量不匹配返回 400 validation，提问仍然挂着。
    let response = request(
        &router,
        axum::http::Method::POST,
        "/api/v1/question/q1/reply",
        Some(RequestPrincipal::Launcher),
        Some(json!({"answers": []})),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(
        body_json(response).await["error"]["error_code"],
        json!("validation")
    );
    assert_eq!(store.len(), 1);

    // 启动器拒绝：200 true，等待方收到终态，挂起表清空。
    let response = request(
        &router,
        axum::http::Method::POST,
        "/api/v1/question/q1/reject",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(cache_control(&response), Some("no-store"));
    assert_eq!(body_json(response).await, json!(true));
    assert!(matches!(
        decision.await,
        Ok(QuestionDecision::Rejected { .. })
    ));
    assert!(store.is_empty());

    // 终态后重复提交返回 404。
    let response = request(
        &router,
        axum::http::Method::POST,
        "/api/v1/question/q1/reject",
        Some(RequestPrincipal::Launcher),
        None,
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn reply_settles_the_waiting_tool() {
    let (_runtime, router, store) = start().await;
    let decision = register(&store, "q2", "local-user");

    let response = request(
        &router,
        axum::http::Method::POST,
        "/api/v2/question/q2/reply",
        Some(RequestPrincipal::Launcher),
        Some(json!({"answers": [["继续"]]})),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(body_json(response).await, json!(true));
    assert!(matches!(
        decision.await,
        Ok(QuestionDecision::Replied { .. })
    ));
    assert!(store.is_empty());
}

/// 客户端答复时带上自己看到的会话目录；提问登记的目录必须与它相同才能通过归属校验。
///
/// 这是 TUI 实际发出的请求形态。工具登记提问时用的是运行时冻结进调用的会话目录，
/// 与这里登记的值相同；按别的目录提交则被当作别的目录下的提问而返回 404。
#[tokio::test]
async fn a_reply_scoped_to_the_session_directory_settles_its_question() {
    let (_runtime, router, store) = start().await;
    let registered = store
        .register(PendingQuestion {
            id: "q-session-dir".to_owned(),
            session_id: "s1".to_owned(),
            directory: "C:\\Users\\me\\project".to_owned(),
            owner_id: "local-user".to_owned(),
            questions: vec![Question {
                question: "继续吗？".to_owned(),
                header: "确认".to_owned(),
                options: vec![QuestionOption {
                    label: "继续".to_owned(),
                    description: String::new(),
                    preview: None,
                }],
                multi_select: None,
                preview: None,
            }],
            tool: None,
            agent: None,
            turn_id: None,
        })
        .expect("register the pending question");
    assert!(store.mark_recorded("q-session-dir"));

    // 服务进程目录（装配目录）与提问无关：按它收敛时看不到这条提问。
    let response = request(
        &router,
        axum::http::Method::POST,
        "/api/v2/question/q-session-dir/reply?directory=%2Fwork",
        Some(RequestPrincipal::Launcher),
        Some(json!({"answers": [["继续"]]})),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    assert_eq!(store.len(), 1);

    // 会话目录与登记值一致：答复被接受，等待方收到答复。
    let response = request(
        &router,
        axum::http::Method::POST,
        "/api/v2/question/q-session-dir/reply?directory=C%3A%5CUsers%5Cme%5Cproject",
        Some(RequestPrincipal::Launcher),
        Some(json!({"answers": [["继续"]]})),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(body_json(response).await, json!(true));
    assert!(matches!(
        registered.decision.await,
        Ok(QuestionDecision::Replied { .. })
    ));
    assert!(store.is_empty());
}
