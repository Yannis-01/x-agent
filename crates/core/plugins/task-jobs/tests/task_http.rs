//! 通过真实插件路由验证任务接口的身份边界、归属行为与错误语义。

use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{Method, StatusCode},
    response::Response,
};
use codeagent_plugin_http_server::HttpServerPlugin;
use codeagent_plugin_task_jobs::plugin::jobs::{
    TaskJobsPlugin, TaskJobsPluginConfig, TaskJobsService,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Context, Runtime, ServiceVisibility};
use core_contracts::SessionId;
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::Value;
use std::{path::Path, sync::Arc, time::Duration};
use task_jobs_contracts::{JobKind, JobSpec, OutputMode, Termination};
use tower::ServiceExt;

struct Fixture {
    _runtime: Runtime,
    context: Context,
    router: Router,
    _directory: tempfile::TempDir,
}

fn config(dir: &Path) -> TaskJobsPluginConfig {
    let events: task_jobs_contracts::JobEvents = Arc::new(|_| {});
    TaskJobsPluginConfig {
        activity: Default::default(),
        enabled: true,
        max_running_per_session: 8,
        output_limit: 1024,
        termination_grace: Duration::from_millis(100),
        output_root: dir.to_path_buf(),
        events,
    }
}

fn job(owner: &str) -> JobSpec {
    JobSpec {
        kind: JobKind::Managed,
        label: "http job".to_owned(),
        owner: SessionId::new(owner),
        parent_session_id: None,
        owning_turn: None,
        tool_call: None,
        attributes: Default::default(),
        is_resume: false,
        foreground: false,
        task_id: None,
        termination: Termination::CancelClosure,
        cancel: Some(Arc::new(|_| {})),
        output: OutputMode::None,
        output_limit: None,
        liveness: Default::default(),
    }
}

/// 启动真实 HTTP 服务与任务插件，返回只包含插件路由的路由器。
async fn start() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address"))
                .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    let plugin = context
        .plugin(TaskJobsPlugin, config(directory.path()))
        .await
        .expect("task jobs plugin");
    plugin.ready().await.expect("task jobs plugin ready");
    let router = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published")
        .0
        .clone()
        .with_plugin_routes(Router::new());
    Fixture {
        _runtime: runtime,
        context,
        router,
        _directory: directory,
    }
}

/// 只启动 HTTP 服务并声明任务路由，不挂载任务插件。
async fn start_without_task_plugin() -> (Runtime, Router) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let http = context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address"))
                .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    let service = context
        .reflect()
        .get::<HttpServerService>(ServiceVisibility::Published)
        .expect("HTTP service lookup")
        .expect("HTTP service published");
    service
        .declare_routes(codeagent_plugin_task_jobs::HTTP_ROUTES)
        .expect("declare task routes");
    let router = service.0.clone().with_plugin_routes(Router::new());
    (runtime, router)
}

fn start_job(context: &Context, owner: &str) -> String {
    context
        .get::<TaskJobsService>()
        .expect("task jobs service")
        .call(|jobs, _| jobs.registry().start(job(owner), Box::new(|_| Ok(()))))
        .expect("call the task jobs service")
        .expect("start the job")
        .as_str()
        .to_owned()
}

async fn request(
    router: &Router,
    method: Method,
    path: &str,
    principal: Option<RequestPrincipal>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .expect("valid request");
    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
    }
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("route answers");
    let status = response.status();
    (status, body_json(response).await)
}

async fn body_json(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

fn device() -> RequestPrincipal {
    RequestPrincipal::Device {
        owner_id: "local-user".to_owned(),
    }
}

#[tokio::test]
async fn task_routes_require_an_authenticated_identity() {
    let fixture = start().await;
    let id = start_job(&fixture.context, "session-anonymous");
    let paths = [
        ("/api/v2/task".to_owned(), Method::GET),
        (format!("/api/v2/task/{id}"), Method::GET),
        (format!("/api/v2/task/{id}/cancel"), Method::POST),
    ];
    for (path, method) in paths {
        let (status, body) = request(&fixture.router, method, &path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert_eq!(body["error"]["code"], "unauthorized", "{body}");
        assert_eq!(body["error"]["error_code"], "auth.invalid_request");
        assert_eq!(
            body["error"]["message"], "Missing authentication token",
            "{body}"
        );
    }
}

#[tokio::test]
async fn unmounted_task_routes_report_the_registry_as_unavailable() {
    let (_runtime, router) = start_without_task_plugin().await;

    let (status, body) = request(
        &router,
        Method::GET,
        "/api/v2/task",
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["error_code"], "unavailable", "{body}");
    assert_eq!(
        body["error"]["message"], "task registry is unavailable",
        "{body}"
    );

    let (status, body) = request(
        &router,
        Method::POST,
        "/api/v2/task/task-1/cancel",
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["error_code"], "unavailable", "{body}");
}

#[tokio::test]
async fn the_launcher_lists_reads_and_cancels_tasks() {
    let fixture = start().await;
    let id = start_job(&fixture.context, "session-launcher");

    let (status, listed) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/task",
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(
        listed
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == id)),
        "{listed}"
    );

    let (status, detail) = request(
        &fixture.router,
        Method::GET,
        &format!("/api/v2/task/{id}"),
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["id"], id);
    assert_eq!(detail["status"], "running");

    let (status, cancelled) = request(
        &fixture.router,
        Method::POST,
        &format!("/api/v2/task/{id}/cancel"),
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["status"], "cancelled");

    let (status, detail) = request(
        &fixture.router,
        Method::GET,
        &format!("/api/v2/task/{id}"),
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["status"], "cancelled");

    // 已终态任务的取消保持幂等。
    let (status, again) = request(
        &fixture.router,
        Method::POST,
        &format!("/api/v2/task/{id}/cancel"),
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["status"], "cancelled");
}

#[tokio::test]
async fn device_tokens_read_and_cancel_without_an_owner_restriction() {
    let fixture = start().await;
    let owner = "session-owned-by-another-user";
    let id = start_job(&fixture.context, owner);

    // 与迁移前一致：设备身份不做按所有者的过滤，可以读取任意会话的任务。
    let (status, listed) =
        request(&fixture.router, Method::GET, "/api/v2/task", Some(device())).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(
        listed
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == id)),
        "{listed}"
    );

    let (status, filtered) = request(
        &fixture.router,
        Method::GET,
        &format!("/api/v2/task?session_id={owner}"),
        Some(device()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert!(
        filtered
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == id)),
        "{filtered}"
    );

    // 设备身份同样可以取消任意会话的任务。
    let (status, cancelled) = request(
        &fixture.router,
        Method::POST,
        &format!("/api/v2/task/{id}/cancel"),
        Some(device()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["status"], "cancelled");
}

#[tokio::test]
async fn invalid_list_query_is_a_validation_error() {
    let fixture = start().await;
    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/task?status=bogus",
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request", "{body}");
    let issue = &body["error"]["details"]["validation_errors"][0];
    assert_eq!(issue["path"][0], "status", "{body}");
    assert_eq!(issue["message"], "Invalid option", "{body}");
    assert!(issue["expected"].as_array().is_some_and(|v| !v.is_empty()));
}

#[tokio::test]
async fn unknown_tasks_are_not_found() {
    let fixture = start().await;

    let (status, body) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/task/missing",
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert_eq!(body["error"]["error_code"], "task.not_found");
    assert_eq!(body["error"]["message"], "Task not found", "{body}");

    let (status, body) = request(
        &fixture.router,
        Method::POST,
        "/api/v2/task/missing/cancel",
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert_eq!(body["error"]["error_code"], "task.not_found");
    assert_eq!(body["error"]["message"], "Task not found", "{body}");
}

#[tokio::test]
async fn list_status_filter_uses_the_wire_status() {
    let fixture = start().await;
    let running = start_job(&fixture.context, "session-filter-running");
    let cancelled = start_job(&fixture.context, "session-filter-cancelled");
    let (status, _) = request(
        &fixture.router,
        Method::POST,
        &format!("/api/v2/task/{cancelled}/cancel"),
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, listed) = request(
        &fixture.router,
        Method::GET,
        "/api/v2/task?status=cancelled",
        Some(RequestPrincipal::Launcher),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let ids: Vec<&str> = listed
        .as_array()
        .expect("task list is an array")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(ids, vec![cancelled.as_str()], "{listed}");
    assert!(!ids.contains(&running.as_str()), "{listed}");
}
