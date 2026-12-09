//! `session-statusline` 的业务与装配测试：真实栈（transcript + 内存后端 + session-meta + session）
//! 上验证 v2 端点的注册与错误映射、未配置命令时的响应，以及状态简报从其他插件取数、
//! 服务端没有来源的字段回退为请求体的值。

use super::support;
use super::support::http::call;
use agent_plugin_http::Method;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::session_statusline::{
    SessionStatusline, StatuslineError, StatuslineUsage,
};
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_statusline::SessionStatuslinePlugin;
use context_management_contracts::context::context_token_meter::{
    ContextWindowLimits, NormalizedTokenUsage,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::{CreateSessionParams, Message};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{
    Context, FiberHandle, FiberState, InjectSpec, Plugin, PluginRunContext, Runtime,
};
use core_contracts::{ModelRef, SessionId};
use core_wire::requests::session::{StatusLineRequest, StatusLineRequestContextWindow};
use permission_contracts::{
    BoxFuture, QuerySessionPermissionMode, SessionModeQueryError, SessionPermissionModeQueryService,
};
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;

const STATUSLINE_V2: (Method, &str) = (Method::POST, "/api/v2/session/{session_id}/statusline");
const STATUSLINE_V1: (Method, &str) = (Method::POST, "/api/v1/session/{session_id}/statusline");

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

    fn current_usage(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _model: &ModelRef,
    ) -> Option<u64> {
        self.current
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
        support::http::wait_for_routes(&mounted.routes, 7_usize).await,
        "会话端点 6 个与状态栏端点 1 个都应注册完"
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
