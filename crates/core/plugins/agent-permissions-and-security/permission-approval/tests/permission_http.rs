//! 通过真实插件路由验证 SDK 权限接口的身份边界、设备令牌行为和服务缺席语义。

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{Method, StatusCode, header},
    response::Response,
};
use codeagent_plugin_http_server::HttpServerPlugin;
use codeagent_plugin_permission::contracts::permission::{
    AddAdditionalDirectory, AdditionalDirectory, AdditionalDirectorySource,
    ManageAdditionalDirectories, PermissionFuture, RemoveAdditionalDirectory,
};
use codeagent_plugin_permission::contracts::permission_rules::{
    AddPermissionRuleReceipt, AddPermissionRuleRequest, DeletePermissionRuleRequest,
    EditPermissionRules, ListPermissionRulesQuery, PermissionRuleItem, PermissionRuleValue,
    RuleBehavior,
};
use codeagent_plugin_permission::contracts::services::permission::AdditionalDirectoriesService;
use codeagent_plugin_permission::contracts::services::permission_rules::EditPermissionRulesService;
use codeagent_plugin_permission_approval::ApprovalConfig;
use codeagent_plugin_permission_approval::PermissionApprovalPlugin;
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    ExplainPermission, PermissionExplainFailure, PermissionExplainOutcome, PermissionExplanation,
    PermissionRisk,
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::ExplainPermissionService;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime, ServiceVisibility};
#[allow(dead_code)]
mod support;
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc};
use tower::ServiceExt;

struct Fixture {
    _runtime: Runtime,
    context: cordis_plugin_sdk::Context,
    router: Router,
}

fn rule_item() -> PermissionRuleItem {
    PermissionRuleItem {
        source: "localSettings".to_owned(),
        rule_behavior: RuleBehavior::Allow,
        rule_value: PermissionRuleValue {
            tool_name: "Bash".to_owned(),
            rule_content: Some("git status".to_owned()),
        },
        raw_rule_string: "Bash(git status)".to_owned(),
        editable: true,
    }
}

struct FakeRules;

impl EditPermissionRules for FakeRules {
    fn add_permission_rule(
        &self,
        request: AddPermissionRuleRequest,
    ) -> PermissionFuture<'_, AddPermissionRuleReceipt> {
        Box::pin(async move {
            let raw_rule_string = request.rule_value.raw_rule();
            Ok(AddPermissionRuleReceipt {
                success: true,
                rule: PermissionRuleItem {
                    source: "localSettings".to_owned(),
                    rule_behavior: request.behavior,
                    rule_value: request.rule_value,
                    raw_rule_string,
                    editable: true,
                },
            })
        })
    }

    fn delete_permission_rule(
        &self,
        _request: DeletePermissionRuleRequest,
    ) -> PermissionFuture<'_, bool> {
        Box::pin(async move { Ok(true) })
    }

    fn list_permission_rules(
        &self,
        _query: ListPermissionRulesQuery,
    ) -> PermissionFuture<'_, Vec<PermissionRuleItem>> {
        Box::pin(async move { Ok(vec![rule_item()]) })
    }
}

struct FakeDirectories;

impl ManageAdditionalDirectories for FakeDirectories {
    fn list_additional_directories<'a>(
        &'a self,
        _session_id: &'a str,
        _directory: Option<&'a std::path::Path>,
    ) -> PermissionFuture<'a, Vec<AdditionalDirectory>> {
        Box::pin(async move {
            Ok(vec![AdditionalDirectory {
                path: "/tmp/configured".into(),
                source: AdditionalDirectorySource::UserSettings,
            }])
        })
    }

    fn add_additional_directory(
        &self,
        request: AddAdditionalDirectory,
    ) -> PermissionFuture<'_, Vec<AdditionalDirectory>> {
        Box::pin(async move {
            Ok(vec![AdditionalDirectory {
                path: request.path,
                source: AdditionalDirectorySource::Session,
            }])
        })
    }

    fn remove_additional_directory(
        &self,
        _request: RemoveAdditionalDirectory,
    ) -> PermissionFuture<'_, Vec<AdditionalDirectory>> {
        Box::pin(async move { Ok(Vec::new()) })
    }
}

struct FakeExplainer;

impl ExplainPermission for FakeExplainer {
    fn explain_permission<'a>(
        &'a self,
        request_id: &'a str,
    ) -> PermissionFuture<'a, PermissionExplainOutcome> {
        Box::pin(async move {
            let outcome = if request_id == "known" {
                PermissionExplainOutcome::Generated(PermissionExplanation {
                    text: "runs git status".into(),
                    risk: PermissionRisk::Medium,
                    risk_desc: "reads the repository state".into(),
                })
            } else {
                PermissionExplainOutcome::Unavailable(PermissionExplainFailure::RequestNotFound)
            };
            Ok(outcome)
        })
    }
}

/// 发布规则编辑、工作目录和解释服务的替身，让路由可以验证成功路径。
struct FakeServices;

impl Plugin for FakeServices {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.permission-http-services"
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &()) -> Result<(), std::io::Error> {
        ctx.provide(Arc::new(EditPermissionRulesService::new(Arc::new(
            FakeRules,
        ))))
        .map_err(std::io::Error::other)?;
        ctx.provide(Arc::new(AdditionalDirectoriesService::new(Arc::new(
            FakeDirectories,
        ))))
        .map_err(std::io::Error::other)?;
        ctx.provide(Arc::new(ExplainPermissionService::new(Arc::new(
            FakeExplainer,
        ))))
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// 启动真实 HTTP 服务插件与审批插件；`with_services` 决定是否发布规则和目录服务替身。
async fn start(with_services: bool) -> Fixture {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    support::session::mount(&context).await;
    let http = context
        .plugin(
            HttpServerPlugin::bind("127.0.0.1:0".parse().expect("loopback address"))
                .expect("reserve the loopback port"),
            (),
        )
        .await
        .expect("HTTP server plugin");
    http.ready().await.expect("HTTP server ready");
    if with_services {
        let services = context
            .plugin(FakeServices, ())
            .await
            .expect("permission service fixtures");
        services
            .ready()
            .await
            .expect("permission service fixtures ready");
    }
    let plugin = context
        .plugin(PermissionApprovalPlugin, ApprovalConfig::default())
        .await
        .expect("approval plugin");
    plugin.ready().await.expect("approval plugin ready");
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
    }
}

/// 待审批列表携带与 asked 事件一致的 extras，消费者可以用同一份扩展数据处理列表和事件。
#[tokio::test]
async fn pending_list_carries_extras() {
    use codeagent_plugin_permission_approval::contracts::permission_approval::{
        AskCorrelation, AskPresentation, AskScope, CreateAskRequest, ManagePermissionApproval,
    };
    let fixture = start(true).await;
    // 通过 will_ask waterfall 补充 extras，和真实流程一致。
    fixture
        .context
        .spawn(
            cordis_plugin_sdk::PreparedPlugin::prepare(
                cordis_plugin_sdk::sdk::FunctionPlugin::new(
                    "extras-listener",
                    move |ctx: cordis_plugin_sdk::PluginRunContext, _: Arc<()>| async move {
                        ctx.on::<permission_contracts::PermissionRequestWillAsk>(
                            cordis_plugin_sdk::Listener::mapper(
                                |_, mut args: permission_contracts::PermissionAskExtrasArgs| async move {
                                    args.extras.insert(
                                        "subagent".into(),
                                        json!({ "team": "blue" }),
                                    );
                                    Ok(args)
                                },
                            )
                            .options(cordis_plugin_sdk::ListenerOptions::global()),
                        )
                        .unwrap();
                        Ok::<_, std::io::Error>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let approval = fixture
        .context
        .get::<codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService>()
        .unwrap();
    approval
        .call_async(|s, _| async move {
            s.create_permission_ask(CreateAskRequest {
                scope: AskScope {
                    subject: "alice".into(),
                    workspace: None,
                    session: Some("s".into()),
                    directory: None,
                },
                idempotency_key: "http-extras".into(),
                correlation: AskCorrelation {
                    category: "tool.execute".into(),
                    operation_id: "call-1".into(),
                    binding_digest: [1; 32],
                },
                presentation: AskPresentation {
                    title: "Confirm Bash".into(),
                    message: "Continue?".into(),
                    details: json!({
                        "tool": "Bash",
                        "arguments": {"command": "ls"},
                        "call_id": "call-1",
                    }),
                },
                timeout: None,
                always_plan: None,
                identity: None,
                extras: Default::default(),
            })
            .await
        })
        .await
        .unwrap()
        .unwrap();
    let (status, pending) = request(
        &fixture.router,
        Method::GET,
        "/api/v1/permission",
        Some(device()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert_eq!(pending.as_array().map(Vec::len), Some(1), "{pending}");
    assert_eq!(pending[0]["extras"]["subagent"]["team"], "blue");
}

async fn request(
    router: &Router,
    method: Method,
    path: &str,
    principal: Option<RequestPrincipal>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let mut request = builder.body(body).expect("valid request");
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
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the body");
    serde_json::from_slice(&bytes).expect("body is JSON")
}

fn device() -> RequestPrincipal {
    RequestPrincipal::Device {
        owner_id: "local-user".to_owned(),
    }
}

fn add_rule_body() -> Value {
    json!({
        "source": "localSettings",
        "ruleBehavior": "allow",
        "ruleValue": {"toolName": "Bash", "ruleContent": "git status"},
        "directory": "/tmp",
    })
}

fn delete_rule_body() -> Value {
    json!({
        "source": "localSettings",
        "ruleBehavior": "allow",
        "rawRuleString": "Bash(git status)",
        "directory": "/tmp",
    })
}

/// 无凭据时每条权限路由都由处理器兜底返回 401，错误码与宿主中间件一致。
#[tokio::test]
async fn plugin_routes_require_an_authenticated_identity() {
    let fixture = start(true).await;
    let cases = [
        (Method::GET, "/api/v1/permission", None),
        (Method::GET, "/api/v2/permission", None),
        (
            Method::POST,
            "/api/v1/permission/missing/reply",
            Some(json!({"reply": "once"})),
        ),
        (
            Method::POST,
            "/api/v2/permission/missing/reply",
            Some(json!({"reply": "once"})),
        ),
        (Method::GET, "/api/v2/permission/missing/explain", None),
        (Method::GET, "/api/v2/session/s1/working-directory", None),
        (
            Method::POST,
            "/api/v2/session/s1/working-directory",
            Some(json!({"path": "/tmp", "persist": false})),
        ),
        (
            Method::DELETE,
            "/api/v2/session/s1/working-directory",
            Some(json!({"path": "/tmp"})),
        ),
        (Method::GET, "/api/v2/permission/rules", None),
        (
            Method::POST,
            "/api/v2/permission/rules",
            Some(add_rule_body()),
        ),
        (
            Method::DELETE,
            "/api/v2/permission/rules",
            Some(delete_rule_body()),
        ),
    ];
    for (method, path, body) in cases {
        let (status, body) = request(&fixture.router, method, path, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
        assert_eq!(body["error"]["code"], "unauthorized", "{path}: {body}");
    }
}

/// 启动器和设备令牌都能读取待审批列表、规则和解释，也都能回复审批与修改工作目录；
/// 作用域校验由宿主中间件完成，插件只区分“已鉴别”和“未鉴别”。
#[tokio::test]
async fn launcher_and_device_principals_keep_the_previous_behavior() {
    let fixture = start(true).await;
    for principal in [RequestPrincipal::Launcher, device()] {
        for path in ["/api/v1/permission", "/api/v2/permission"] {
            let (status, pending) = request(
                &fixture.router,
                Method::GET,
                path,
                Some(principal.clone()),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{path}: {pending}");
            assert!(pending.is_array(), "{path}: {pending}");
        }

        let (status, rules) = request(
            &fixture.router,
            Method::GET,
            "/api/v2/permission/rules",
            Some(principal.clone()),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{rules}");
        assert!(rules["rules"].is_array(), "{rules}");

        let (status, explained) = request(
            &fixture.router,
            Method::GET,
            "/api/v2/permission/known/explain",
            Some(principal.clone()),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{explained}");
        assert_eq!(explained["success"], true, "{explained}");

        let (status, missing) = request(
            &fixture.router,
            Method::POST,
            "/api/v1/permission/missing/reply",
            Some(principal.clone()),
            Some(json!({"reply": "once"})),
        )
        .await;
        // SDK 回复接口是幂等的：不存在的请求按已处理返回 true，与 3.2 基线一致。
        assert_eq!(status, StatusCode::OK, "{missing}");
        assert_eq!(missing, true, "{missing}");

        let (status, added) = request(
            &fixture.router,
            Method::POST,
            "/api/v2/session/s1/working-directory",
            Some(principal.clone()),
            Some(json!({"path": "/tmp", "persist": false})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{added}");
        assert_eq!(added["directories"][0]["source"], "session", "{added}");

        let (status, listed) = request(
            &fixture.router,
            Method::GET,
            "/api/v2/session/s1/working-directory",
            Some(principal.clone()),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        assert_eq!(
            listed,
            json!({"directories": [{"path": "/tmp/configured", "source": "userSettings"}]}),
            "{listed}"
        );

        let (status, removed) = request(
            &fixture.router,
            Method::DELETE,
            "/api/v2/session/s1/working-directory",
            Some(principal.clone()),
            Some(json!({"path": "/tmp"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{removed}");
        assert_eq!(removed, json!({"directories": []}), "{removed}");
    }
}

/// 规则、工作目录和解释服务缺席时，处理器保留迁移前的 503 与 `permission.unavailable`。
#[tokio::test]
async fn absent_dependency_services_keep_the_unavailable_response() {
    let fixture = start(false).await;
    let cases = [
        (Method::GET, "/api/v2/permission/rules", None),
        (
            Method::POST,
            "/api/v2/permission/rules",
            Some(add_rule_body()),
        ),
        (
            Method::DELETE,
            "/api/v2/permission/rules",
            Some(delete_rule_body()),
        ),
        (Method::GET, "/api/v2/permission/known/explain", None),
        (Method::GET, "/api/v2/session/s1/working-directory", None),
        (
            Method::POST,
            "/api/v2/session/s1/working-directory",
            Some(json!({"path": "/tmp", "persist": false})),
        ),
        (
            Method::DELETE,
            "/api/v2/session/s1/working-directory",
            Some(json!({"path": "/tmp"})),
        ),
    ];
    for (method, path, body) in cases {
        let (status, body) = request(
            &fixture.router,
            method,
            path,
            Some(RequestPrincipal::Launcher),
            body,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
        assert_eq!(
            body["error"]["error_code"], "permission.unavailable",
            "{path}: {body}"
        );
    }
}
