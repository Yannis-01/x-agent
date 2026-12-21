//! 注册表缺席时，任务接口仍返回迁移前的 503 响应。

use super::HttpState;
use agent_plugin_http::Query;
use axum::http::StatusCode;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::task::TaskListQuery;

fn query() -> Query<TaskListQuery> {
    Query(TaskListQuery {
        session_id: None,
        status: None,
    })
}

#[tokio::test]
async fn an_absent_registry_is_reported_as_unavailable() {
    let state = HttpState::new(None);
    let responses = [
        state.list(Some(RequestPrincipal::Launcher), query()).await,
        state
            .get_task(Some(RequestPrincipal::Launcher), "task-1".to_owned())
            .await,
        state
            .cancel(Some(RequestPrincipal::Launcher), "task-1".to_owned())
            .await,
    ];
    for response in responses {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read the response body");
        let body: serde_json::Value = serde_json::from_slice(&body).expect("body is JSON");
        assert_eq!(body["error"]["code"], "service_unavailable");
        assert_eq!(body["error"]["message"], "task registry is unavailable");
    }
}
