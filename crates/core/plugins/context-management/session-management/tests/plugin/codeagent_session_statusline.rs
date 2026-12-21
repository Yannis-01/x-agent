//! `session-statusline` 的业务与装配测试：真实栈（transcript + 内存后端 + session-meta + session）
//! 上验证 v2 端点的注册与错误映射，以及状态简报从其他插件取数、服务端没有来源的字段回退为
//! 请求体的值；再挂上真实的设置插件与记录规格的子进程替身，验证配置了 `statusLine` 时命令
//! 收到的标准输入、工作目录与端点的响应。

use super::support;
use super::support::http::call;
use agent_plugin_http::Method;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::session_statusline::{
    CommandOutput, CommandRequest, SessionStatusline, StatuslineError, StatuslineRunner,
    StatuslineUsage, SubprocessStatuslineRunner, response_for,
};
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_statusline::SessionStatuslinePlugin;
use codeagent_plugin_storage::{StorageConfig, StoragePlugin};
use codeagent_plugin_workspace_management::{WorkspaceConfig, WorkspacePlugin, WorkspaceService};
use configuration_and_feature_flags_contracts::services::ConfigSchemaRegistry;
use configuration_and_feature_flags_contracts::settings::{FieldSpec, Registration};
use context_management_contracts::context::context_token_meter::{
    ContextWindowLimits, NormalizedTokenUsage,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::{CreateSessionParams, Message};
use context_management_contracts::session::session_meta::SetSessionMetaParams;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{
    Context, FiberHandle, FiberState, InjectSpec, Plugin, PluginRunContext, Runtime,
};
use core_contracts::{ModelRef, SessionId};
use core_wire::requests::session::{StatusLineRequest, StatusLineRequestContextWindow};
use core_wire::responses::session::StatusLineResponse;
use permission_contracts::{
    BoxFuture, QuerySessionPermissionMode, SessionModeQueryError, SessionPermissionModeQueryService,
};
use std::convert::Infallible;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use subprocess_contracts::{
    CancellationToken, CapturedStream, SubprocessEnvironment, SubprocessError, SubprocessExecutor,
    SubprocessExecutorService, SubprocessFuture, SubprocessHandle, SubprocessOutcome,
    SubprocessSpec, SubprocessStdin,
};

const STATUSLINE_V2: (Method, &str) = (Method::POST, "/api/v2/session/{session_id}/statusline");
const STATUSLINE_V1: (Method, &str) = (Method::POST, "/api/v1/session/{session_id}/statusline");
/// 装配用例里配置的状态栏命令：任何 shell 都能执行，本身不输出任何内容。
const COMMAND: &str = "printf hi";

/// 装配好的真实栈，以及记录路由的假 HTTP 服务。
struct Mounted {
    root: Context,
    routes: support::http::RecordedRoutes,
    _runtime: Runtime,
    _fibers: Vec<FiberHandle>,
}

impl Mounted {
    /// `http` 为真时挂记录路由的假 HTTP 服务；`permission` 为 `Some` 时在状态栏插件之前
    /// 发布这个权限模式查询替身。
    async fn start(
        dir: &Path,
        http: bool,
        permission: Option<SessionPermissionModeQueryService>,
    ) -> Self {
        let (runtime, root) = support::runtime();
        let routes = support::http::RecordedRoutes::default();
        let mut fibers = Vec::new();
        if http {
            fibers.push(
                root.plugin(
                    support::http::FakeHttpPlugin {
                        routes: routes.clone(),
                    },
                    (),
                )
                .await
                .unwrap(),
            );
        }
        fibers.push(root.plugin(Transcript::new(), ()).await.unwrap());
        root.service_snapshot::<TranscriptService>()
            .unwrap()
            .api
            .register_store(Box::new(support::InMemoryBackend::new()))
            .unwrap();
        fibers.push(
            root.plugin(
                SessionMetaPlugin,
                SessionMetaConfig {
                    db_path: Some(dir.join("session_meta.db")),
                    ..Default::default()
                },
            )
            .await
            .unwrap(),
        );
        fibers.push(
            root.plugin(SessionPlugin, support::test_config(dir))
                .await
                .unwrap(),
        );
        if let Some(permission) = permission.map(Arc::new) {
            fibers.push(
                root.plugin(PermissionPlugin { permission }, ())
                    .await
                    .unwrap(),
            );
        }
        fibers.push(root.plugin(SessionStatuslinePlugin, ()).await.unwrap());
        assert_eq!(
            fibers.last().unwrap().ready().await.unwrap().state,
            FiberState::Active
        );
        Self {
            root,
            routes,
            _runtime: runtime,
            _fibers: fibers,
        }
    }
}

/// 直接用会话服务建一个会话；`prompt` 为 `Some` 时追加一条同文本的 user 消息。
async fn create(root: &Context, prompt: Option<&str>) -> SessionId {
    let sessions = root.service_snapshot::<SessionService>().unwrap();
    let id = sessions
        .api
        .create_session(CreateSessionParams::default())
        .await
        .unwrap()
        .context
        .session_id;
    if let Some(prompt) = prompt {
        sessions
            .api
            .append_message(&id, support::user_message("m1", prompt), None)
            .await
            .unwrap();
        let meta = root
            .service_snapshot::<context_management_contracts::session::service::SessionMetaService>(
            )
            .unwrap();
        meta.api
            .set_session_meta(SetSessionMetaParams {
                session_id: id.clone(),
                plugin_name: "session-meta-title".to_owned(),
                name: "first_prompt".to_owned(),
                value: serde_json::json!(prompt),
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .unwrap();
    }
    id
}

/// 发布选模假件：任意会话都解析到模型 `main`。返回的句柄须由调用方持有到测试结束。
async fn publish_selector(root: &Context) -> FiberHandle {
    root.plugin(SelectorPlugin, ()).await.unwrap()
}

/// 发布选模假件的插件。
struct SelectorPlugin;

impl Plugin for SelectorPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.session-statusline.fake-selector"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(crate::support::fake_model::fixed_selector(
            support::model_ref("main"),
        )))
        .map_err(std::io::Error::other)
        .map(|_| ())
    }
}

/// 按请求体 JSON 解析一份状态简报请求。
fn request(json: serde_json::Value) -> StatusLineRequest {
    serde_json::from_value(json).unwrap()
}

/// 用量数据替身：按脚本返回最近一次 API 用量、当前占用与上下文窗口，并记录收到的消息数。
struct FakeUsage {
    last: Option<NormalizedTokenUsage>,
    current: Option<u64>,
    window: Option<ContextWindowLimits>,
    seen_messages: Arc<std::sync::Mutex<Vec<usize>>>,
}

impl StatuslineUsage for FakeUsage {
    fn last_usage(
        &self,
        _session_id: &SessionId,
        messages: &[Message],
    ) -> Option<NormalizedTokenUsage> {
        self.seen_messages.lock().unwrap().push(messages.len());
        self.last
    }

    fn window(&self, _session_id: &SessionId, _model: &ModelRef) -> Option<ContextWindowLimits> {
        self.window
    }

    fn current_usage<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _messages: &'a [Message],
        _model: &'a ModelRef,
    ) -> BoxFuture<'a, Option<u64>> {
        Box::pin(async move { self.current })
    }
}

/// 固定结论的权限模式查询：`Ok` 为当前模式 ID。
struct FixedMode(&'static str);

impl QuerySessionPermissionMode for FixedMode {
    fn get_session_permission_mode<'a>(
        &'a self,
        _session_id: String,
    ) -> BoxFuture<'a, Result<String, SessionModeQueryError>> {
        Box::pin(async move { Ok(self.0.to_owned()) })
    }
}

/// 发布权限模式查询替身的插件。
struct PermissionPlugin {
    permission: Arc<SessionPermissionModeQueryService>,
}

impl Plugin for PermissionPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.session-statusline.fake-permission"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::clone(&self.permission))
            .map_err(std::io::Error::other)
            .map(|_| ())
    }
}

#[tokio::test]
async fn the_statusline_route_is_registered_on_v2_only() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path(), true, None).await;

    assert!(
        support::http::wait_for_route(&mounted.routes, STATUSLINE_V2.0.clone(), STATUSLINE_V2.1)
            .await,
        "状态栏端点应注册完"
    );
    assert!(
        mounted
            .routes
            .router(STATUSLINE_V2.0.clone(), STATUSLINE_V2.1)
            .is_some(),
        "状态栏端点应在 v2 注册"
    );
    assert!(
        mounted
            .routes
            .router(STATUSLINE_V1.0.clone(), STATUSLINE_V1.1)
            .is_none(),
        "状态栏端点只在 v2 提供"
    );
}

#[tokio::test]
async fn the_plugin_starts_without_http_and_waits_for_the_session_service() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path(), false, None).await;
    assert!(mounted.routes.is_empty(), "没有 HTTP 服务时不注册端点");

    let (runtime, root) = support::runtime();
    let fiber = root.plugin(SessionStatuslinePlugin, ()).await.unwrap();
    assert_eq!(
        fiber.ready().await.unwrap().state,
        FiberState::Pending,
        "会话服务是必需依赖：缺席时保持等待"
    );
    drop(fiber);
    drop(root);
    drop(runtime);
}

#[tokio::test]
async fn an_unknown_session_is_404_and_a_malformed_id_is_400() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path(), true, None).await;

    let (status, body) = call(
        &mounted.routes,
        STATUSLINE_V2,
        "/api/v2/session/00000000-0000-4000-8000-000000000000/statusline",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 404_u16, "{body}");
    assert_eq!(body["error"]["code"], "not_found", "{body}");
    assert_eq!(body["error"]["message"], "Session not found");

    let (status, body) = call(
        &mounted.routes,
        STATUSLINE_V2,
        "/api/v2/session/not-a-session-id/statusline",
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, 400_u16, "{body}");
    assert_eq!(body["error"]["code"], "invalid_request", "{body}");
}

#[tokio::test]
async fn a_body_with_an_unknown_field_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path(), true, None).await;
    let id = create(&mounted.root, None).await;

    let (status, body) = call(
        &mounted.routes,
        STATUSLINE_V2,
        &format!("/api/v2/session/{id}/statusline"),
        Some(serde_json::json!({ "colour": "red" })),
    )
    .await;
    assert_eq!(status, 400_u16, "{body}");
}

#[tokio::test]
async fn without_a_configured_command_the_endpoint_reports_failure() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path(), true, None).await;
    let id = create(&mounted.root, None).await;

    let (status, body) = call(
        &mounted.routes,
        STATUSLINE_V2,
        &format!("/api/v2/session/{id}/statusline"),
        Some(serde_json::json!({ "vimMode": "NORMAL" })),
    )
    .await;

    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body, serde_json::json!({ "succeeded": false }), "{body}");
}

#[tokio::test]
async fn the_brief_takes_its_values_from_other_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(
        dir.path(),
        false,
        Some(SessionPermissionModeQueryService::new(Arc::new(FixedMode(
            "plan",
        )))),
    )
    .await;
    publish_selector(&mounted.root).await;
    let id = create(&mounted.root, Some("T")).await;
    let seen_messages = Arc::default();
    let statusline = SessionStatusline::new(
        mounted.root.service_snapshot::<SessionService>().unwrap(),
        mounted.root.clone(),
    )
    .with_permission_mode_query(
        mounted
            .root
            .service_snapshot::<SessionPermissionModeQueryService>()
            .unwrap(),
    )
    .with_usage(Arc::new(FakeUsage {
        last: Some(NormalizedTokenUsage {
            input_tokens: 100_u64,
            output_tokens: 20_u64,
            cache_creation_input_tokens: 0_u64,
            cache_read_input_tokens: 30_u64,
        }),
        current: Some(150_u64),
        window: Some(ContextWindowLimits {
            context_window: 1_000_u64,
            max_input: 900_u64,
            max_output: 100_u64,
        }),
        seen_messages: Arc::clone(&seen_messages),
    }));

    let brief = statusline
        .brief(
            &id,
            request(serde_json::json!({
                "vimMode": "NORMAL",
                "model": "client-model",
            })),
        )
        .await
        .unwrap();

    assert_eq!(brief.session_name.as_deref(), Some("T"));
    assert_eq!(brief.permission_mode.as_deref(), Some("plan"));
    assert_eq!(
        brief.model.as_deref(),
        Some("main"),
        "模型取自模型选择器，覆盖请求体的值"
    );
    assert_eq!(brief.vim_mode.as_deref(), Some("NORMAL"));
    assert_eq!(brief.exceeds200k_tokens, Some(false));
    assert_eq!(
        brief.context_window,
        Some(StatusLineRequestContextWindow {
            total_input_tokens: Some(130.0_f64),
            total_output_tokens: Some(20.0_f64),
            context_window_size: Some(1_000.0_f64),
            current_usage: Some(150.0_f64),
            used_percentage: Some(15.0_f64),
            remaining_percentage: Some(85.0_f64),
            additional_properties: Default::default(),
        })
    );
    assert_eq!(brief.cost, None, "成本统计没有服务端来源");
    assert_eq!(brief.added_dirs, None, "额外工作目录没有服务端来源");
    assert_eq!(
        seen_messages.lock().unwrap().as_slice(),
        [1_usize],
        "用量按会话当前的消息序列读取"
    );
}

#[tokio::test]
async fn the_brief_flags_responses_over_200k_tokens_and_skips_percentages_without_a_window() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path(), false, None).await;
    publish_selector(&mounted.root).await;
    let id = create(&mounted.root, None).await;
    let statusline = SessionStatusline::new(
        mounted.root.service_snapshot::<SessionService>().unwrap(),
        mounted.root.clone(),
    )
    .with_usage(Arc::new(FakeUsage {
        last: Some(NormalizedTokenUsage {
            input_tokens: 200_000_u64,
            output_tokens: 1_u64,
            cache_creation_input_tokens: 0_u64,
            cache_read_input_tokens: 0_u64,
        }),
        current: Some(0_u64),
        window: Some(ContextWindowLimits {
            context_window: 0_u64,
            max_input: 0_u64,
            max_output: 0_u64,
        }),
        seen_messages: Arc::default(),
    }));

    let brief = statusline
        .brief(&id, request(serde_json::json!({})))
        .await
        .unwrap();

    assert_eq!(brief.exceeds200k_tokens, Some(true));
    let window = brief.context_window.unwrap();
    assert_eq!(window.used_percentage, None, "窗口为 0 时不计算百分比");
    assert_eq!(window.remaining_percentage, None);
    assert_eq!(window.context_window_size, Some(0.0_f64));
}

#[tokio::test]
async fn the_brief_keeps_request_values_when_no_plugin_supplies_them() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path(), false, None).await;
    let id = create(&mounted.root, None).await;
    let statusline = SessionStatusline::new(
        mounted.root.service_snapshot::<SessionService>().unwrap(),
        mounted.root.clone(),
    );

    let brief = statusline
        .brief(
            &id,
            request(serde_json::json!({
                "model": "client-model",
                "permissionMode": "default",
            })),
        )
        .await
        .unwrap();

    assert_eq!(brief.model.as_deref(), Some("client-model"));
    assert_eq!(brief.permission_mode.as_deref(), Some("default"));
    assert_eq!(brief.context_window, None);
    assert_eq!(brief.exceeds200k_tokens, None);
}

#[tokio::test]
async fn the_brief_rejects_an_unknown_session() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path(), false, None).await;
    let statusline = SessionStatusline::new(
        mounted.root.service_snapshot::<SessionService>().unwrap(),
        mounted.root.clone(),
    );

    let missing = SessionId::from("00000000-0000-4000-8000-000000000000");
    assert!(matches!(
        statusline
            .brief(&missing, request(serde_json::json!({})))
            .await,
        Err(StatuslineError::NotFound)
    ));
}

/// 子进程执行器替身：记录收到的规格，按脚本返回结果，不启动任何进程。`hang` 为真时「进程」
/// 一直不退出，直到被终止。
#[derive(Default)]
struct FakeProcess {
    specs: Mutex<Vec<RecordedSpec>>,
    result: Mutex<Option<Result<SubprocessOutcome, SubprocessError>>>,
    hang: bool,
    terminated: Arc<Mutex<bool>>,
}

/// 替身收到的一次进程规格。
#[derive(Clone, Debug)]
struct RecordedSpec {
    program: PathBuf,
    args: Vec<OsString>,
    cwd: PathBuf,
    env: SubprocessEnvironment,
    stdin: Vec<u8>,
    cancellation: CancellationToken,
}

impl FakeProcess {
    /// 设定下一次进程的结果。
    fn finish(&self, result: Result<SubprocessOutcome, SubprocessError>) {
        *self.result.lock().unwrap() = Some(result);
    }

    /// 以退出码 `code` 结束、标准输出为 `stdout` 的结果。
    fn exit_with(code: i32, stdout: &str) -> Result<SubprocessOutcome, SubprocessError> {
        Ok(SubprocessOutcome {
            exit_code: Some(code),
            signal: None,
            stdout: CapturedStream {
                bytes: stdout.as_bytes().to_vec(),
                truncated: false,
                total_bytes: stdout.len() as u64,
            },
            stderr: CapturedStream::default(),
        })
    }

    /// 收到的全部规格。
    fn specs(&self) -> Vec<RecordedSpec> {
        self.specs.lock().unwrap().clone()
    }

    /// 「进程」是否被终止过。
    fn terminated(&self) -> bool {
        *self.terminated.lock().unwrap()
    }
}

impl SubprocessExecutor for FakeProcess {
    fn resolve_executable<'a>(
        &'a self,
        command: &'a OsStr,
        _env: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        Box::pin(async move {
            std::path::absolute(command).map_err(|_| SubprocessError::ExecutableNotFound {
                command: command.to_string_lossy().into_owned(),
            })
        })
    }

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        spec.validate()?;
        let SubprocessStdin::BytesIgnoringClosedInput(stdin) = &spec.stdin else {
            panic!("status line command input must be written to stdin");
        };
        self.specs.lock().unwrap().push(RecordedSpec {
            program: spec.program,
            args: spec.args,
            cwd: spec.cwd,
            env: spec.env,
            stdin: stdin.clone(),
            cancellation: spec.cancellation,
        });
        let result = self
            .result
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Self::exit_with(0, ""));
        Ok(Arc::new(FakeHandle {
            result,
            hang: self.hang.then(|| Arc::new(tokio::sync::Notify::new())),
            terminated: Arc::clone(&self.terminated),
        }))
    }
}

/// 替身启动的「进程」：等待时返回设定的结果。
struct FakeHandle {
    result: Result<SubprocessOutcome, SubprocessError>,
    /// 为 `Some` 时进程挂起：等到退出通知后才返回结果。
    hang: Option<Arc<tokio::sync::Notify>>,
    terminated: Arc<Mutex<bool>>,
}

impl SubprocessHandle for FakeHandle {
    fn wait(&self) -> SubprocessFuture<'_, SubprocessOutcome> {
        Box::pin(async move {
            if let Some(finished) = &self.hang {
                finished.notified().await;
            }
            self.result.clone()
        })
    }

    fn terminate(&self) -> SubprocessFuture<'_, ()> {
        Box::pin(async move {
            *self.terminated.lock().unwrap() = true;
            if let Some(finished) = &self.hang {
                finished.notify_waiters();
            }
            Ok(())
        })
    }
}

/// 发布子进程替身的插件。
struct ExecutorPlugin(Arc<FakeProcess>);

impl Plugin for ExecutorPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.session-statusline.fake-executor"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SubprocessExecutorService::from_shared(
            Arc::clone(&self.0) as Arc<dyn SubprocessExecutor>,
        )))
        .map_err(std::io::Error::other)
        .map(|_| ())
    }
}

/// 用户设置文件的内容：`statusLine` 取给定的对象，`disableAllHooks` 为 `Some` 时一并写入。
fn user_settings(status_line: serde_json::Value, disable_all_hooks: Option<bool>) -> String {
    let mut settings = serde_json::Map::new();
    settings.insert("statusLine".into(), status_line);
    if let Some(disabled) = disable_all_hooks {
        settings.insert("disableAllHooks".into(), disabled.into());
    }
    serde_json::Value::Object(settings).to_string()
}

/// 测试装配里 `workspace_management` 的形态。
#[derive(Clone, Copy)]
enum TrustSetup<'a> {
    /// 不挂 `workspace_management`：信任来源缺席，按未受信任处理。
    Absent,
    /// 挂 `workspace_management`，但会话工作目录没有登记信任。
    Untrusted,
    /// 挂 `workspace_management`，并把 `root` 登记为受信任（会话工作目录在它下面）。
    Trusted(&'a Path),
}

/// 挂载「真实设置插件 + 会话栈 + 状态栏插件 + 可选的 workspace_management」。`executor` 为
/// `Some` 时在状态栏插件之前发布子进程替身。`disable_all_hooks` 为真时替 hook 域登记
/// `disableAllHooks`（装配用例不挂 hooks 插件，而配置服务只返回已登记的字段）。`trust` 决定
/// 信任服务是否在场，以及目录是否已登记信任。
async fn start_with_settings(
    dir: &Path,
    settings: &str,
    executor: Option<Arc<FakeProcess>>,
    disable_all_hooks: bool,
    trust: TrustSetup<'_>,
) -> (support::mount::Stack, support::http::RecordedRoutes) {
    let routes = support::http::RecordedRoutes::default();
    let mut stack = support::mount::mount_stack(dir, Some(settings), Some(routes.clone())).await;
    let root = stack.runtime.context();
    if disable_all_hooks {
        root.service_snapshot::<ConfigSchemaRegistry>()
            .unwrap()
            .register_fields(Registration::new(
                "test-hooks",
                [FieldSpec::boolean("disableAllHooks").default_value(false)],
            ))
            .unwrap();
    }
    if let Some(process) = executor {
        stack
            .fibers
            .push(root.plugin(ExecutorPlugin(process), ()).await.unwrap());
    }
    // 信任判定由真实的 workspace_management 提供：它依赖基础存储与 HTTP 服务，先挂存储，
    // 再由 workspace 插件把信任状态写到本用例的临时文件。
    if let TrustSetup::Untrusted | TrustSetup::Trusted(_) = trust {
        stack.fibers.push(
            root.plugin(StoragePlugin, StorageConfig::default())
                .await
                .unwrap(),
        );
        stack.fibers.push(
            root.plugin(
                WorkspacePlugin,
                WorkspaceConfig {
                    database_path: dir.join("workspace_management.db"),
                    session_directory_source: None,
                },
            )
            .await
            .unwrap(),
        );
        if let TrustSetup::Trusted(trusted_root) = trust {
            let work = trusted_root.join("work");
            std::fs::create_dir_all(&work).unwrap();
            stack
                .service::<WorkspaceService>()
                .set_trust(&work, true)
                .await
                .unwrap();
        }
    }
    stack
        .fibers
        .push(root.plugin(SessionStatuslinePlugin, ()).await.unwrap());
    assert!(
        support::http::wait_for_route(&routes, STATUSLINE_V2.0.clone(), STATUSLINE_V2.1).await,
        "状态栏端点应注册完"
    );
    (stack, routes)
}

/// 在真实会话栈上建一个带首条消息 `T` 的会话并调用状态栏端点；返回状态码、响应体与会话 ID。
/// 会话的工作目录是 `dir` 下新建的 `work`：状态栏命令在那里执行，配置也按它读取，所以用例
/// 不受仓库自己的项目级设置影响。
async fn call_statusline(
    stack: &support::mount::Stack,
    routes: &support::http::RecordedRoutes,
    dir: &Path,
) -> (u16, serde_json::Value, SessionId) {
    let root = stack.runtime.context();
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let sessions = root.service_snapshot::<SessionService>().unwrap();
    let id = sessions
        .api
        .create_session(CreateSessionParams {
            cwd: Some(work),
            ..Default::default()
        })
        .await
        .unwrap()
        .context
        .session_id;
    sessions
        .api
        .append_message(&id, support::user_message("m1", "T"), None)
        .await
        .unwrap();
    let meta = root
        .service_snapshot::<context_management_contracts::session::service::SessionMetaService>()
        .unwrap();
    meta.api
        .set_session_meta(SetSessionMetaParams {
            session_id: id.clone(),
            plugin_name: "session-meta-title".to_owned(),
            name: "first_prompt".to_owned(),
            value: serde_json::json!("T"),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .unwrap();
    let (status, body) = call(
        routes,
        STATUSLINE_V2,
        &format!("/api/v2/session/{id}/statusline"),
        Some(serde_json::json!({ "sessionName": "client" })),
    )
    .await;
    (status, body, id)
}

#[tokio::test]
async fn a_configured_command_receives_the_brief_and_its_stdout_is_returned() {
    let dir = tempfile::tempdir().unwrap();
    let process = Arc::new(FakeProcess::default());
    process.finish(FakeProcess::exit_with(0, "  hi\n"));
    let settings = user_settings(
        serde_json::json!({ "type": "command", "command": COMMAND, "padding": 0 }),
        None,
    );
    let (stack, routes) = start_with_settings(
        dir.path(),
        &settings,
        Some(Arc::clone(&process)),
        false,
        TrustSetup::Trusted(dir.path()),
    )
    .await;

    let (status, body, id) = call_statusline(&stack, &routes, dir.path()).await;

    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(
        body,
        serde_json::json!({ "output": "hi", "succeeded": true, "command": COMMAND }),
        "{body}"
    );
    let specs = process.specs();
    assert_eq!(specs.len(), 1_usize, "命令只执行一次");
    let spec = &specs[0];
    let brief: StatusLineRequest = serde_json::from_slice(&spec.stdin).unwrap();
    assert_eq!(
        brief.session_name.as_deref(),
        Some("T"),
        "标准输入是服务端组装后的简报，不是请求体"
    );
    assert_eq!(spec.args.last(), Some(&OsString::from(COMMAND)));
    assert!(
        matches!(
            spec.program.file_stem().and_then(OsStr::to_str),
            Some("bash" | "powershell")
        ),
        "命令经 shell 执行：{}",
        spec.program.display()
    );
    let session = stack
        .service::<SessionService>()
        .api
        .get_session(&id)
        .await
        .unwrap();
    assert_eq!(
        spec.cwd,
        std::path::absolute(&session.info.directory).unwrap(),
        "命令在会话的工作目录里执行"
    );
    for name in ["CODEAGENT3_PROJECT_DIR", "CLAUDE_PROJECT_DIR"] {
        assert!(
            matches!(spec.env.get(&OsString::from(name)), Some(Some(_))),
            "{name} 应指向会话的工作目录"
        );
    }
}

#[tokio::test]
async fn a_failing_command_reports_failure_with_its_command() {
    let dir = tempfile::tempdir().unwrap();
    let process = Arc::new(FakeProcess::default());
    process.finish(FakeProcess::exit_with(1, "boom"));
    let settings = user_settings(
        serde_json::json!({ "type": "command", "command": COMMAND }),
        None,
    );
    let (stack, routes) = start_with_settings(
        dir.path(),
        &settings,
        Some(Arc::clone(&process)),
        false,
        TrustSetup::Trusted(dir.path()),
    )
    .await;

    let (status, body, _) = call_statusline(&stack, &routes, dir.path()).await;

    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(
        body,
        serde_json::json!({ "succeeded": false, "command": COMMAND }),
        "失败时省略标准输出"
    );
    assert_eq!(process.specs().len(), 1_usize);
}

#[tokio::test]
async fn disable_all_hooks_stops_the_configured_command() {
    let dir = tempfile::tempdir().unwrap();
    let process = Arc::new(FakeProcess::default());
    let settings = user_settings(
        serde_json::json!({ "type": "command", "command": COMMAND }),
        Some(true),
    );
    let (stack, routes) = start_with_settings(
        dir.path(),
        &settings,
        Some(Arc::clone(&process)),
        true,
        TrustSetup::Trusted(dir.path()),
    )
    .await;

    let (status, body, _) = call_statusline(&stack, &routes, dir.path()).await;

    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body, serde_json::json!({ "succeeded": false }), "{body}");
    assert!(
        process.specs().is_empty(),
        "停用全部 hooks 时不执行状态栏命令"
    );
}

#[tokio::test]
async fn without_a_subprocess_executor_a_configured_command_is_not_executed() {
    let dir = tempfile::tempdir().unwrap();
    let settings = user_settings(
        serde_json::json!({ "type": "command", "command": COMMAND }),
        None,
    );
    let (stack, routes) = start_with_settings(
        dir.path(),
        &settings,
        None,
        false,
        TrustSetup::Trusted(dir.path()),
    )
    .await;

    let (status, body, _) = call_statusline(&stack, &routes, dir.path()).await;

    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body, serde_json::json!({ "succeeded": false }), "{body}");
}

/// 会话工作目录未受信任时，配置了命令也不启动子进程：项目级 `.cac/settings.json` 里的命令
/// 与目录一样，只有用户信任了这个目录才执行。
#[tokio::test]
async fn an_untrusted_workspace_does_not_execute_the_configured_command() {
    let dir = tempfile::tempdir().unwrap();
    let process = Arc::new(FakeProcess::default());
    let settings = user_settings(
        serde_json::json!({ "type": "command", "command": COMMAND }),
        None,
    );
    let (stack, routes) = start_with_settings(
        dir.path(),
        &settings,
        Some(Arc::clone(&process)),
        false,
        TrustSetup::Untrusted,
    )
    .await;

    let (status, body, _) = call_statusline(&stack, &routes, dir.path()).await;

    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(
        body,
        serde_json::json!({ "succeeded": false }),
        "未受信任时按「未执行」返回，不给出命令与输出"
    );
    assert!(process.specs().is_empty(), "未受信任时不启动任何进程");
}

/// 没有挂载 `workspace_management` 时同样按未受信任处理：命令不执行。
#[tokio::test]
async fn without_a_trust_source_the_configured_command_is_not_executed() {
    let dir = tempfile::tempdir().unwrap();
    let process = Arc::new(FakeProcess::default());
    let settings = user_settings(
        serde_json::json!({ "type": "command", "command": COMMAND }),
        None,
    );
    let (stack, routes) = start_with_settings(
        dir.path(),
        &settings,
        Some(Arc::clone(&process)),
        false,
        TrustSetup::Absent,
    )
    .await;

    let (status, body, _) = call_statusline(&stack, &routes, dir.path()).await;

    assert_eq!(status, 200_u16, "{body}");
    assert_eq!(body, serde_json::json!({ "succeeded": false }), "{body}");
    assert!(process.specs().is_empty(), "没有信任来源时不执行命令");
}

#[tokio::test]
async fn a_command_that_does_not_finish_in_time_is_terminated_and_reports_failure() {
    let process = Arc::new(FakeProcess {
        hang: true,
        ..Default::default()
    });
    let runner = SubprocessStatuslineRunner::new(Arc::new(SubprocessExecutorService::from_shared(
        Arc::clone(&process) as Arc<dyn SubprocessExecutor>,
    )))
    .with_timeout(Duration::from_millis(50_u64));
    let cwd = std::path::absolute(PathBuf::from(".")).unwrap();

    let started = Instant::now();
    let result = runner
        .run(CommandRequest {
            command: "sleep 10",
            cwd: &cwd,
            stdin: b"{}",
        })
        .await;

    let timed_out = CommandOutput {
        exit_code: None,
        stdout: String::new(),
        timed_out: true,
        truncated: false,
    };
    assert_eq!(result, Ok(timed_out.clone()));
    assert!(process.terminated(), "超时的进程被终止");
    assert!(
        started.elapsed() < Duration::from_secs(5_u64),
        "不必等到命令自己退出"
    );
    assert_eq!(
        response_for("sleep 10", Ok(timed_out)),
        StatusLineResponse {
            output: None,
            succeeded: false,
            command: Some("sleep 10".to_owned()),
        }
    );
}

#[tokio::test]
async fn a_call_that_stops_waiting_cancels_the_command_it_started() {
    let process = Arc::new(FakeProcess {
        hang: true,
        ..Default::default()
    });
    let runner = SubprocessStatuslineRunner::new(Arc::new(SubprocessExecutorService::from_shared(
        Arc::clone(&process) as Arc<dyn SubprocessExecutor>,
    )))
    .with_timeout(Duration::from_secs(30_u64));
    let cwd = std::path::absolute(PathBuf::from(".")).unwrap();
    let mut running = Box::pin(runner.run(CommandRequest {
        command: "sleep 10",
        cwd: &cwd,
        stdin: b"{}",
    }));
    // 让命令启动并进入等待。
    tokio::select! {
        _ = &mut running => panic!("挂起的命令不会自己结束"),
        _ = tokio::time::sleep(Duration::from_millis(50_u64)) => {}
    }

    drop(running);

    let specs = process.specs();
    assert_eq!(specs.len(), 1_usize);
    assert!(
        specs[0].cancellation.is_cancelled(),
        "调用方不再等待时，取消它启动的进程"
    );
}
