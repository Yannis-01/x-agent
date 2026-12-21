//! 问答 HTTP 协议层的内部回归。

use super::{QuestionListQuery, QuestionRoutes};
use agent_plugin_http::Query;
use axum::{extract::Extension, http::StatusCode};
use cordis_plugin_sdk::Runtime;
use core_runtime_services::http_server::RequestPrincipal;

/// 组合根不再持有问答服务句柄；插件路由在服务缺席时必须沿用原来的 503 语义，
/// 而不是把“没有问题”当成空列表返回。
#[tokio::test]
async fn a_missing_question_service_answers_unavailable() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let routes = QuestionRoutes {
        context: runtime.context(),
    };

    let response = routes
        .list(
            Some(Extension(RequestPrincipal::Launcher)),
            Query(QuestionListQuery {
                directory: None,
                workspace: None,
            }),
        )
        .await;

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("body is JSON");
    assert_eq!(
        body["error"]["error_code"],
        serde_json::json!("unavailable")
    );
}
