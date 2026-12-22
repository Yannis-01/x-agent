//! `file-backup` 的插件接线与 HTTP 端点测试：`tool.execute.result` 与 `PostToolUse` 两条订阅经
//! 事件总线生效、同一工具调用只落一行，文件视图端点按设计注册（V1/V2 双前缀）并返回约定结构。
//!
//! 假 HTTP 服务不监听端口，只保存插件注册的 Router；测试直接向 Router 发请求。

use crate::support;

use context_management_contracts::session::MessageExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_plugin_http::Method;
use axum::{body::Body, extract::Request};
use codeagent_plugin_session_management::plugin::codeagent::file_backup::FileBackupPlugin;
use codeagent_plugin_session_management::{
    ContextServiceSnapshot, codeagent::file_backup::FileBackupConfig,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::file_backup::FileHistoryUpdatedPayload;
use context_management_contracts::session::service::file_backup::FileHistoryUpdatedEvent;
use context_management_contracts::session::service::{FileBackupService, SessionHistoryService};
use context_management_contracts::session::session_history::{
    BackupService, CheckpointCtx, EffectRange, EffectRollbackReport, HistoryError,
    ReversibleEffect, SessionHistoryApi,
};
use context_management_contracts::session::{Message, MessageBlock, MessageId};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, PreparedPlugin, ResourceError,
    Runtime, Service,
};
use core_contracts::{AgentId, SessionId, ToolCallId};
use hook_management_contracts::ExecuteCodeAgentHookRequest;
use hook_management_contracts::services::PostToolUseHook;
use http_body_util::BodyExt;
use serde_json::Value;
use tokio::runtime::Handle;
use tool_execution_contracts::services::tool_runtime::{ToolResultEvent, ToolResultNotice};
use tool_execution_contracts::{
    ToolAuthority, ToolCall, ToolExecutionState, ToolFileEdit, ToolInvocationReference,
    ToolInvocationResult, ToolName, ToolOutcome, ToolResult,
};
use tower::ServiceExt;

/// 测试用会话 ID（UUID 形状：HTTP 端点按它做形状校验）。
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
/// 设计里的文件视图端点：四个路径，V1 与 V2 各一份。
const FILES: &str = "/api/v1/session/{sessionID}/files";
const DIFF: &str = "/api/v1/session/{sessionID}/diff";
const TURN_DIFFS: &str = "/api/v1/session/{sessionID}/turn-diffs";
const TURN_DIFF_SUMMARY: &str = "/api/v1/session/{sessionID}/turn-diffs/summary";
/// V2 前缀的轮次 diff 端点（响应与 V1 相同）。
const TURN_DIFFS_V2: &str = "/api/v2/session/{sessionID}/turn-diffs";
const WORKING_TREE: &str = "/api/v2/session/{sessionID}/working-tree-diff";
/// 四对公开端点，加上一个 V2 内部端点。
const ROUTE_COUNT: usize = 4 * 2 + 1;

/// 一个已注册端点的 `(方法, 路径模板)`。
fn route(path: &'static str) -> (Method, &'static str) {
    (Method::GET, path)
}

/// 最小的假 session-history：只实现 `file-backup` 需要的两个方法。
#[derive(Clone, Default)]
struct FakeSessionHistory {
    recorded: Arc<Mutex<Vec<ReversibleEffect>>>,
    service: Arc<Mutex<Option<Box<dyn BackupService>>>>,
}

impl SessionHistoryApi for FakeSessionHistory {
    fn record_effect<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        effect: ReversibleEffect,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        Box::pin(async move {
            self.recorded
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(effect);
            Ok(())
        })
    }

    fn register_backup_service(&self, service: Box<dyn BackupService>) -> Result<(), HistoryError> {
        *self
            .service
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(service);
        Ok(())
    }

    fn get_effects(
        &self,
        _session_id: &SessionId,
        _range: EffectRange,
    ) -> Result<Vec<ReversibleEffect>, HistoryError> {
        Ok(Vec::new())
    }

    fn revert_effects<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _from: MessageId,
        _to: Option<MessageId>,
    ) -> BoxFuture<'a, Result<EffectRollbackReport, HistoryError>> {
        Box::pin(async { Ok(EffectRollbackReport::default()) })
    }

    fn record_checkpoint<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _reason: &'a str,
        _label: Option<&'a str>,
        _cut_message_id: Option<MessageId>,
        _step_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        Box::pin(async { Ok(()) })
    }
}

/// 把假 session-history 发布为 `SessionHistoryService`。
struct FakeHistoryPlugin;

impl Plugin for FakeHistoryPlugin {
    type Config = FakeSessionHistory;
    type Input = FakeSessionHistory;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionHistoryService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        history: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionHistoryService {
            api: Box::new(history.clone()),
        }))?;
        Ok(())
    }
}

/// 挂载好的测试环境。
struct Mounted {
    runtime: Runtime,
    routes: support::http::RecordedRoutes,
    history: FakeSessionHistory,
    dir: tempfile::TempDir,
}

impl Mounted {
    fn session(&self) -> SessionId {
        SessionId::from(SESSION)
    }
}

/// 挂载插件栈并等到路由注册完成；`db_path` 与备份根目录都落在用例临时目录。
async fn mount(with_http: bool) -> Mounted {
    mount_with_messages(with_http, sample_messages()).await
}

async fn mount_with_messages(with_http: bool, messages: Vec<Message>) -> Mounted {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = FileBackupConfig {
        db_path: Some(dir.path().join("history.db")),
        backup_root: Some(dir.path().join("file-history")),
    };
    mount_with_config(with_http, messages, dir, config).await
}

/// 用指定配置挂载插件栈：`dir` 由调用方持有，便于断言落盘位置。
async fn mount_with_config(
    with_http: bool,
    messages: Vec<Message>,
    dir: tempfile::TempDir,
    config: FileBackupConfig,
) -> Mounted {
    codeagent_plugin_environment_management::ensure_test_environment();
    let routes = support::http::RecordedRoutes::default();
    let fake = Arc::new(support::FakeSession::new());
    let session = SessionId::from(SESSION);
    fake.register(&session);
    context_management_contracts::session::SessionApi::change_cwd(
        &*fake,
        &session,
        dir.path().to_path_buf(),
    )
    .expect("bind session to isolated workspace");
    fake.set_messages(messages);
    let history = FakeSessionHistory::default();
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let mut fibers = Vec::new();
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(support::FakeSessionPlugin, fake.clone()).unwrap())
            .await
            .expect("mount fake session"),
    );
    if with_http {
        fibers.push(
            ctx.spawn(
                PreparedPlugin::prepare(
                    support::http::FakeHttpPlugin {
                        routes: routes.clone(),
                    },
                    (),
                )
                .unwrap(),
            )
            .await
            .expect("mount fake http"),
        );
    }
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeHistoryPlugin, history.clone()).unwrap())
            .await
            .expect("mount fake history"),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FileBackupPlugin, config).unwrap())
            .await
            .expect("mount file-backup"),
    );
    // 服务发布是挂载的完成条件；HTTP 路由注册在 apply 内同步完成。
    let _ = fibers;
    Mounted {
        runtime,
        routes,
        history,
        dir,
    }
}

/// 一轮会话，含一条 `Edit` 工具调用。
fn sample_messages() -> Vec<Message> {
    let mut first_tool = support::message(
        "m2",
        Message::Assistant,
        vec![MessageBlock::ToolUse {
            id: ToolCallId::new("toolu_1".to_string()),
            name: "Edit".to_string(),
            input: serde_json::json!({"file_path": "note.txt"}),
        }],
    );
    {
        let head = first_tool.head_mut();
        head.timestamp = "2026-12-01T00:00:01.000Z".to_string();
        head.uuid = "22222222-2222-4222-8222-222222222222".to_string();
    }
    vec![
        support::user_message("m1", "please edit the note"),
        first_tool,
    ]
}

/// 向某个已注册的 Router 发 GET 请求，返回状态码与 JSON 响应体。
async fn get(
    routes: &support::http::RecordedRoutes,
    route: (Method, &str),
    path: &str,
) -> (u16, Value) {
    let router = routes
        .router(route.0.clone(), route.1)
        .unwrap_or_else(|| panic!("route {route:?} was not registered"));
    let request = Request::builder()
        .method(route.0)
        .uri(path)
        .body(Body::empty())
        .expect("request");
    let response = RouterExt::oneshot(router, request).await;
    let status = response.status().as_u16();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        Value::String(format!(
            "<non-JSON body: {}>",
            String::from_utf8_lossy(&bytes)
        ))
    });
    (status, value)
}

/// 发一次请求的小包装：避免把 `tower::ServiceExt` 的名字和业务类型混在一起。
struct RouterExt;

impl RouterExt {
    async fn oneshot(router: axum::Router, request: Request) -> axum::response::Response {
        router.oneshot(request).await.expect("router call")
    }
}

/// `Edit` 的生效参数：编辑前 `beta` 已被替换成 `gamma`。
fn edit_arguments(file: &Path) -> serde_json::Value {
    serde_json::json!({
        "file_path": file.to_string_lossy(),
        "old_string": "beta",
        "new_string": "gamma",
        "replace_all": false,
    })
}

/// 构造一条 `tool.execute.result` 通知（最简成功形态：`Edit` 已落盘）。
fn tool_result_notice(session: &SessionId, file: &Path, tool_use_id: &str) -> ToolResultNotice {
    let caller = ToolAuthority::default()
        .caller(AgentId::new("agent-test"), session.clone(), Vec::new())
        .expect("trusted caller");
    let call = Arc::new(ToolCall {
        call_id: ToolCallId::new(tool_use_id),
        name: ToolName::new("Edit").expect("tool name"),
        arguments: serde_json::Value::Null,
    });
    let result = ToolInvocationResult::new(
        call,
        caller.reference(),
        Some(Arc::new(edit_arguments(file))),
        None,
        Ok(ToolOutcome::Completed(ToolResult::text("Edited note.txt"))),
        ToolExecutionState::Returned,
    )
    .with_file_edits(vec![ToolFileEdit::Changed {
        path: file.to_string_lossy().into_owned(),
    }]);
    ToolResultNotice {
        invocation: ToolInvocationReference::new(),
        sequence: 1,
        result: Arc::new(result),
    }
}

/// 等到至少 `expected` 条变更登记进 session-history（事件订阅是异步派发）。
async fn wait_for_effects(history: &FakeSessionHistory, expected: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while history
        .recorded
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len()
        < expected
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "订阅方没有把「回滚文件」登记进 session-history"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 已登记的可逆变更条数。
fn recorded_effects(history: &FakeSessionHistory) -> usize {
    history
        .recorded
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len()
}

/// 构造一条 `PostToolUse` 请求。
fn post_tool_use(session: &SessionId, file: &Path) -> ExecuteCodeAgentHookRequest {
    ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: "PostToolUse".to_string(),
        cwd: PathBuf::from("."),
        session_id: session.as_str().to_string(),
        input: serde_json::json!({
            "tool_name": "Edit",
            "tool_use_id": "toolu_1",
            "tool_input": edit_arguments(file),
            "agent_id": "agent-test",
        }),
        managed: false,
        decision_only: false,
        budget: Duration::from_secs(5),
        non_interactive: false,
    }
}

/// 插件按设计注册 4 个端点的 V1 与 V2 两份。
#[tokio::test]
async fn file_backup_registers_all_endpoints_for_both_versions() {
    let mounted = mount(true).await;
    assert!(
        support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await,
        "file-backup 未注册全部端点"
    );
    for path in [FILES, DIFF, TURN_DIFFS, TURN_DIFF_SUMMARY] {
        let route = route(path);
        assert!(
            mounted.routes.router(route.0.clone(), route.1).is_some(),
            "{route:?} 未注册"
        );
        let v2 = route.1.replace("/api/v1/", "/api/v2/");
        assert!(
            mounted.routes.router(route.0.clone(), &v2).is_some(),
            "V2 缺少 {v2}"
        );
    }
    assert!(mounted.routes.router(Method::GET, WORKING_TREE).is_some());
    assert!(
        mounted
            .routes
            .router(Method::GET, "/api/v1/session/{sessionID}/working-tree-diff")
            .is_none()
    );
    assert_eq!(mounted.routes.len(), ROUTE_COUNT, "不应注册额外端点");
    // 有 HTTP 服务时插件照常发布服务。
    mounted
        .runtime
        .context()
        .service_snapshot::<FileBackupService>()
        .expect("FileBackupService 应已发布");
    drop(mounted);
}

/// 没有 HTTP 服务时插件照常发布服务（可选依赖）。
#[tokio::test]
async fn file_backup_publishes_service_without_http() {
    let mounted = mount(false).await;
    mounted
        .runtime
        .context()
        .service_snapshot::<FileBackupService>()
        .expect("FileBackupService 应已发布");
}

/// 空会话的三个查询端点返回空列表结构。
#[tokio::test]
async fn empty_session_returns_empty_structures() {
    let mounted = mount(true).await;
    assert!(support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await);
    let files = format!("/api/v1/session/{SESSION}/files");
    let (status, body) = get(&mounted.routes, route(FILES), &files).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, serde_json::json!({"files": []}), "{body}");

    let turn_diffs = format!("/api/v1/session/{SESSION}/turn-diffs");
    let (status, body) = get(&mounted.routes, route(TURN_DIFFS), &turn_diffs).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, serde_json::json!([]), "{body}");

    let summary = format!("/api/v1/session/{SESSION}/turn-diffs/summary");
    let (status, body) = get(&mounted.routes, route(TURN_DIFF_SUMMARY), &summary).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, serde_json::json!([]), "{body}");

    let diff = format!("/api/v1/session/{SESSION}/diff");
    let (status, body) = get(&mounted.routes, route(DIFF), &diff).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, serde_json::json!([]), "{body}");
}

#[tokio::test]
async fn diff_rejects_invalid_queries_and_unavailable_worktree() {
    let mounted = mount(true).await;
    assert!(support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await);
    for query in ["format=json", "messageID="] {
        let (status, body) = get(
            &mounted.routes,
            route(DIFF),
            &format!("/api/v1/session/{SESSION}/diff?{query}"),
        )
        .await;
        assert_eq!(status, 400, "{query} {body}");
    }
    let (_, baseline) = get(
        &mounted.routes,
        route(DIFF),
        &format!("/api/v1/session/{SESSION}/diff"),
    )
    .await;
    for query in [
        "workspace=unknown",
        "directory=relative",
        "workspace=x&directory=y",
    ] {
        let (status, body) = get(
            &mounted.routes,
            route(DIFF),
            &format!("/api/v1/session/{SESSION}/diff?{query}"),
        )
        .await;
        assert_eq!(status, 200, "{query} {body}");
        assert_eq!(body, baseline, "{query} {body}");
    }
    let (status, body) = get(
        &mounted.routes,
        route(WORKING_TREE),
        &format!("/api/v2/session/{SESSION}/working-tree-diff"),
    )
    .await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["error_code"], "session.diff_unavailable");
    // 不存在的会话不校验存在性：按查询 directory 回退到目录级 diff。
    for query in ["", "?directory=relative"] {
        let (status, body) = get(
            &mounted.routes,
            route(DIFF),
            &format!("/api/v1/session/ffffffff-ffff-4fff-8fff-ffffffffffff/diff{query}"),
        )
        .await;
        assert_eq!(status, 200, "{query} {body}");
        assert_eq!(body, serde_json::json!([]), "{query} {body}");
    }
}

/// 未知会话按错误信封返回 404；非法会话 ID 返回 400。
#[tokio::test]
async fn unknown_session_and_invalid_id_are_reported() {
    let mounted = mount(true).await;
    assert!(support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await);
    let missing = "ffffffff-ffff-4fff-8fff-ffffffffffff";
    let (status, body) = get(
        &mounted.routes,
        route(FILES),
        &format!("/api/v1/session/{missing}/files"),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert_eq!(body["error"]["error_code"], "session.not_found", "{body}");

    let (status, body) = get(
        &mounted.routes,
        route(TURN_DIFFS),
        "/api/v1/session/trailing./turn-diffs",
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request", "{body}");
}

/// `PostToolUse` 经事件总线到达插件：订阅生效、记录落库，查询端点返回该文件与该轮 diff。
#[tokio::test]
async fn post_tool_use_event_reaches_file_history_and_endpoints() {
    let mounted = mount(true).await;
    assert!(support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await);
    let file = mounted.dir.path().join("note.txt");
    std::fs::write(&file, "alpha\ngamma\n").expect("write edited file");

    mounted
        .runtime
        .context()
        .emit::<PostToolUseHook>(post_tool_use(&mounted.session(), &file))
        .expect("emit post tool use");
    // 事件分发给订阅方后记录才落库。
    wait_for_effects(&mounted.history, 1).await;

    let backup = mounted
        .runtime
        .context()
        .service_snapshot::<FileBackupService>()
        .expect("FileBackupService");
    let files = backup
        .api
        .get_session_files(&mounted.session())
        .expect("session files");
    assert_eq!(files.len(), 1, "编辑后文件进入读取记录");
    assert_eq!(files[0].file_path, file);
    let turns = backup
        .api
        .get_turn_diffs(&mounted.session())
        .expect("turn diffs");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].summary.turn_index, 0, "内部索引仍从 0 开始");
    assert_eq!(turns[0].files.len(), 1);
    assert_eq!(
        (
            turns[0].summary.stats.insertions,
            turns[0].summary.stats.deletions
        ),
        (1, 1)
    );

    // HTTP 视图与业务查询一致。
    for version in ["v1", "v2"] {
        let template = format!("/api/{version}/session/{{sessionID}}/files");
        let (status, body) = get(
            &mounted.routes,
            (Method::GET, &template),
            &format!("/api/{version}/session/{SESSION}/files"),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            body["files"][0]["filePath"],
            file.to_string_lossy().as_ref()
        );
        assert_eq!(
            body["files"][0]["size"],
            std::fs::metadata(&file).unwrap().len()
        );
        assert!(body["files"][0]["lastReadAt"].is_string(), "{body}");
        serde_json::from_value::<core_wire::responses::session::SessionFilesResponse>(body)
            .expect("SDK can deserialize the session files response");
    }

    let (status, body) = get(
        &mounted.routes,
        route(TURN_DIFFS_V2),
        &format!("/api/v2/session/{SESSION}/turn-diffs"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body[0]["turnIndex"], 1.0, "{body}");
    assert_eq!(body[0]["stats"]["filesChanged"], 1.0_f64, "{body}");
    assert_eq!(body[0]["files"][0]["linesAdded"], 1.0_f64, "{body}");
    assert_eq!(
        body[0]["files"][0]["hunks"][0]["lines"],
        serde_json::json!([" alpha", "-beta", "+gamma"]),
        "{body}"
    );

    let summary = get(
        &mounted.routes,
        route(TURN_DIFF_SUMMARY),
        &format!("/api/v1/session/{SESSION}/turn-diffs/summary"),
    )
    .await;
    assert_eq!(summary.0, 200, "{}", summary.1);
    assert_eq!(summary.1[0]["turnIndex"], 1.0, "{}", summary.1);
    assert!(
        summary.1[0].get("files").is_none(),
        "摘要视图不带 files/hunks: {}",
        summary.1
    );

    let diff = get(
        &mounted.routes,
        route(DIFF),
        &format!("/api/v1/session/{SESSION}/diff"),
    )
    .await;
    assert_eq!(diff.0, 200, "{}", diff.1);
    assert_eq!(
        diff.1[0]["path"],
        file.to_string_lossy().as_ref(),
        "{}",
        diff.1
    );
    assert_eq!(diff.1[0]["additions"].as_f64(), Some(1.0), "{}", diff.1);
    let v2 = "/api/v2/session/{sessionID}/diff";
    let (status, preview) = get(
        &mounted.routes,
        route(v2),
        &format!("/api/v2/session/{SESSION}/diff?messageID=m1&format=patch"),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview[0]["path"], "note.txt", "{preview}");
    assert_eq!(preview[0]["additions"].as_f64(), Some(1.0), "{preview}");
    assert_eq!(preview[0]["deletions"].as_f64(), Some(1.0), "{preview}");
    assert!(
        preview[0]["patch"].as_str().unwrap().contains("+gamma"),
        "{preview}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\ngamma\n");
    let (status, empty) = get(
        &mounted.routes,
        route(v2),
        &format!("/api/v2/session/{SESSION}/diff?messageID=unrelated"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(empty, serde_json::json!([]));
}

#[tokio::test]
async fn turn_diffs_keep_the_original_turn_number_after_a_read_only_turn() {
    let mut messages = sample_messages();
    messages.insert(0, support::user_message("m0", "read the note"));
    let mounted = mount_with_messages(true, messages).await;
    assert!(support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await);
    let file = mounted.dir.path().join("note.txt");
    std::fs::write(&file, "alpha\ngamma\n").unwrap();
    mounted
        .runtime
        .context()
        .emit::<PostToolUseHook>(post_tool_use(&mounted.session(), &file))
        .expect("emit post tool use");
    wait_for_effects(&mounted.history, 1).await;

    for path in [
        TURN_DIFFS,
        TURN_DIFF_SUMMARY,
        TURN_DIFFS_V2,
        "/api/v2/session/{sessionID}/turn-diffs/summary",
    ] {
        let uri = path.replace("{sessionID}", SESSION);
        let (status, body) = get(&mounted.routes, route(path), &uri).await;
        assert_eq!(status, 200, "{uri}: {body}");
        assert_eq!(body.as_array().unwrap().len(), 1, "{uri}: {body}");
        assert_eq!(body[0]["turnIndex"], 2.0, "{uri}: {body}");
        assert_eq!(body[0]["messageID"], "m1", "{uri}: {body}");
    }
}

#[tokio::test]
async fn turn_diffs_filter_by_inclusive_turn_range() {
    let mut messages = sample_messages();
    messages.insert(0, support::user_message("m0", "read the note"));
    let mounted = mount_with_messages(true, messages).await;
    assert!(support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await);
    let file = mounted.dir.path().join("note.txt");
    std::fs::write(&file, "alpha\ngamma\n").unwrap();
    mounted
        .runtime
        .context()
        .emit::<PostToolUseHook>(post_tool_use(&mounted.session(), &file))
        .expect("emit post tool use");
    wait_for_effects(&mounted.history, 1).await;

    for query in ["from=2", "from=2&to=2", "to=2"] {
        let uri = format!("/api/v2/session/{SESSION}/turn-diffs?{query}");
        let (status, body) = get(&mounted.routes, route(TURN_DIFFS_V2), &uri).await;
        assert_eq!(status, 200, "{uri}: {body}");
        assert_eq!(body.as_array().unwrap().len(), 1, "{uri}: {body}");
        assert_eq!(body[0]["turnIndex"], 2.0, "{uri}: {body}");
    }
    for query in ["to=1", "from=3"] {
        let uri = format!("/api/v2/session/{SESSION}/turn-diffs?{query}");
        let (status, body) = get(&mounted.routes, route(TURN_DIFFS_V2), &uri).await;
        assert_eq!(status, 200, "{uri}: {body}");
        assert_eq!(body, serde_json::json!([]), "{uri}: {body}");
    }
    for query in ["from=0", "to=0", "from=3&to=2"] {
        let uri = format!("/api/v2/session/{SESSION}/turn-diffs?{query}");
        let (status, body) = get(&mounted.routes, route(TURN_DIFFS_V2), &uri).await;
        assert_eq!(status, 400, "{uri}: {body}");
        assert_eq!(
            body["error"]["error_code"], "session.invalid_request",
            "{uri}: {body}"
        );
    }
}

/// 检查点与恢复都是空操作：文件历史已经是逐条落库的事实，两者只要求成功返回。
#[tokio::test]
async fn checkpoint_and_restore_are_noops_on_the_registered_service() {
    let mounted = mount(true).await;
    assert!(support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await);
    let service = mounted
        .history
        .service
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|service| service.service_key())
        .expect("file-backup 应把变更服务注册进 session-history");
    assert_eq!(service, "file", "注册的 service_key 为 file");
    let ctx = CheckpointCtx {
        message_id: MessageId("m1".to_string()),
        reason: "user_message".to_string(),
        label: None,
        cut_message_id: None,
        step_id: None,
    };
    // 借用注册表里的服务调用检查点与恢复钩子（Box 持有所有权，这里只取引用）。
    let guard = mounted
        .history
        .service
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let service = guard.as_ref().expect("registered service");
    service
        .checkpoint(&mounted.session(), &ctx)
        .expect("checkpoint succeeds");
    service
        .restore(&mounted.session())
        .expect("restore succeeds");
}

/// `tool.execute.result` 是真实运行时的编辑来源：发该事件即建立记录；同一 `tool_use_id` 再发
/// `PostToolUse` 不会产生第二行。
/// 未显式配置备份根目录时，真实插件栈把备份写到「数据库同目录的 `file-history`」，
/// 而不是系统临时目录（生产上是 `<data-dir>/.cac/file-history`）。
#[tokio::test]
async fn unconfigured_backup_root_follows_the_history_database() {
    codeagent_plugin_environment_management::ensure_test_environment();
    let dir = tempfile::tempdir().expect("tempdir");
    let config = FileBackupConfig {
        db_path: Some(dir.path().join("data").join("file_history.db")),
        backup_root: None,
    };
    let mounted = mount_with_config(false, sample_messages(), dir, config).await;
    let file = mounted.dir.path().join("note.txt");
    std::fs::write(&file, "alpha\ngamma\n").expect("write edited file");

    mounted
        .runtime
        .context()
        .emit::<ToolResultEvent>(tool_result_notice(&mounted.session(), &file, "toolu_1"))
        .expect("emit tool result");
    wait_for_effects(&mounted.history, 1).await;

    let default_root = mounted.dir.path().join("data").join("file-history");
    let session_dir = default_root.join(SESSION);
    assert!(
        session_dir.is_dir(),
        "缺省备份根目录应该是数据库同目录的 file-history"
    );
    let backups: Vec<String> = std::fs::read_dir(&session_dir)
        .expect("session backup directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(backups.len(), 1, "一次编辑写一份备份：{backups:?}");
    assert!(
        backups[0].contains('@') && backups[0].ends_with("v1"),
        "备份名是 {{hash}}@v{{n}}：{backups:?}"
    );
}

#[tokio::test]
async fn tool_result_event_records_once_and_dedupes_post_tool_use() {
    let mounted = mount(true).await;
    assert!(support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await);
    let file = mounted.dir.path().join("note.txt");
    std::fs::write(&file, "alpha\ngamma\n").expect("write edited file");

    mounted
        .runtime
        .context()
        .emit::<ToolResultEvent>(tool_result_notice(&mounted.session(), &file, "toolu_1"))
        .expect("emit tool result");
    wait_for_effects(&mounted.history, 1).await;

    // 同一次工具调用的 `PostToolUse` 随后到达：判重跳过，不写第二行。
    mounted
        .runtime
        .context()
        .emit::<PostToolUseHook>(post_tool_use(&mounted.session(), &file))
        .expect("emit post tool use");
    // 给第二条来源留出派发时间再断言条数没有增长。
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        recorded_effects(&mounted.history),
        1,
        "同一 (session, tool_use) 只登记一条变更"
    );

    let backup = mounted
        .runtime
        .context()
        .service_snapshot::<FileBackupService>()
        .expect("FileBackupService");
    let files = backup
        .api
        .get_session_files(&mounted.session())
        .expect("session files");
    assert_eq!(files.len(), 1, "同一工具调用只写一行记录");
    assert_eq!(files[0].file_path, file);
    let turns = backup
        .api
        .get_turn_diffs(&mounted.session())
        .expect("turn diffs");
    assert_eq!(turns.len(), 1, "只统计一次变更");
    assert_eq!(
        (
            turns[0].summary.stats.insertions,
            turns[0].summary.stats.deletions
        ),
        (1, 1),
        "重复事件不会把统计翻倍"
    );

    // 失败结果（`is_error`）不建立记录：多一次工具调用、文件内容不变。
    let mut failed = tool_result_notice(&mounted.session(), &file, "toolu_2");
    let failed_result = ToolInvocationResult::new(
        Arc::new(ToolCall {
            call_id: ToolCallId::new("toolu_2"),
            name: ToolName::new("Edit").expect("tool name"),
            arguments: serde_json::Value::Null,
        }),
        ToolAuthority::default()
            .caller(AgentId::new("agent-test"), mounted.session(), Vec::new())
            .expect("trusted caller")
            .reference(),
        Some(Arc::new(edit_arguments(&file))),
        None,
        Ok(ToolOutcome::Completed(ToolResult {
            is_error: true,
            ..ToolResult::text("edit failed")
        })),
        ToolExecutionState::Returned,
    );
    failed.result = Arc::new(failed_result);
    mounted
        .runtime
        .context()
        .emit::<ToolResultEvent>(failed)
        .expect("emit failed tool result");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        recorded_effects(&mounted.history),
        1,
        "业务失败的工具结果不登记文件变更"
    );
}

/// 构造一条 `Write` 的 `tool.execute.result` 通知（文件已由工具写入）。
fn write_tool_result_notice(
    session: &SessionId,
    file: &Path,
    tool_use_id: &str,
) -> ToolResultNotice {
    let caller = ToolAuthority::default()
        .caller(AgentId::new("agent-test"), session.clone(), Vec::new())
        .expect("trusted caller");
    let call = Arc::new(ToolCall {
        call_id: ToolCallId::new(tool_use_id),
        name: ToolName::new("Write").expect("tool name"),
        arguments: serde_json::Value::Null,
    });
    let arguments = serde_json::json!({
        "file_path": file.to_string_lossy(),
        "content": "brand new",
    });
    let result = ToolInvocationResult::new(
        call,
        caller.reference(),
        Some(Arc::new(arguments)),
        None,
        Ok(ToolOutcome::Completed(ToolResult::text("Wrote file"))),
        ToolExecutionState::Returned,
    )
    .with_file_edits(vec![ToolFileEdit::Created {
        path: file.to_string_lossy().into_owned(),
    }]);
    ToolResultNotice {
        invocation: ToolInvocationReference::new(),
        sequence: 1,
        result: Arc::new(result),
    }
}

/// 轮次内有 `Edit` / `Write` 必须发布 `session-management/file-history/updated`；没有文件变化的轮内检查点不发。
///
/// 走真实事件总线：`ToolResultEvent` 是被订阅的编辑来源，`checkpoint` 是每个 `TurnEnd` 的收口回调。
#[tokio::test]
async fn edits_publish_history_updated_and_empty_checkpoints_do_not() {
    let mounted = mount(true).await;
    assert!(support::http::wait_for_routes(&mounted.routes, ROUTE_COUNT).await);
    let published = capture_history_updates(&mounted).await;
    let file = mounted.dir.path().join("note.txt");
    std::fs::write(&file, "alpha\ngamma\n").expect("write edited file");

    // 轮次内编辑：必须发布一次，带本会话 ID。
    mounted
        .runtime
        .context()
        .emit::<ToolResultEvent>(tool_result_notice(&mounted.session(), &file, "toolu_1"))
        .expect("emit tool result");
    wait_for_effects(&mounted.history, 1).await;
    wait_for_updates(&published, 1).await;
    assert_eq!(
        published_sessions(&published),
        vec![mounted.session()],
        "轮次内有 Edit 必须发布 file-history/updated"
    );

    // 轮次内 `Write` 同样必须发布：换一个文件再写一次。
    let written = mounted.dir.path().join("fresh.txt");
    std::fs::write(&written, "brand new").expect("write created file");
    mounted
        .runtime
        .context()
        .emit::<ToolResultEvent>(write_tool_result_notice(
            &mounted.session(),
            &written,
            "toolu_2",
        ))
        .expect("emit write tool result");
    wait_for_effects(&mounted.history, 2).await;
    wait_for_updates(&published, 2).await;
    assert_eq!(
        published_sessions(&published),
        vec![mounted.session(), mounted.session()],
        "轮次内有 Write 也要发布"
    );

    // 轮次收口：这一轮之后没有新的文件变化，检查点不发布。
    let ctx = CheckpointCtx {
        message_id: MessageId("m2".to_string()),
        reason: "turn_end".to_string(),
        label: None,
        cut_message_id: None,
        step_id: Some("turn-1".to_string()),
    };
    mounted
        .history
        .service
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .expect("registered service")
        .checkpoint(&mounted.session(), &ctx)
        .expect("checkpoint succeeds");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        published_sessions(&published).len(),
        2,
        "没有文件变化的检查点不发布事件"
    );
}

/// 订阅 `session-management/file-history/updated`，返回已发布会话 ID 的收集器。
async fn capture_history_updates(mounted: &Mounted) -> Arc<Mutex<Vec<SessionId>>> {
    let published: Arc<Mutex<Vec<SessionId>>> = Arc::default();
    let captured = Arc::clone(&published);
    mounted
        .runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.file-history-updated",
                move |run: PluginRunContext, _: Arc<()>| {
                    let captured = Arc::clone(&captured);
                    async move {
                        run.on(Listener::<FileHistoryUpdatedEvent>::observer(
                            move |_, envelope: EventEnvelope<FileHistoryUpdatedPayload>| {
                                captured
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .push(envelope.session_id());
                                async { Ok(()) }
                            },
                        )
                        .options(ListenerOptions::global()))?;
                        Ok::<_, ResourceError>(())
                    }
                },
            ),
            (),
        )
        .await
        .expect("mount update recorder");
    published
}

/// 已发布的会话 ID（按发布顺序）。
fn published_sessions(published: &Arc<Mutex<Vec<SessionId>>>) -> Vec<SessionId> {
    published
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 等到至少 `expected` 条 `session-management/file-history/updated`（事件订阅是异步派发）。
async fn wait_for_updates(published: &Arc<Mutex<Vec<SessionId>>>, expected: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while published_sessions(published).len() < expected {
        assert!(
            tokio::time::Instant::now() < deadline,
            "没有收到 file-history/updated"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
