//! Workflow REST 路由的集成测试：7 条操作的形状与状态码。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use codeagent_plugin_execution_plans::workflow::api::http::router;
use codeagent_plugin_execution_plans::workflow::api::service::WorkflowService;
use codeagent_plugin_execution_plans::workflow::execution::admission::Quota;
use codeagent_plugin_execution_plans::workflow::execution::sandbox::{
    AgentDispatcher, AgentRequest, CallerIdentity,
};
use codeagent_plugin_execution_plans::workflow::runs::acceptance::{
    RegistrationRequest, RunEventSink, TaskRegistrar,
};
use serde_json::{Map, Value, json};
use tower::ServiceExt;
use workflow_contracts::{DiscoveryRoot, WorkflowSource};

const SCRIPT: &str = "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\nlog('hello')\nconst value = await agent('a')\nreturn value";

struct FakeRegistrar {
    sessions: Arc<Mutex<Vec<Option<String>>>>,
}

impl FakeRegistrar {
    fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl TaskRegistrar for FakeRegistrar {
    fn register(&self, request: &RegistrationRequest) -> Result<String, String> {
        self.sessions
            .lock()
            .unwrap()
            .push(request.session_id.clone());
        Ok("task-1".to_owned())
    }
}

struct FakeSink;

impl RunEventSink for FakeSink {
    fn run_started(&self, _run_id: &str, _name: &str, _task_id: &str) {}
}

struct FakeDispatcher {
    callers: Arc<Mutex<Vec<Option<CallerIdentity>>>>,
}

impl FakeDispatcher {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            callers: Arc::new(Mutex::new(Vec::new())),
        })
    }
}

impl AgentDispatcher for FakeDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        self.callers.lock().unwrap().push(request.caller.clone());
        Ok(Value::String(request.prompt))
    }
}

/// 内置工作流的脚本替身：按 `schema` 生成满足必填字段的结果，无 `schema` 时返回文本。
struct StructuredDispatcher;

impl AgentDispatcher for StructuredDispatcher {
    fn dispatch(&self, request: AgentRequest) -> Result<Value, String> {
        Ok(match request.options.get("schema") {
            Some(schema) => satisfy_schema(schema),
            None => Value::String("ok".to_owned()),
        })
    }
}

/// 按 workflow 的最小 schema 子集生成一个通过校验的返回值。
fn satisfy_schema(schema: &Value) -> Value {
    match schema.get("type").and_then(Value::as_str) {
        Some("object") => {
            let mut object = Map::new();
            let required = schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            for key in required {
                let property = schema
                    .get("properties")
                    .and_then(|properties| properties.get(key));
                let kind = property
                    .and_then(|property| property.get("type"))
                    .and_then(Value::as_str);
                let value = match (key, kind) {
                    ("tasks", Some("array")) => json!(["task"]),
                    ("risks", Some("array")) => json!(["risk"]),
                    ("ready" | "supported", Some("boolean")) => Value::Bool(true),
                    _ => property.map(satisfy_schema).unwrap_or(Value::Null),
                };
                object.insert(key.to_owned(), value);
            }
            Value::Object(object)
        }
        Some("array") => Value::Array(Vec::new()),
        Some("string") => Value::String("ok".to_owned()),
        Some("number" | "integer") => Value::from(0),
        Some("boolean") => Value::Bool(false),
        _ => Value::Null,
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("codeagent-wf-http-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn app(dir: &Path) -> Router {
    app_with_sessions(dir, Arc::new(Mutex::new(Vec::new())))
}

fn app_with_sessions(dir: &Path, sessions: Arc<Mutex<Vec<Option<String>>>>) -> Router {
    app_with_parts(dir, sessions, FakeDispatcher::new())
}

fn app_with_parts(
    dir: &Path,
    sessions: Arc<Mutex<Vec<Option<String>>>>,
    dispatcher: Arc<FakeDispatcher>,
) -> Router {
    router(workflow_service(dir, sessions, dispatcher))
}

fn workflow_service(
    dir: &Path,
    sessions: Arc<Mutex<Vec<Option<String>>>>,
    dispatcher: Arc<FakeDispatcher>,
) -> Arc<WorkflowService> {
    let registrar = FakeRegistrar { sessions };
    let service = WorkflowService::new(
        dir,
        vec![DiscoveryRoot::new(WorkflowSource::Project, dir)],
        Arc::new(registrar),
        Arc::new(FakeSink),
        dispatcher,
        Quota::default(),
        None,
    );
    Arc::new(service)
}

async fn body(response: axum::response::Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("read body");
    let value: Value = serde_json::from_slice(&bytes).expect("json body");
    (status, value)
}

async fn get(router: &Router, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("request");
    body(router.clone().oneshot(request).await.expect("response")).await
}

async fn post(router: &Router, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .body(Body::empty())
        .expect("request");
    body(router.clone().oneshot(request).await.expect("response")).await
}

async fn post_json(router: &Router, uri: &str, payload: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(payload.to_string()))
        .expect("request");
    body(router.clone().oneshot(request).await.expect("response")).await
}

/// 从列表里取最近一次运行的标识（运行响应按冻结契约不带 runId）。
async fn latest_run_id(router: &Router) -> String {
    for _ in 0..1000 {
        let (_, list) = get(router, "/workflow/list").await;
        if let Some(run_id) = list["runs"][0]["runId"].as_str() {
            return run_id.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no run appeared in the list");
}

/// 通过已登记的 HTTP 路由启动命名工作流，并等到运行到达终态。
async fn run_workflow_to_terminal(
    router: &Router,
    name: &str,
    args: Value,
    session: &str,
) -> Value {
    let (status, response) = post_json(
        router,
        &format!("/api/v2/workflow/{name}/run"),
        json!({ "session_id": session, "args": args.to_string() }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["status"], "running", "{response}");
    assert_eq!(response["workflowName"], name, "{response}");

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (status, list) = get(router, "/api/v2/workflow/list").await;
            assert_eq!(status, StatusCode::OK, "{list}");
            let run_id = list["runs"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|run| run["workflowName"] == name)
                .and_then(|run| run["runId"].as_str());
            if let Some(run_id) = run_id {
                let (status, detail) = get(router, &format!("/api/v2/workflow/{run_id}")).await;
                assert_eq!(status, StatusCode::OK, "{detail}");
                if detail["status"] == "completed" || detail["status"] == "failed" {
                    return detail;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the workflow run reached a terminal state")
}

#[test]
fn templates_and_list_shapes() {
    let dir = TempDir::new();
    fs::write(dir.path().join("demo.js"), SCRIPT).expect("write script");
    let router = app(dir.path());
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let (status, value) = get(&router, "/workflow/templates").await;
        assert_eq!(status, StatusCode::OK);
        let workflows = value["workflows"].as_array().expect("templates");
        let demo = workflows
            .iter()
            .find(|template| template["name"] == "demo")
            .expect("demo template");
        assert_eq!(demo["source"], "project");
        assert_eq!(demo["isHidden"], false);

        let (status, value) = get(&router, "/workflow/list").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["runs"], json!([]));
    });
}

#[test]
fn run_returns_running_and_detail_reaches_completed() {
    let dir = TempDir::new();
    fs::write(dir.path().join("demo.js"), SCRIPT).expect("write script");
    let router = app(dir.path());
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let (status, value) = post_json(
            &router,
            "/workflow/demo/run",
            json!({ "session_id": "session-1" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["status"], "running");
        assert_eq!(value["workflowName"], "demo");
        assert_eq!(value["session_id"], "session-1");
        assert_eq!(
            value.as_object().map(|object| object.len()),
            Some(4),
            "the frozen response has exactly four fields"
        );

        let run_id = latest_run_id(&router).await;
        let mut last = Value::Null;
        for _ in 0..1000 {
            let (_, detail) = get(&router, &format!("/workflow/{run_id}")).await;
            if detail["status"] == "completed" {
                last = detail;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(last["status"], "completed");
        assert_eq!(last["workflowName"], "demo");
        assert_eq!(last["agentCount"].as_f64(), Some(1.0));
        assert_eq!(last["logs"][0], "hello");
        assert_eq!(last["result"], "a");
        assert_eq!(last["phases"][0]["title"], "执行");
        assert!(
            last["scriptPath"]
                .as_str()
                .expect("script path")
                .ends_with("script.js")
        );
        assert!(
            last["timestamp"]
                .as_str()
                .expect("timestamp")
                .ends_with('Z')
        );
        assert!(last["startTime"].as_f64().is_some());
        let progress = last["workflowProgress"].as_array().expect("progress array");
        assert!(
            progress
                .iter()
                .any(|entry| entry["kind"] == "phase" && entry["title"] == "执行")
        );
        assert!(progress.iter().any(|entry| entry["kind"] == "agent"));

        let (status, list) = get(&router, "/workflow/list").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["runs"][0]["status"], "completed");
        assert!(
            list["runs"][0]["scriptPath"]
                .as_str()
                .expect("script path")
                .ends_with("script.js")
        );
        assert!(
            list["runs"][0]["timestamp"]
                .as_str()
                .expect("timestamp")
                .ends_with('Z')
        );
        assert!(list["runs"][0]["startTime"].as_f64().is_some());
    });
}

#[test]
fn run_requires_a_non_empty_session() {
    let dir = TempDir::new();
    fs::write(dir.path().join("demo.js"), SCRIPT).expect("write script");
    let router = app(dir.path());
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let (status, value) =
            post_json(&router, "/workflow/demo/run", json!({ "session_id": "" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["error"]["code"], "invalid_request");
        assert_eq!(value["error"]["error_code"], "workflow.invalid_request");
        // 反序列化拒绝返回的是纯文本正文，这里只看状态码。
        let request = Request::builder()
            .method("POST")
            .uri("/workflow/demo/run")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .expect("request");
        let response = router.clone().oneshot(request).await.expect("response");
        assert!(
            response.status().is_client_error(),
            "a missing session is rejected"
        );
    });
}

#[test]
fn control_on_completed_run_is_conflict() {
    let dir = TempDir::new();
    fs::write(dir.path().join("demo.js"), SCRIPT).expect("write script");
    let router = app(dir.path());
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let _ = post_json(
            &router,
            "/workflow/demo/run",
            json!({ "session_id": "session-1" }),
        )
        .await;
        let run_id = latest_run_id(&router).await;
        for _ in 0..1000 {
            let (_, detail) = get(&router, &format!("/workflow/{run_id}")).await;
            if detail["status"] == "completed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (status, value) = post(&router, &format!("/workflow/{run_id}/abort")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value["error"]["code"], "conflict");
        assert_eq!(value["error"]["error_code"], "workflow.conflict");
        let (status, value) = post(&router, &format!("/workflow/{run_id}/agents/a/skip")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value["error"]["code"], "conflict");
        assert_eq!(value["error"]["error_code"], "workflow.conflict");
        let (status, value) = post(&router, &format!("/workflow/{run_id}/agents/a/retry")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value["error"]["code"], "conflict");
        assert_eq!(value["error"]["error_code"], "workflow.conflict");
    });
}

#[test]
fn run_injects_args_into_the_script() {
    let dir = TempDir::new();
    fs::write(
        dir.path().join("args.js"),
        "export const meta = { name: 'args', description: '参数', phases: [{ title: '执行' }] }\nreturn args.x",
    )
    .expect("write script");
    let router = app(dir.path());
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let (status, _) = post_json(
            &router,
            "/workflow/args/run",
            json!({ "session_id": "session-1", "args": "{\"x\": 9}" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let run_id = latest_run_id(&router).await;
        for _ in 0..1000 {
            let (_, detail) = get(&router, &format!("/workflow/{run_id}")).await;
            if detail["status"] == "completed" {
                assert_eq!(detail["result"], 9);
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the workflow did not complete");
    });
}

#[test]
fn run_passes_the_session_to_task_registration() {
    let dir = TempDir::new();
    fs::write(dir.path().join("demo.js"), SCRIPT).expect("write script");
    let sessions = Arc::new(Mutex::new(Vec::new()));
    let router = app_with_sessions(dir.path(), sessions.clone());
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let (status, _) = post_json(
            &router,
            "/workflow/demo/run",
            json!({ "session_id": "session-9" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        for _ in 0..1000 {
            if sessions
                .lock()
                .unwrap()
                .iter()
                .any(|session| session.as_deref() == Some("session-9"))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the session never reached task registration");
    });
}

#[test]
fn http_run_propagates_the_caller_to_subagent_dispatch() {
    let dir = TempDir::new();
    fs::write(dir.path().join("demo.js"), SCRIPT).expect("write script");
    let dispatcher = FakeDispatcher::new();
    let router = app_with_parts(
        dir.path(),
        Arc::new(Mutex::new(Vec::new())),
        dispatcher.clone(),
    );
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let (status, _) = post_json(
            &router,
            "/workflow/demo/run",
            json!({ "session_id": "session-7" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let run_id = latest_run_id(&router).await;
        for _ in 0..1000 {
            let (_, detail) = get(&router, &format!("/workflow/{run_id}")).await;
            if detail["status"] == "completed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let callers = dispatcher.callers.lock().unwrap();
        assert!(
            callers.iter().any(|caller| {
                caller.as_ref().is_some_and(|caller| {
                    caller.session_id == "session-7" && caller.agent_id == "session-7"
                })
            }),
            "the caller identity never reached subagent dispatch"
        );
    });
}

#[test]
fn timestamps_are_utc_rfc3339() {
    use codeagent_plugin_execution_plans::workflow::api::http::format_timestamp;
    assert_eq!(format_timestamp(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_timestamp(1_700_000_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(format_timestamp(1_704_067_200_000), "2024-01-01T00:00:00Z");
}

#[test]
fn missing_run_is_not_found() {
    let dir = TempDir::new();
    let router = app(dir.path());
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let (status, value) = get(&router, "/workflow/missing").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value["error"]["code"], "not_found");
        assert_eq!(value["error"]["error_code"], "workflow.not_found");
        let (status, _) = post(&router, "/workflow/missing/abort").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = post_json(
            &router,
            "/workflow/unknown/run",
            json!({ "session_id": "session-1" }),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    });
}

/// 注册入口使用插件的路径提取器，独立 router 的测试覆盖不到这条链路。
#[tokio::test]
async fn registered_workflow_paths_reach_the_service_with_camel_case_captures() {
    use agent_plugin_http::HttpRegistrar;
    use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
    use std::{convert::Infallible, io};

    struct Routes(HttpRegistrar, Arc<WorkflowService>);

    impl Plugin for Routes {
        type Config = ();
        type Input = ();
        type PrepareError = Infallible;
        type ApplyError = io::Error;

        fn name(&self) -> &str {
            "test.workflow.routes"
        }
        fn prepare(&self, _: ()) -> Result<(), Infallible> {
            Ok(())
        }
        fn inject(&self, _: &()) -> InjectSpec {
            InjectSpec::none()
        }
        async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
            codeagent_plugin_execution_plans::workflow::api::http::register(
                &ctx,
                &self.0,
                self.1.clone(),
            )
        }
    }

    let dir = TempDir::new();
    let service = workflow_service(dir.path(), Default::default(), FakeDispatcher::new());
    let routes = Arc::new(Mutex::new(Router::new()));
    let target = routes.clone();
    let registrar = HttpRegistrar::new(move |_, _, _, route| {
        let mut router = target.lock().unwrap();
        *router = std::mem::take(&mut *router).merge(route);
        Ok(())
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let plugin = runtime
        .context()
        .plugin(Routes(registrar, service), ())
        .await
        .unwrap();
    plugin.ready().await.unwrap();
    let router = routes.lock().unwrap().clone();

    // 未知工作流应由服务返回 404，捕获名不匹配会提前触发参数错误。
    let results = [
        post_json(
            &router,
            "/api/v2/workflow/unknown/run",
            json!({"session_id": "s1"}),
        )
        .await,
        get(&router, "/api/v2/workflow/missing").await,
        post(&router, "/api/v2/workflow/missing/abort").await,
        post(&router, "/api/v2/workflow/missing/agents/a/skip").await,
        post(&router, "/api/v2/workflow/missing/agents/a/retry").await,
    ];
    for (status, body) in results {
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }
}

/// 端到端：通过插件实际登记的 `/api/v2` 路由查询两个内置工作流，并运行到完成。
#[tokio::test]
async fn builtin_workflows_are_listed_and_executed_through_registered_http_routes() {
    use agent_plugin_http::HttpRegistrar;
    use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime};
    use std::{convert::Infallible, io};

    struct Routes(HttpRegistrar, Arc<WorkflowService>);

    impl Plugin for Routes {
        type Config = ();
        type Input = ();
        type PrepareError = Infallible;
        type ApplyError = io::Error;

        fn name(&self) -> &str {
            "test.workflow.builtin.routes"
        }
        fn prepare(&self, _: ()) -> Result<(), Infallible> {
            Ok(())
        }
        fn inject(&self, _: &()) -> InjectSpec {
            InjectSpec::none()
        }
        async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
            codeagent_plugin_execution_plans::workflow::api::http::register(
                &ctx,
                &self.0,
                self.1.clone(),
            )
        }
    }

    let dir = TempDir::new();
    let service = Arc::new(WorkflowService::new(
        dir.path(),
        Vec::new(),
        Arc::new(FakeRegistrar {
            sessions: Arc::new(Mutex::new(Vec::new())),
        }),
        Arc::new(FakeSink),
        Arc::new(StructuredDispatcher),
        Quota::default(),
        None,
    ));
    let routes = Arc::new(Mutex::new(Router::new()));
    let target = routes.clone();
    let registrar = HttpRegistrar::new(move |_, _, _, route| {
        let mut router = target.lock().unwrap();
        *router = std::mem::take(&mut *router).merge(route);
        Ok(())
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let plugin = runtime
        .context()
        .plugin(Routes(registrar, Arc::clone(&service)), ())
        .await
        .unwrap();
    plugin.ready().await.unwrap();
    let router = routes.lock().unwrap().clone();

    let (status, templates) = get(&router, "/api/v2/workflow/templates").await;
    assert_eq!(status, StatusCode::OK, "{templates}");
    let workflows = templates["workflows"].as_array().expect("template list");
    for name in ["large-refactor", "deep-verification"] {
        let template = workflows
            .iter()
            .find(|template| template["name"] == name)
            .unwrap_or_else(|| panic!("missing builtin workflow {name}"));
        assert_eq!(template["source"], "bundled", "{template}");
        assert_eq!(template["isHidden"], false, "{template}");
        assert!(
            template["description"]
                .as_str()
                .is_some_and(|description| !description.is_empty()),
            "{template}"
        );
    }

    let large = run_workflow_to_terminal(
        &router,
        "large-refactor",
        json!({"request": "e2e smoke refactor", "cwd": "."}),
        "session-large",
    )
    .await;
    assert_eq!(large["status"], "completed", "{large}");
    assert_eq!(large["workflowName"], "large-refactor", "{large}");
    assert_eq!(large["agentCount"].as_f64(), Some(5.0), "{large}");
    assert_eq!(large["result"]["ready"], true, "{large}");
    assert_eq!(large["result"]["needsRepair"], false, "{large}");

    let deep = run_workflow_to_terminal(
        &router,
        "deep-verification",
        json!({"target": "crate", "claim": "the change is safe"}),
        "session-deep",
    )
    .await;
    assert_eq!(deep["status"], "completed", "{deep}");
    assert_eq!(deep["workflowName"], "deep-verification", "{deep}");
    assert_eq!(deep["agentCount"].as_f64(), Some(8.0), "{deep}");
    assert_eq!(deep["result"]["verdict"]["supported"], true, "{deep}");
}
