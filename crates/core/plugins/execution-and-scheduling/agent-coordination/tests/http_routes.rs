//! 七条 REST 路由：注册表、鉴权、`GET /team` 的作用域与恢复路由的跨会话拒绝。
//!
//! 装配用真实插件与真实 Cordis 运行时，宿主服务用契约层替身；HTTP 服务器是
//! [`support::fake_http`] 的替身，它记录每次注册的 `(method, path)` 与路由器，用例因此既能核对
//! 路由表，也能用 `oneshot` 真的打一次请求——提取器、处理器与错误信封都走生产路径。
//!
//! 只断言本任务的行为：路由表恰好七条、每条各注册一次；缺 `RequestPrincipal` 一律 401；
//! `GET /api/v2/team` 的 `Launcher`/`Device` 差异；恢复路由把不属于父会话的标识放进
//! `rejectedAgentIds` 且响应不带 `statusPayload`。

mod support;

use std::io;
use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationService;
use agent_coordination_contracts::subagent::CallerContext;
use agent_coordination_contracts::team::{CreateMemberRequest, CreateTeamRequest};
use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Context, FiberHandle, PreparedPlugin, Runtime, ServiceVisibility};
use core_contracts::{AgentId, SessionId};
use core_runtime_services::http_server::RequestPrincipal;
use fs_contracts::FileSystemService;
use serde_json::{Value, json};
use tempfile::TempDir;
use tool_execution_contracts::ToolAuthority;
use tower::ServiceExt;

use codeagent_plugin_agent_coordination::{
    AgentCoordinationConfig, AgentCoordinationPlugin, GateSettings,
};

use support::cordis::Provides;
use support::fake_http::{FakeHttpServer, http_service};
use support::fake_services::{
    DiskFileStore, DiskJsonl, FakeAgentRuntime, FakeCatalog, FakeSession, FakeSessionMeta,
    FakeToolRuntime, agent_runtime_service, catalogue_service, session_meta_service,
    session_service, storage_service, tool_runtime_service,
};
use support::fake_task_jobs::FakeTaskJobs;
use task_jobs_contracts::services::TaskJobsService;

/// 五条团队路由与两条恢复路由的路径模板；顺序与设计 §7.7 的表一致。
const ROUTES: [(&str, &str); 7] = [
    ("GET", "/api/v2/team"),
    ("PUT", "/api/v2/team/{team_name}/members/modes"),
    (
        "POST",
        "/api/v2/team/{team_name}/members/{member_name}/shutdown",
    ),
    ("DELETE", "/api/v2/team/{team_name}/members/{member_name}"),
    ("POST", "/api/v2/team/{team_name}/messages"),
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
    /// 代理运行时替身：脚本化成员轮次，用例靠它让派生停在可控时点。
    agent: FakeAgentRuntime,
    /// 临时目录：团队档案落在它下面。
    directory: TempDir,
    /// Cordis 运行时；必须在整个用例里存活，因此只持有、不读取。
    _runtime: Option<Runtime>,
    /// 已挂载插件的代次句柄；`dispose` 用它退役这一代。
    fiber: Option<FiberHandle>,
    /// 发布后的服务槽：建队等前置布置经它完成。
    service: Option<Arc<AgentCoordinationService>>,
}

impl HttpHarness {
    /// 准备替身与临时目录；此时还没有 Cordis 运行时。
    fn new() -> Self {
        Self {
            http: FakeHttpServer::new(),
            agent: FakeAgentRuntime::new(),
            directory: TempDir::new().expect("a temporary directory is available"),
            _runtime: None,
            fiber: None,
            service: None,
        }
    }

    /// 挂载九个必需服务、HTTP 服务器替身与被测插件。
    async fn mount(&mut self) -> io::Result<()> {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        mount_service(&context, tool_runtime_service(FakeToolRuntime::new())).await?;
        mount_service(
            &context,
            Arc::new(agent_runtime_service(self.agent.clone())),
        )
        .await?;
        mount_service(
            &context,
            Arc::new(session_service(FakeSession::with_data_root(
                self.directory.path().join("projects"),
            ))),
        )
        .await?;
        mount_service(&context, session_meta_service(FakeSessionMeta::new())).await?;
        mount_service(&context, Arc::new(catalogue_service(FakeCatalog::new()))).await?;
        mount_service(
            &context,
            Arc::new(FileSystemService::new(DiskFileStore::new())),
        )
        .await?;
        mount_service(&context, storage_service(DiskJsonl::new())).await?;
        mount_service(&context, http_service(&self.http)).await?;
        // 任务注册表是必需依赖：路由用例不关心任务，但装配要求它必须在位。
        mount_service(
            &context,
            Arc::new(TaskJobsService::new(Arc::new(FakeTaskJobs::new()))),
        )
        .await?;
        let config = AgentCoordinationConfig {
            tool_authority: Arc::new(ToolAuthority::new()),
            teams_root: self.directory.path().join("teams"),
            gates: GateSettings::from_pairs(&[]),
        };
        let prepared =
            PreparedPlugin::prepare(AgentCoordinationPlugin, config).map_err(io::Error::other)?;
        let fiber = context.spawn(prepared).await.map_err(io::Error::other)?;
        self.service = Some(
            context
                .reflect()
                .get::<AgentCoordinationService>(ServiceVisibility::Published)
                .expect("the reflection lookup succeeds")
                .expect("the coordination service slot is published"),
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

    /// 发布后的服务槽。
    fn service(&self) -> Arc<AgentCoordinationService> {
        self.service.clone().expect("the harness is mounted")
    }

    /// 按给定 leader 会话建一支团队：档案直接落盘，作为 `GET /team` 的聚合输入。
    async fn create_team(&self, name: &str, session: &str) {
        self.service()
            .team
            .create_team(CreateTeamRequest {
                name: name.to_owned(),
                description: None,
                session_id: SessionId::from(session),
                leader_agent_id: AgentId::from(format!("lead-{session}")),
                teammate_mode: None,
            })
            .await
            .expect("the team is created");
    }

    /// 在给定团队里派生一个成员：投递要求收件人在册。
    ///
    /// 成员轮次被挂住（`hold_waits` + `Busy`），用例因此不依赖后台结算的时序。
    async fn create_member(&self, team: &str, member: &str, leader_session: &str) {
        self.agent.script_status(VisibilityStatus::Busy);
        self.agent.hold_waits();
        self.service()
            .team
            .create_member(CreateMemberRequest {
                team_name: team.to_owned(),
                member_name: member.to_owned(),
                task_prompt: "explore the repository".to_owned(),
                model: None,
                cwd: None,
                force_plan: false,
                permission_mode: None,
                caller: CallerContext {
                    session_id: SessionId::from(leader_session),
                    agent_id: AgentId::from(format!("lead-{leader_session}")),
                    agent_type: None,
                },
            })
            .await
            .expect("the member is spawned");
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
async fn the_seven_documented_routes_are_registered_exactly_once() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    let registered = harness.http.routes();
    assert_eq!(
        registered.len(),
        ROUTES.len(),
        "only the seven coordination routes are registered: {registered:?}"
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
            payload["code"], "permission_denied",
            "the envelope names the refusal: {payload}"
        );
    }
}

#[tokio::test]
async fn the_team_list_is_scoped_by_the_requesting_principal() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    // 两个不同 leader 会话各建一支团队：只有全集作用域能一次看到两支。
    harness.create_team("alpha", "session-a").await;
    harness.create_team("beta", "session-b").await;

    // Launcher 拿到全集：裸数组，计数是数字。
    let (status, payload) = harness
        .call(
            Method::GET,
            "/api/v2/team",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    let teams = payload.as_array().expect("the response is a bare array");
    assert_eq!(teams.len(), 2, "both teams are aggregated: {payload}");
    let alpha = teams
        .iter()
        .find(|team| team["name"] == "alpha")
        .expect("the first team is listed");
    // 计数是 JSON 数字（传输 DTO 用 `number`），`memberCount` 不含 leader。
    assert_eq!(
        alpha["memberCount"].as_f64(),
        Some(0.0),
        "an empty roster counts no members, and the leader is not one: {payload}"
    );
    assert_eq!(alpha["runningCount"].as_f64(), Some(0.0));
    assert_eq!(alpha["idleCount"].as_f64(), Some(0.0));

    // Device 身份一律 403：该路由不接受会话参数，插件无法证明设备只该看到自己用户的团队。
    let (status, payload) = harness
        .call(
            Method::GET,
            "/api/v2/team",
            Some(RequestPrincipal::Device {
                owner_id: "owner-1".to_owned(),
            }),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{payload}");
    assert_eq!(payload["code"], "permission_denied", "{payload}");
}

#[tokio::test]
async fn device_principals_are_refused_on_the_routes_the_plugin_cannot_scope() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    // 四条团队写 + 两条恢复的路径参数是团队名或父会话标识，插件没有证据把它们收窄到设备所属
    // 用户的会话，因此设备身份一律 403。目标故意写成不存在的团队/会话：拒绝发生在读取档案与
    // 派发台账之前，否则这里会先看到 404。
    for (method, uri) in [
        (Method::PUT, "/api/v2/team/ghost/members/modes".to_owned()),
        (
            Method::POST,
            "/api/v2/team/ghost/members/explorer/shutdown".to_owned(),
        ),
        (
            Method::DELETE,
            "/api/v2/team/ghost/members/explorer".to_owned(),
        ),
        (Method::POST, "/api/v2/team/ghost/messages".to_owned()),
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
            payload["code"], "permission_denied",
            "{method} {uri}: {payload}"
        );
        assert_eq!(payload["status"], 403, "{method} {uri}: {payload}");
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
    harness.create_team("alpha", "session-a").await;
    harness.dispose().await;

    // 代次退役后路由不可达；撤销完成前到达的请求由代次守卫拦下，不读档案、不碰服务。
    let (status, payload) = harness
        .call(
            Method::GET,
            "/api/v2/team",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a retired generation reports itself as unavailable: {payload}"
    );
    assert_eq!(payload["code"], "unavailable", "{payload}");
}

#[tokio::test]
async fn the_mutating_routes_act_as_the_team_leader() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness.create_team("alpha", "session-a").await;
    harness
        .create_member("alpha", "explorer", "session-a")
        .await;

    // 改档位：处理器从档案铸造 leader 调用方，端口因此放行（端口只接受 leader 会话）。
    // 字段按 `core-wire` 的 `TeamSetMemberModeResponse`：这个 DTO 没有 camelCase 重命名，
    // 因此 `updated_count` 与 `changes[].member_name` 就是 snake_case（契约形状，不在这里改）。
    let (status, payload) = harness
        .call(
            Method::PUT,
            "/api/v2/team/alpha/members/modes",
            Some(RequestPrincipal::Launcher),
            Some(json!({ "changes": [{ "memberName": "explorer", "mode": "plan" }] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["updated_count"].as_f64(), Some(1.0), "{payload}");
    assert_eq!(
        payload["changes"][0]["member_name"], "explorer",
        "{payload}"
    );
    assert_eq!(payload["changes"][0]["mode"], "plan", "{payload}");

    // 协商关闭：成员轮被挂住，所以名册落到 `shutdown_requested`。
    let (status, payload) = harness
        .call(
            Method::POST,
            "/api/v2/team/alpha/members/explorer/shutdown",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["status"], "shutdown_requested", "{payload}");

    // 强制终止：终态 `terminated`，成员离开名册。
    let (status, payload) = harness
        .call(
            Method::DELETE,
            "/api/v2/team/alpha/members/explorer",
            Some(RequestPrincipal::Launcher),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["status"], "terminated", "{payload}");
}

#[tokio::test]
async fn an_invalid_team_name_is_refused_before_the_archive_is_read() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness.create_team("alpha", "session-a").await;

    // `%2E%2E%2F` 在路径段里解码成 `../`：路径层在发布构建里不拒绝分隔符与 `..`，所以处理器
    // **必须**先过协调器同一道名字校验再碰档案。少了这道校验，档案读取会逃出 `teams` 根目录
    // （发布构建里变成存在性/解析探测，开发构建里炸在 `team_dir` 的断言上）——那时这个断言
    // 要么拿到 404/500，要么直接被 panic 打断。
    for (method, uri, body) in [
        (
            Method::PUT,
            "/api/v2/team/%2E%2E%2Fescape/members/modes",
            Some(json!({ "changes": [{ "memberName": "explorer", "mode": "plan" }] })),
        ),
        (
            Method::POST,
            "/api/v2/team/%2E%2E%2Fescape/messages",
            Some(json!({ "recipientName": "explorer", "message": "hi" })),
        ),
        (
            Method::POST,
            "/api/v2/team/%2E%2E%2Fescape/members/explorer/shutdown",
            None,
        ),
        (
            Method::DELETE,
            "/api/v2/team/%2E%2E%2Fescape/members/explorer",
            None,
        ),
    ] {
        let (status, payload) = harness
            .call(method.clone(), uri, Some(RequestPrincipal::Launcher), body)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}: {payload}");
        assert_eq!(payload["code"], "validation", "{method} {uri}: {payload}");
        assert_eq!(
            payload["detail"], "invalid team name",
            "the bad name is rejected by the same validator the port uses: {method} {uri}: {payload}"
        );
    }
}

#[tokio::test]
async fn a_corrupt_archive_is_a_server_failure() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness.create_team("alpha", "session-a").await;
    // 档案存在但读不懂：这是服务端故障，不是"团队不存在"。
    std::fs::write(
        harness
            .directory
            .path()
            .join("teams")
            .join("alpha")
            .join("team.json"),
        b"{ this is not a manifest",
    )
    .expect("the manifest is overwritten");

    let (status, payload) = harness
        .call(
            Method::POST,
            "/api/v2/team/alpha/messages",
            Some(RequestPrincipal::Launcher),
            Some(json!({ "recipientName": "explorer", "message": "hi" })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a corrupt archive is a server-side failure: {payload}"
    );
    assert_eq!(payload["code"], "internal", "{payload}");
}

#[tokio::test]
async fn an_oversized_body_is_refused_with_413() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");

    // 上限是 64 KiB：给一个远超上限的合法 JSON，响应必须是 413 而不是 400（请求合法，只是太大）。
    // 请求体在团队名解析与任何档案工作之前被读出，所以这里不需要先建队。
    let changes: Vec<Value> = (0..4000)
        .map(|index| json!({ "memberName": format!("member-{index}"), "mode": "plan" }))
        .collect();
    let (status, payload) = harness
        .call(
            Method::PUT,
            "/api/v2/team/alpha/members/modes",
            Some(RequestPrincipal::Launcher),
            Some(json!({ "changes": changes })),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{payload}");
    assert_eq!(payload["code"], "validation", "{payload}");
    assert_eq!(payload["status"], 413, "{payload}");
}

#[tokio::test]
async fn the_send_message_route_mints_the_leader_caller_from_the_archive() {
    let mut harness = HttpHarness::new();
    harness.mount().await.expect("the assembly succeeds");
    harness.create_team("alpha", "session-a").await;
    harness
        .create_member("alpha", "explorer", "session-a")
        .await;

    // 端口的归属校验只认"本团队的 leader 或成员"。处理器从档案反查 leader 会话与 leader
    // 代理标识来铸造调用方，因此这条请求能通过；伪造空调用方会被端口拒绝（500 internal）。
    let (status, payload) = harness
        .call(
            Method::POST,
            "/api/v2/team/alpha/messages",
            Some(RequestPrincipal::Launcher),
            Some(json!({ "recipientName": "explorer", "message": "ping" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{payload}");
    assert_eq!(payload["success"], true, "{payload}");
    assert_eq!(payload["recipientName"], "explorer", "{payload}");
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
    assert_eq!(payload["code"], "validation", "{payload}");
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
