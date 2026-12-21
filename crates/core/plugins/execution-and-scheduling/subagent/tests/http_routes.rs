//! 两条子代理恢复 REST：注册表、鉴权与跨会话拒绝。
//!
//! 装配用真实插件与真实 Cordis 运行时，宿主服务用契约层替身；HTTP 服务器是
//! [`support::fake_http`] 的替身，它记录每次注册的 `(method, path)` 与路由器，用例因此既能核对
//! 路由表，也能用 `oneshot` 真的打一次请求——提取器、处理器与错误信封都走生产路径。
//!
//! 只断言本任务的行为：路由表恰好两条、每条各注册一次；缺 `RequestPrincipal` 一律 401；
//! 设备身份在无法定域的路由上 403；恢复路由把不属于父会话的标识放进
//! `rejectedAgentIds` 且响应不带 `statusPayload`；代次退役后 503。

mod support;

use std::io;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Context, FiberHandle, PreparedPlugin, Runtime, ServiceVisibility};
use core_runtime_services::http_server::RequestPrincipal;
use fs_contracts::FileSystemService;
use serde_json::{Value, json};
use subagent_contracts::SubagentService;
use tempfile::TempDir;
use tool_execution_contracts::ToolAuthority;
use tower::ServiceExt;

use codeagent_plugin_subagent::{GateSettings, SubagentConfig, SubagentPlugin};

use support::cordis::Provides;
use support::fake_http::{FakeHttpServer, http_service};
use support::fake_services::{
    DiskFileStore, FakeAgentRuntime, FakeCatalog, FakeSession, FakeToolRuntime,
    agent_runtime_service, catalogue_service, session_service, tool_runtime_service,
};
use support::fake_task_jobs::FakeTaskJobs;
use task_jobs_contracts::services::TaskJobsService;

/// 两条恢复路由的路径模板；顺序与设计路由表一致。
const ROUTES: [(&str, &str); 2] = [
    (
        "GET",
        "/api/v2/session/{session_id}/subagent-recovery/candidates",
    ),
    ("POST", "/api/v2/session/{session_id}/subagent-recovery"),
];

/// 一次装配：宿主替身、HTTP 服务器替身与被挂载的插件。
struct HttpHarness {
    /// HTTP 服务器替身：记录注册项，并按模板交出路由器。
    http: FakeHttpServer,
    /// 代理运行时替身：恢复用例不依赖它的脚本，装配只要求它在位。
    agent: FakeAgentRuntime,
    /// 会话替身：默认把所有标识都当成已登记；用例可脚本化“父会话不存在”。
    session: FakeSession,
    /// 临时目录：派发台账落在它下面。
    directory: TempDir,
    /// Cordis 运行时；必须在整个用例里存活，因此只持有、不读取。
    _runtime: Option<Runtime>,
    /// 已挂载插件的代次句柄；`dispose` 用它退役这一代。
    fiber: Option<FiberHandle>,
    /// 发布后的服务槽。
    service: Option<Arc<SubagentService>>,
}

impl HttpHarness {
    /// 准备替身与临时目录；此时还没有 Cordis 运行时。
    fn new() -> Self {
        let directory = TempDir::new().expect("a temporary directory is available");
        let session = FakeSession::with_data_root(directory.path().join("projects"));
        Self {
            http: FakeHttpServer::new(),
            agent: FakeAgentRuntime::new(),
            session,
            directory,
            _runtime: None,
            fiber: None,
            service: None,
        }
    }

    /// 挂载八个必需服务、HTTP 服务器替身与被测插件。
    async fn mount(&mut self) -> io::Result<()> {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        mount_service(&context, tool_runtime_service(FakeToolRuntime::new())).await?;
        mount_service(
            &context,
            Arc::new(agent_runtime_service(self.agent.clone())),
        )
        .await?;
        mount_service(&context, Arc::new(session_service(self.session.clone()))).await?;
        mount_service(&context, Arc::new(catalogue_service(FakeCatalog::new()))).await?;
        mount_service(
            &context,
            Arc::new(FileSystemService::new(DiskFileStore::new())),
        )
        .await?;
        mount_service(&context, http_service(&self.http)).await?;
        // 任务注册表是必需依赖：路由用例不关心任务，但装配要求它必须在位。
        mount_service(
            &context,
            Arc::new(TaskJobsService::new(Arc::new(FakeTaskJobs::new()))),
        )
        .await?;
        let config = SubagentConfig {
            tool_authority: Arc::new(ToolAuthority::new()),
            gates: GateSettings::from_pairs(&[]),
        };
        let prepared = PreparedPlugin::prepare(SubagentPlugin, config).map_err(io::Error::other)?;
        let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
        self.service = Some(
            context
                .reflect()
                .get::<SubagentService>(ServiceVisibility::Published)
                .expect("the reflection lookup succeeds")
                .expect("the subagent service slot is published"),
        );
        self._runtime = Some(runtime);
        self.fiber = Some(fiber);
        Ok(())
    }

    /// 退役这一代：代次令牌随之取消，路由处理器不再访问任何服务。
    async fn dispose(&mut self) {
        let fiber = self.fiber.take().expect("the plugin is mounted");
        tokio::time::timeout(std::time::Duration::from_secs(5), fiber.dispose())
            .await
            .expect("the dispose completes")
            .expect("the fiber disposes without an error");
    }

    /// 打一次请求：先按模板找到路由器，再 `oneshot`；返回状态码与 JSON 载荷。
    async fn call(
        &self,
        method: Method,
        uri: &str,
        principal: Option<RequestPrincipal>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let router = self
            .http
            .router_for(&method, uri)
            .unwrap_or_else(|| panic!("a route is registered for {method} {uri}"));
        let mut request = Request::builder().method(&method).uri(uri);
        if body.is_some() {
            request = request.header(axum::http::header::CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(
                body.map(|payload| Body::from(payload.to_string()))
                    .unwrap_or_else(Body::empty),
            )
            .expect("the request builds");
        let router = match principal {
            Some(principal) => router.layer(axum::Extension(principal)),
            None => router,
        };
        let response = router.oneshot(request).await.expect("the router answers");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("the response body is readable");
        let payload = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        (status, payload)
    }
}

/// 挂载一个服务提供者并等它进入活动状态。
async fn mount_service<S: cordis_plugin_sdk::Service>(
    context: &Context,
    value: Arc<S>,
) -> io::Result<()> {
    let prepared = PreparedPlugin::prepare(Provides::new(value), ())
        .map_err(|error| io::Error::other(error.to_string()))?;
    context.spawn(prepared).await.map_err(io::Error::other)?;
    Ok(())
}

/// 把路径模板里的占位段换成一个具体段：鉴权用例不关心参数内容，只关心走到了哪条路由。
fn concrete_uri(template: &str) -> String {
    template
        .split('/')
        .map(|segment| {
            if segment.starts_with('{') && segment.ends_with('}') {
                "placeholder"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn the_two_documented_routes_are_registered_exactly_once() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    let registered = harness.http.routes();
    assert_eq!(
        registered.len(),
        ROUTES.len(),
        "only the two subagent recovery routes are registered: {registered:?}"
    );
    for (method, path) in ROUTES {
        let method = Method::from_bytes(method.as_bytes()).expect("a known method");
        let matching = registered
            .iter()
            .filter(|(candidate_method, candidate_path)| {
                *candidate_method == method && candidate_path == path
            })
            .count();
        assert_eq!(
            matching, 1,
            "{method} {path} is registered exactly once: {registered:?}"
        );
    }
}

#[tokio::test]
async fn every_route_answers_401_without_a_principal() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    for (method, path) in ROUTES {
        let method = Method::from_bytes(method.as_bytes()).expect("a known method");
        let uri = concrete_uri(path);
        let (status, payload) = harness.call(method.clone(), &uri, None, None).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} rejects an unauthenticated request: {payload}"
        );
        assert_eq!(
            payload["error"]["code"], "unauthorized",
            "the envelope names the refusal: {payload}"
        );
        assert_eq!(
            payload["error"]["error_code"], "session.subagent_recovery.unauthorized",
            "the envelope carries the stable reason: {payload}"
        );
    }
}

#[tokio::test]
async fn device_principals_are_refused_on_the_routes_the_plugin_cannot_scope() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    // 两条恢复路由的路径参数是父会话标识，插件没有证据把它收窄到设备所属用户的会话，
    // 因此设备身份一律 403。守卫在读取派发台账之前执行：替身默认把所有标识都当成已登记，
    // 这里因此不依赖父会话是否存在就能断言拒绝发生在处理链路最前面；父会话不存在时的 404
    // 由 `a_parent_session_that_does_not_exist_is_a_404_not_a_500` 覆盖。
    for (method, uri) in [
        (
            Method::GET,
            "/api/v2/session/ghost/subagent-recovery/candidates".to_owned(),
        ),
        (
            Method::POST,
            "/api/v2/session/ghost/subagent-recovery".to_owned(),
        ),
    ] {
        let (status, payload) = harness
            .call(
                method.clone(),
                &uri,
                Some(RequestPrincipal::Device {
                    owner_id: "owner-1".to_owned(),
                }),
                None,
            )
            .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{method} {uri} refuses a device principal: {payload}"
        );
        assert_eq!(
            payload["error"]["code"], "forbidden",
            "{method} {uri}: {payload}"
        );
        assert_eq!(
            payload["error"]["error_code"], "session.subagent_recovery.permission_denied",
            "{method} {uri}: {payload}"
        );
    }

    // 守卫只针对设备身份：启动器仍走原来的处理器（候选查询对空台账返回空数组）。
    let (status, payload) = harness
        .call(
            Method::GET,
            "/api/v2/session/ghost/subagent-recovery/candidates",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(
        payload,
        json!([]),
        "the launcher path is unchanged: {payload}"
    );
}

#[tokio::test]
async fn a_retired_generation_answers_503_instead_of_touching_services() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness.dispose().await;

    // 代次退役后路由不可达；撤销完成前到达的请求由代次守卫拦下，不读台账、不碰服务。
    let (status, payload) = harness
        .call(
            Method::GET,
            "/api/v2/session/session-a/subagent-recovery/candidates",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a retired generation reports itself as unavailable: {payload}"
    );
    assert_eq!(payload["error"]["code"], "service_unavailable", "{payload}");
    assert_eq!(
        payload["error"]["error_code"], "session.subagent_recovery.unavailable",
        "{payload}"
    );
}

#[tokio::test]
async fn the_recovery_routes_answer_from_the_subagent_ledger() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    // 候选：新装配的台账没有记录，裸数组且为空。
    let (status, payload) = harness
        .call(
            Method::GET,
            "/api/v2/session/session-a/subagent-recovery/candidates",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload, json!([]), "an empty ledger lists no candidate");

    // 恢复：不属于父会话的标识进 rejectedAgentIds，不会被续跑，响应也不带 statusPayload。
    let (status, payload) = harness
        .call(
            Method::POST,
            "/api/v2/session/session-a/subagent-recovery",
            Some(RequestPrincipal::Launcher),
            Some(json!({ "agentIds": ["ghost"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(
        payload["rejectedAgentIds"],
        json!(["ghost"]),
        "an agent id outside the parent session is rejected instead of resumed: {payload}"
    );
    assert_eq!(
        payload["attempts"],
        json!([]),
        "a rejected id is not recovered: {payload}"
    );
    assert!(
        payload.get("statusPayload").is_none(),
        "the response does not carry a statusPayload: {payload}"
    );

    // 空选择按入参非法拒绝，而不是回一个空结果。
    let (status, payload) = harness
        .call(
            Method::POST,
            "/api/v2/session/session-a/subagent-recovery",
            Some(RequestPrincipal::Launcher),
            Some(json!({ "agentIds": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{payload}");
    assert_eq!(payload["error"]["code"], "invalid_request", "{payload}");
    assert_eq!(
        payload["error"]["error_code"], "session.subagent_recovery.invalid_request",
        "{payload}"
    );
}

#[tokio::test]
async fn a_crashed_ledger_record_is_offered_and_resumed_over_http() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    // 模拟上一进程崩溃后留下的台账：状态仍是 running，本进程内存里没有它。
    //
    // 台账落在父会话自己的会话目录下（`{session_data_dir(session-a)}/subagents/`）：替身会话把
    // 数据根指向 `projects/`，因此就是 `{临时根}/projects/session-a/subagents/`。
    let ledger_dir = harness
        .directory
        .path()
        .join("projects")
        .join("session-a")
        .join("subagents");
    std::fs::create_dir_all(&ledger_dir).expect("the ledger directory exists");
    std::fs::write(
        ledger_dir.join("agent-agent-1.ledger.json"),
        r#"{
            "version": 1,
            "agentId": "agent-1",
            "parentSessionId": "session-a",
            "parentAgentId": "lead",
            "depth": 1,
            "form": "sync",
            "definitionName": "reviewer",
            "agentType": null,
            "model": null,
            "toolPolicy": null,
            "description": "review",
            "status": "running",
            "errorType": null,
            "summary": null,
            "submissionId": null,
            "taskId": null,
            "createdAt": "2026-12-10T00:00:00+00:00",
            "updatedAt": "2026-12-10T00:00:00+00:00",
            "terminalAt": null
        }"#,
    )
    .expect("the crashed ledger file is written");

    let (status, payload) = harness
        .call(
            Method::GET,
            "/api/v2/session/session-a/subagent-recovery/candidates",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload.as_array().map(Vec::len), Some(1), "{payload}");
    assert_eq!(payload[0]["agentId"], "agent-1", "{payload}");
    assert_eq!(payload[0]["errorType"], "process_crashed", "{payload}");
    assert_eq!(payload[0]["status"], "recommended_retry", "{payload}");

    let (status, payload) = harness
        .call(
            Method::POST,
            "/api/v2/session/session-a/subagent-recovery",
            Some(RequestPrincipal::Launcher),
            Some(json!({ "agentIds": ["agent-1"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["attempts"][0]["agentId"], "agent-1", "{payload}");
    assert_eq!(payload["attempts"][0]["success"], true, "{payload}");

    // 终态已经写回：同一条记录不再出现在候选里。
    let (status, payload) = harness
        .call(
            Method::GET,
            "/api/v2/session/session-a/subagent-recovery/candidates",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload, json!([]), "{payload}");
}

#[tokio::test]
async fn a_parent_session_that_does_not_exist_is_a_404_not_a_500() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    // 真实会话服务只为已登记的会话回答数据目录；这里把替身切到同一口径。
    harness.session.script_data_dir_not_found();

    // 候选查询：父会话不存在是目标缺失，不是台账故障。
    let (status, payload) = harness
        .call(
            Method::GET,
            "/api/v2/session/ghost/subagent-recovery/candidates",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "an unknown parent session is not found: {payload}"
    );
    assert_eq!(payload["error"]["code"], "not_found", "{payload}");
    assert_eq!(
        payload["error"]["error_code"], "session.subagent_recovery.not_found",
        "{payload}"
    );
    assert_eq!(
        payload["error"]["details"]["cause"], "session_not_found",
        "the envelope keeps the stable cause: {payload}"
    );

    // 恢复：同一条不存在的会话同样回 404，而不是把 NotFound 压成 Meta 之后的 500。
    let (status, payload) = harness
        .call(
            Method::POST,
            "/api/v2/session/ghost/subagent-recovery",
            Some(RequestPrincipal::Launcher),
            Some(json!({ "agentIds": ["ghost-agent"] })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "resuming against an unknown session is not found: {payload}"
    );
    assert_eq!(payload["error"]["code"], "not_found", "{payload}");
    assert_eq!(
        payload["error"]["error_code"], "session.subagent_recovery.not_found",
        "{payload}"
    );
    assert_eq!(
        payload["error"]["details"]["cause"], "session_not_found",
        "the envelope keeps the stable cause: {payload}"
    );
}

#[tokio::test]
async fn an_oversized_body_is_refused_with_413() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    let agent_ids: Vec<String> = (0..12000).map(|index| format!("agent-{index}")).collect();
    let (status, payload) = harness
        .call(
            Method::POST,
            "/api/v2/session/session-a/subagent-recovery",
            Some(RequestPrincipal::Launcher),
            Some(json!({ "agentIds": agent_ids })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "a body beyond the read limit is refused with 413: {payload}"
    );
    assert_eq!(payload["error"]["code"], "invalid_request", "{payload}");
    assert_eq!(
        payload["error"]["error_code"], "session.subagent_recovery.invalid_request",
        "{payload}"
    );
}
