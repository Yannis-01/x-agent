//! 用 Rust SDK 走 v2 接口验证五个对外权限事件：`permission.asked`、`permission.replied`、
//! `permission.timeout`、`permission.mode_changed`、`permission.rules_updated`。
//!
//! SDK 创建会话并订阅事件流；服务进程内按测试的指示发起工具调用。收到的事件必须能按 SDK 的类型解码。
//! 服务进程内另挂一个 Cordis 监听器，核对内部事件确实发到了 Cordis 事件总线。
use codeagent_plugin_http_server::{HttpRegistrar, Json, Method};
use codeagent_sdk::{
    ClientCredentials, EventData, ServerOptions, SseOptions, create_code_agent,
    generated::v2::Client,
    types::{
        events::{
            event::Event as SdkEvent,
            permission::{
                EventPermissionAskedProperties, EventPermissionModeChangedProperties,
                EventPermissionRepliedProperties, EventPermissionRepliedPropertiesEffectiveReply,
                EventPermissionRepliedPropertiesReply, EventPermissionRulesUpdatedProperties,
            },
        },
        requests::{
            event::EventSubscribeQuery,
            permission::{
                PermissionReplyQuery, PermissionReplyRequest, PermissionReplyRequestReply,
                PermissionRuleAddRequest, PermissionRuleAddRequestRuleBehavior,
                PermissionRuleAddRequestRuleValue, PermissionRuleAddRequestSource,
            },
            prompt::PermissionModeInput,
            session::{
                SessionCreateQuery, SessionCreateRequest, SessionUpdateQuery,
                SessionUpdateRequestV2,
            },
        },
    },
};
use cordis_rs::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::{CallContext, PluginId, ToolCallId};
use futures_util::StreamExt;
use permission_contracts::events::{
    EventEnvelope, PermissionRequestAsked, PermissionRequestAskedProperties,
    PermissionRequestEffectResolved, PermissionRequestEffectResolvedProperties,
    PermissionRequestResolved, PermissionRequestResolvedProperties, PermissionRequestTimedOut,
    PermissionRequestTimedOutProperties, PermissionRulesUpdated, PermissionRulesUpdatedProperties,
    PermissionSessionModeChanged, PermissionSessionModeChangedProperties,
};
use permission_contracts::{PermissionAskExtrasArgs, PermissionRequestWillAsk};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeSet,
    convert::Infallible,
    io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::time::timeout;
use tool_execution_contracts::{
    ToolAccessPolicy, ToolBodyOutput, ToolCall, ToolCallContext, ToolCatalog, ToolDefinition,
    ToolExecutor, ToolGateway, ToolName, ToolOutcome, ToolPreparation, ToolRawOutput,
    ToolRegistrationOptions, ToolRegistrationOwner, ToolResult, ToolSourceId,
};

const TOKEN: &str = "sdk-permission-events-token";
const FIXTURE_DATA: &str = "CODEAGENT_SDK_PERMISSION_EVENTS_DATA";
/// 服务端要求会话 ID 是 UUID 格式。
const SESSION: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f3";
/// SDK 每发起一次工具调用，就在这个目录下放一个名为 `call-<工具名>` 的文件。
const CALLS: &str = "calls";
/// 每次工具调用的结束状态写到这个目录，文件名是 `result-<工具名>.json`。
const RESULTS: &str = "results";
/// `--exact` name of a test in this file, whether it builds alone or as a module.
fn exact_test_name(name: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_owned(),
    }
}

/// 服务进程内 Cordis 监听器收到的内部事件，每行一条。
const CORDIS_LOG: &str = "permission-events-cordis.log";
/// 审批等待超时（毫秒）。
const WAIT_TIMEOUT_MS: u64 = 800;
const DEADLINE: Duration = Duration::from_secs(20);
/// 需要审批的工具。每种回复场景用一个独立的工具名，避免“始终允许”写入的规则影响后面的场景。
const TOOLS: [&str; 4] = ["AskOnce", "AskReject", "AskAlways", "AskTimeout"];
/// 测试数据目录；等待超时时用它读取服务进程内的监听记录。
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

struct NoTools;

impl core_bootstrap::mock_runtime::agent_loop::KernelTextGateway for NoTools {
    async fn invoke(
        &self,
        _: &core_bootstrap::mock_runtime::agent_loop::TextToolCall,
        _: Option<&core_contracts::ApprovalId>,
        _: core_contracts::CallContext,
    ) -> Result<
        core_bootstrap::mock_runtime::agent_loop::TextToolOutcome,
        core_contracts::ErrorCategory,
    > {
        panic!("the permission-event fixture model must not request tools")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credentials {
    app_id: String,
    api_key: String,
}

/// Mounts the admission routes consumed by the SDK launcher.
struct AuthFixturePlugin;

impl Plugin for AuthFixturePlugin {
    type Config = HttpRegistrar;
    type Input = HttpRegistrar;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.permission-events-auth"
    }

    fn prepare(&self, registrar: HttpRegistrar) -> Result<HttpRegistrar, Infallible> {
        Ok(registrar)
    }

    fn inject(&self, _: &HttpRegistrar) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        http: &HttpRegistrar,
    ) -> Result<(), Self::ApplyError> {
        for version in ["v1", "v2"] {
            http.register(
                &ctx,
                Method::POST,
                &format!("/api/{version}/auth/validate"),
                |Json(credentials): Json<Credentials>| async move {
                    let accepted = credentials.app_id == "test.codeagent.sdk"
                        && credentials.api_key == "fixture-key";
                    if accepted {
                        Json(json!({"success": true, "message": "OK"}))
                    } else {
                        Json(json!({
                            "success": false,
                            "message": "Denied",
                            "errorCode": "INVALID_CREDENTIALS"
                        }))
                    }
                },
            )?;
        }
        Ok(())
    }
}

/// 测试专用的 Cordis 插件：监听权限插件和审批插件发布的内部事件，并逐条写入日志文件。
/// 往每次询问里塞入固定的扩展数据，验证它随 `permission.asked` 到达 SDK。
struct ExtrasPlugin;

impl Plugin for ExtrasPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.permission-events-extras"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> Result<(), Self::ApplyError> {
        ctx.on::<PermissionRequestWillAsk>(
            Listener::mapper(|_, mut args: PermissionAskExtrasArgs| async move {
                args.extras.insert(
                    "subagent".into(),
                    json!({ "team": "blue", "origin": "sdk-fixture" }),
                );
                Ok(args)
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
        .map_err(io::Error::other)
    }
}

struct ListenerPlugin;

impl Plugin for ListenerPlugin {
    type Config = PathBuf;
    type Input = PathBuf;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.permission-events-listener"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        file: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        macro_rules! listen {
            ($event:ty, $properties:ty, $record:expr) => {{
                let file = file.clone();
                ctx.on::<$event>(
                    Listener::observer_sync(move |_, event: EventEnvelope<$properties>| {
                        let value: serde_json::Value = $record(&event);
                        let mut line = value.to_string();
                        line.push('\n');
                        let _ = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&file)
                            .and_then(|mut file| {
                                use std::io::Write;
                                file.write_all(line.as_bytes())
                            });
                        Ok(())
                    })
                    .options(ListenerOptions::global()),
                )
                .map_err(io::Error::other)?;
            }};
        }
        listen!(
            PermissionRequestAsked,
            PermissionRequestAskedProperties,
            |event: &EventEnvelope<PermissionRequestAskedProperties>| {
                json!({
                    "type": event.r#type,
                    "session_id": event.session_id,
                    "request_id": event.properties.request_id,
                    "tool": event.properties.tool,
                })
            }
        );
        listen!(
            PermissionRequestTimedOut,
            PermissionRequestTimedOutProperties,
            |event: &EventEnvelope<PermissionRequestTimedOutProperties>| {
                json!({
                    "type": event.r#type,
                    "request_id": event.properties.request_id,
                    "reason": event.properties.reason,
                })
            }
        );
        listen!(
            PermissionRequestResolved,
            PermissionRequestResolvedProperties,
            |event: &EventEnvelope<PermissionRequestResolvedProperties>| {
                json!({
                    "type": event.r#type,
                    "request_id": event.properties.request_id,
                    "outcome": event.properties.outcome,
                    "reply": event.properties.reply,
                })
            }
        );
        listen!(
            PermissionRequestEffectResolved,
            PermissionRequestEffectResolvedProperties,
            |event: &EventEnvelope<PermissionRequestEffectResolvedProperties>| {
                json!({
                    "type": event.r#type,
                    "request_id": event.properties.request_id,
                    "outcome": event.properties.outcome,
                    "effective_reply": event.properties.effective_reply,
                })
            }
        );
        listen!(
            PermissionSessionModeChanged,
            PermissionSessionModeChangedProperties,
            |event: &EventEnvelope<PermissionSessionModeChangedProperties>| {
                json!({
                    "type": event.r#type,
                    "session_id": event.session_id,
                    "mode": event.properties.mode,
                })
            }
        );
        listen!(
            PermissionRulesUpdated,
            PermissionRulesUpdatedProperties,
            |event: &EventEnvelope<PermissionRulesUpdatedProperties>| {
                json!({
                    "type": event.r#type,
                    "session_id": event.session_id,
                    "allow": event.properties.allow_rules,
                })
            }
        );
        Ok(())
    }
}

/// 子进程运行真实的服务端和 Cordis 运行时，登记需要审批的工具和一个内部事件监听器。
#[tokio::test]
async fn sdk_permission_events_child_host() {
    let Some(data) = std::env::var_os(FIXTURE_DATA) else {
        return;
    };
    let data = PathBuf::from(data);
    // 审批等待超时来自项目配置；把进程的工作目录切到数据目录，配置模块就会读到它。
    std::fs::create_dir_all(data.join(".cac")).unwrap();
    std::fs::write(
        data.join("settings.json"),
        json!({
            "permissionWaitTimeoutMs": WAIT_TIMEOUT_MS,
            "enterprise": {
                "providers": {
                    "fixture": {
                        "name": "Permission fixture",
                        "apiBaseUrl": "http://127.0.0.1:1/v1",
                        "apiKey": "fixture-key",
                        "mainModel": "fixture-model"
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    std::env::set_current_dir(&data).unwrap();
    std::fs::create_dir_all(data.join(CALLS)).unwrap();
    std::fs::create_dir_all(data.join(RESULTS)).unwrap();

    let mut service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let auth = service
        .mount_http_plugin(
            PluginId::from("test.permission-events-auth"),
            AuthFixturePlugin,
            |http| http,
        )
        .await
        .unwrap();
    auth.ready().await.unwrap();
    let runtime = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let scope = runtime.authority.root_scope();
    let access = Arc::new(
        ToolAccessPolicy::new(
            runtime
                .authority
                .caller("agent".into(), SESSION.into(), vec![])
                .unwrap(),
            scope.clone(),
            None,
            Default::default(),
        )
        .unwrap(),
    );
    for tool in TOOLS {
        runtime
            .service
            .register(
                &scope,
                ordinary_tool(tool),
                ToolRegistrationOptions::new(
                    ToolRegistrationOwner::new(),
                    ToolSourceId::new("test/ordinary").unwrap(),
                ),
            )
            .unwrap();
    }
    let listener = service
        .mount_plugin(
            PluginId::from("test.permission-events-listener"),
            ListenerPlugin,
            data.join(CORDIS_LOG),
        )
        .await
        .unwrap();
    listener.ready().await.unwrap();
    let extras = service
        .mount_plugin(
            PluginId::from("test.permission-events-extras"),
            ExtrasPlugin,
            (),
        )
        .await
        .unwrap();
    extras.ready().await.unwrap();

    let invoking = {
        let service = runtime.service.clone();
        tokio::spawn(async move {
            let mut handled = BTreeSet::new();
            loop {
                if let Ok(entries) = std::fs::read_dir(data.join(CALLS)) {
                    for entry in entries.flatten() {
                        let stem = entry.file_name().to_string_lossy().into_owned();
                        if !handled.insert(stem.clone()) {
                            continue;
                        }
                        let Some(tool) = stem.strip_prefix("call-").map(str::to_owned) else {
                            continue;
                        };
                        let service = Arc::clone(&service);
                        let access = Arc::clone(&access);
                        let result = data.join(RESULTS).join(format!("result-{tool}.json"));
                        tokio::spawn(async move {
                            let completed = invoke(&service, &access, &tool).await;
                            let _ = std::fs::write(
                                result,
                                json!({ "completed": completed }).to_string(),
                            );
                        });
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
    };
    // SDK 通过标准输出上的这一行判断服务端已就绪。
    println!(
        "{}",
        json!({
            "type": "codeagent.server.ready",
            "base_url": format!("http://{}", service.local_addr().unwrap()),
            "auth": {"scheme": "bearer", "token": TOKEN}
        })
    );
    service
        .serve_with_settings_models(NoTools, async move {
            let _ = invoking.await;
            std::future::pending::<()>().await;
        })
        .await
        .unwrap();
}

/// 以测试会话的名义调用一个工具，返回它是否执行完成。
async fn invoke(
    service: &Arc<tool_execution_contracts::ToolRuntimeService>,
    access: &ToolAccessPolicy,
    tool: &str,
) -> bool {
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(20),
        "subject".into(),
    );
    request.session_id = Some(SESSION.into());
    let context = ToolCallContext::new(request, access.clone()).unwrap();
    let call = ToolCall {
        call_id: ToolCallId::from(format!("call-{tool}")),
        name: ToolName::new(tool).unwrap(),
        arguments: json!({}),
    };
    let prepared = match service.prepare(call, context).await.unwrap() {
        ToolPreparation::Ready(prepared) => prepared,
        ToolPreparation::Finished(result) => {
            panic!("finished early: {:?}", result.outcome())
        }
    };
    let result = service.invoke(prepared).await.unwrap();
    matches!(result.outcome(), Ok(ToolOutcome::Completed(_)))
}

/// SDV for the five public permission events on the v2 event stream.
/// # Brief
/// Over v2 the SDK creates a `default`-mode session and subscribes to the event stream. It switches
/// the session mode, changes session rules, and triggers four tool calls that are answered once,
/// rejected, answered always and left to time out. Every public permission event decodes as its SDK
/// type, and the in-process listener sees the same facts on the Cordis bus.
#[tokio::test]
async fn sdv_sdk_receives_all_permission_events_over_v2() {
    let data = tempfile::tempdir().unwrap();
    let data_path = data.path().canonicalize().unwrap();
    DATA_DIR.get_or_init(|| data_path.clone());
    let mut options = ServerOptions::new(&data_path, &data_path);
    options.binary_path = Some(std::env::current_exe().unwrap());
    options.binary_args = [
        "--exact",
        exact_test_name("sdk_permission_events_child_host").as_str(),
        "--nocapture",
        "--",
    ]
    .map(Into::into)
    .into();
    options
        .env
        .insert(FIXTURE_DATA.into(), data_path.as_os_str().into());
    options
        .env
        .insert("CODEAGENT_ALLOW_INSECURE_MODEL_HTTP".into(), "1".into());
    options.timeout_ms = Some(20_000);
    options.credentials = Some(ClientCredentials {
        app_id: "test.codeagent.sdk".into(),
        api_key: "fixture-key".into(),
    });

    let agent = create_code_agent(options).await.unwrap();
    let v2 = agent.client.clone();
    let workspace = data_path.to_string_lossy().into_owned();
    let session = v2
        .session_create(
            // v2 创建会话时，路径放在 directory 查询参数里；workspace 是工作区标识。
            Some(&SessionCreateQuery {
                directory: Some(workspace.clone()),
                workspace: None,
            }),
            &SessionCreateRequest {
                session_id: Some(SESSION.into()),
                parent_id: None,
                title: None,
                agent: None,
                model: None,
                metadata: None,
                permission: None,
                // default 模式下每次工具调用都会发起审批。
                permission_mode: Some(PermissionModeInput::Default),
                workspace_id: None,
                set_current_as_parent: None,
                dispose_session_id: None,
            },
        )
        .await
        .unwrap()
        .data
        .expect("the session is created");
    assert_eq!(session.id, SESSION);

    let stream = v2
        .event_subscribe(
            Some(&EventSubscribeQuery {
                workspace: Some(workspace.clone()),
                directory: None,
                cursor: None,
            }),
            SseOptions::default(),
        )
        .await
        .unwrap();
    // 事件流在后台任务里持续读取，测试按需从通道取下一条。
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel::<SdkEvent>();
    tokio::spawn(async move {
        let mut stream = stream;
        // 连接帧、心跳等不是 SDK 业务事件，跳过；事件流结束时通道随之关闭。
        loop {
            let event = match stream.next().await {
                Some(Ok(EventData::Known(event))) => event,
                Some(Ok(EventData::Json(_))) => continue,
                _ => break,
            };
            let is_permission = matches!(
                &event,
                SdkEvent::EventPermissionAsked(_)
                    | SdkEvent::EventPermissionReplied(_)
                    | SdkEvent::EventPermissionTimeout(_)
                    | SdkEvent::EventPermissionModeChanged(_)
                    | SdkEvent::EventPermissionRulesUpdated(_)
            );
            if is_permission && sender.send(event).is_err() {
                break;
            }
        }
    });
    // permission.mode_changed：切换会话的权限模式。
    update(&v2, &workspace, Some(PermissionModeInput::Plan)).await;

    let changed = next_permission(&mut events, "permission.mode_changed (to plan)").await;
    let SdkEvent::EventPermissionModeChanged(changed) = changed else {
        panic!("expected permission.mode_changed, got {changed:?}");
    };
    assert_mode(&changed.properties, "plan");
    update(&v2, &workspace, Some(PermissionModeInput::Default)).await;
    let changed = next_permission(&mut events, "permission.mode_changed (to default)").await;
    let SdkEvent::EventPermissionModeChanged(changed) = changed else {
        panic!("expected permission.mode_changed, got {changed:?}");
    };
    assert_mode(&changed.properties, "default");

    // permission.rules_updated：经 v2 规则接口追加一条工作区级规则。规则针对一个这里不会调用的工具。
    v2.permission_rules_add(&PermissionRuleAddRequest {
        source: PermissionRuleAddRequestSource::LocalSettings,
        rule_behavior: PermissionRuleAddRequestRuleBehavior::Allow,
        rule_value: PermissionRuleAddRequestRuleValue {
            tool_name: "UnrelatedTool".into(),
            rule_content: None,
            additional_properties: Default::default(),
        },
        directory: Some(workspace.clone()),
        workspace: None,
    })
    .await
    .unwrap()
    .data
    .expect("the rule is added");
    let updated = next_permission(&mut events, "permission.rules_updated").await;
    let SdkEvent::EventPermissionRulesUpdated(updated) = updated else {
        panic!("expected permission.rules_updated, got {updated:?}");
    };
    assert_rules(&updated.properties);

    // permission.asked + permission.replied：允许一次。
    trigger(&data_path, "AskOnce").await;
    let once = next_asked(&mut events, "AskOnce").await.id;
    reply(&v2, &workspace, &once, PermissionReplyRequestReply::Once).await;
    assert_replied(
        &next_replied(&mut events).await,
        &once,
        EventPermissionRepliedPropertiesReply::Once,
        Some(EventPermissionRepliedPropertiesEffectiveReply::Once),
    );
    assert_result(&data_path, "AskOnce", true).await;

    // permission.replied：拒绝。
    trigger(&data_path, "AskReject").await;
    let rejected = next_asked(&mut events, "AskReject").await.id;
    reply(
        &v2,
        &workspace,
        &rejected,
        PermissionReplyRequestReply::Reject,
    )
    .await;
    assert_replied(
        &next_replied(&mut events).await,
        &rejected,
        EventPermissionRepliedPropertiesReply::Reject,
        Some(EventPermissionRepliedPropertiesEffectiveReply::Reject),
    );
    assert_result(&data_path, "AskReject", false).await;

    // permission.replied：始终允许。先收到不带实际生效回复的一条，长期授权生效后再收到一条。
    trigger(&data_path, "AskAlways").await;
    let always = next_asked(&mut events, "AskAlways").await.id;
    reply(
        &v2,
        &workspace,
        &always,
        PermissionReplyRequestReply::Always,
    )
    .await;
    assert_replied(
        &next_replied(&mut events).await,
        &always,
        EventPermissionRepliedPropertiesReply::Always,
        None,
    );
    assert_replied(
        &next_replied(&mut events).await,
        &always,
        EventPermissionRepliedPropertiesReply::Always,
        Some(EventPermissionRepliedPropertiesEffectiveReply::Always),
    );
    assert_result(&data_path, "AskAlways", true).await;

    // permission.timeout：不回复，等审批到期；随后按拒绝回复。
    trigger(&data_path, "AskTimeout").await;
    let expired = next_asked(&mut events, "AskTimeout").await.id;
    let timed_out = next_permission(&mut events, "permission.timeout").await;
    let SdkEvent::EventPermissionTimeout(timed_out) = timed_out else {
        panic!("expected permission.timeout, got {timed_out:?}");
    };
    assert_eq!(timed_out.properties.request_id, expired);
    assert!(!timed_out.properties.reason.is_empty());
    assert_replied(
        &next_replied(&mut events).await,
        &expired,
        EventPermissionRepliedPropertiesReply::Reject,
        Some(EventPermissionRepliedPropertiesEffectiveReply::Reject),
    );
    assert_result(&data_path, "AskTimeout", false).await;

    let cordis = cordis_events(&data_path).await;
    assert_cordis(&cordis, &once, &rejected, &always, &expired);
    agent.server.close().await.unwrap();
}

/// 经 v2 更新会话：可以同时设置会话级规则和权限模式。
async fn update(v2: &Client, workspace: &str, permission_mode: Option<PermissionModeInput>) {
    v2.session_update(
        SESSION,
        Some(&SessionUpdateQuery {
            directory: Some(workspace.to_owned()),
            workspace: None,
        }),
        &SessionUpdateRequestV2 {
            title: None,
            tag: None,
            metadata: None,
            permission: None,
            permission_mode,
            time: None,
            model: None,
        },
    )
    .await
    .unwrap()
    .data
    .expect("the session is updated");
}
fn assert_mode(changed: &EventPermissionModeChangedProperties, mode: &str) {
    assert_eq!(changed.session_id, SESSION);
    assert_eq!(changed.mode, mode);
    assert_eq!(changed.available, Some(true));
    assert_eq!(changed.unavailable_reason, None);
}

fn assert_rules(updated: &EventPermissionRulesUpdatedProperties) {
    assert_eq!(updated.session_id, SESSION);
    assert_eq!(
        updated.allow_rules["localSettings"],
        json!(["UnrelatedTool"])
    );
}

fn assert_replied(
    replied: &EventPermissionRepliedProperties,
    request_id: &str,
    reply: EventPermissionRepliedPropertiesReply,
    effective: Option<EventPermissionRepliedPropertiesEffectiveReply>,
) {
    assert_eq!(replied.session_id, SESSION);
    assert_eq!(replied.request_id, request_id);
    assert_eq!(replied.reply, reply);
    assert_eq!(replied.effective_reply, effective);
}

/// 通知服务进程发起一次工具调用。
async fn trigger(data: &Path, tool: &str) {
    std::fs::write(data.join(CALLS).join(format!("call-{tool}")), "").unwrap();
}

async fn reply(v2: &Client, workspace: &str, request_id: &str, reply: PermissionReplyRequestReply) {
    v2.permission_reply(
        request_id,
        Some(&PermissionReplyQuery {
            directory: Some(workspace.to_owned()),
            workspace: None,
        }),
        &PermissionReplyRequest {
            reply: Some(reply),
            message: None,
        },
    )
    .await
    .unwrap()
    .data
    .expect("the reply is accepted");
}

/// 等待下一条权限事件并返回它。
async fn next_permission(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<SdkEvent>,
    expected: &str,
) -> SdkEvent {
    let found = timeout(DEADLINE, events.recv()).await;
    found
        .unwrap_or_else(|_| panic!("timed out waiting for {expected}"))
        .unwrap_or_else(|| {
            let log = DATA_DIR
                .get()
                .and_then(|dir| std::fs::read_to_string(dir.join(CORDIS_LOG)).ok())
                .unwrap_or_default();
            panic!("timed out waiting for {expected}; cordis log:\n{log}")
        })
}

/// 等待某个工具的 `permission.asked`；之前到达的其他权限事件不属于它，跳过。
async fn next_asked(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<SdkEvent>,
    tool: &str,
) -> EventPermissionAskedProperties {
    loop {
        let event = next_permission(events, "permission.asked").await;
        if let SdkEvent::EventPermissionAsked(asked) = event {
            assert_eq!(asked.properties.session_id, SESSION);
            assert_eq!(asked.properties.permission, tool);
            assert!(asked.properties.patterns.is_empty());
            assert_eq!(
                asked.properties.extras.as_ref().and_then(|e| e.get("subagent")),
                Some(&json!({ "team": "blue", "origin": "sdk-fixture" }))
            );
            return asked.properties;
        }
    }
}

async fn next_replied(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<SdkEvent>,
) -> EventPermissionRepliedProperties {
    loop {
        let event = next_permission(events, "permission.replied").await;
        if let SdkEvent::EventPermissionReplied(replied) = event {
            return replied.properties;
        }
    }
}

/// 等待服务进程写回某次工具调用的结束状态，核对它是否符合预期。
async fn assert_result(data: &Path, tool: &str, completed: bool) {
    let path = data.join(RESULTS).join(format!("result-{tool}.json"));
    let written = timeout(DEADLINE, async {
        loop {
            if let Ok(body) = std::fs::read_to_string(&path) {
                break body;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the tool call {tool} did not finish"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&written).unwrap()["completed"],
        completed,
        "{tool}"
    );
}

/// 读取服务进程内 Cordis 监听器记录的内部事件。
async fn cordis_events(data: &Path) -> Vec<serde_json::Value> {
    timeout(DEADLINE, async {
        loop {
            let lines: Vec<serde_json::Value> = std::fs::read_to_string(data.join(CORDIS_LOG))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            // 四个请求都已结束，且“始终允许”的长期授权已有结果。
            let resolved = lines
                .iter()
                .filter(|line| line["type"] == "permission-approval/request.resolved")
                .count();
            let effects = lines
                .iter()
                .filter(|line| line["type"] == "permission-approval/request.effect_resolved")
                .count();
            if resolved == TOOLS.len() && effects == 1 {
                break lines;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the in-process listener recorded every fact")
}

/// 核对 Cordis 事件总线上的内部事件：每个请求都提出并结束，到期请求另有到期事件，
/// “始终允许”的请求另有长期授权结果事件。
fn assert_cordis(
    lines: &[serde_json::Value],
    once: &str,
    rejected: &str,
    always: &str,
    expired: &str,
) {
    let asked = lines
        .iter()
        .filter(|line| line["type"] == "permission-approval/request.asked")
        .map(|line| {
            (
                line["request_id"].as_str().unwrap(),
                line["session_id"].as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        asked,
        vec![
            (once, Some(SESSION)),
            (rejected, Some(SESSION)),
            (always, Some(SESSION)),
            (expired, Some(SESSION))
        ]
    );
    let outcome = |request_id: &str| {
        lines
            .iter()
            .find(|line| {
                line["type"] == "permission-approval/request.resolved"
                    && line["request_id"] == request_id
            })
            .unwrap_or_else(|| panic!("no resolved event for {request_id}"))
            .clone()
    };
    assert_eq!(outcome(once)["outcome"], "approved");
    assert_eq!(outcome(once)["reply"], "once");
    assert_eq!(outcome(rejected)["outcome"], "rejected");
    assert_eq!(outcome(always)["outcome"], "approved");
    assert_eq!(outcome(always)["reply"], "always");
    assert_eq!(outcome(expired)["outcome"], "expired");
    assert_eq!(outcome(expired)["reply"], serde_json::Value::Null);
    assert_eq!(
        lines
            .iter()
            .filter(|line| {
                line["type"] == "permission-approval/request.timed_out"
                    && line["request_id"] == expired
            })
            .count(),
        1
    );
    let effect = lines
        .iter()
        .find(|line| line["type"] == "permission-approval/request.effect_resolved")
        .unwrap();
    assert_eq!(effect["request_id"], always);
    assert_eq!(effect["outcome"], "applied");
    assert_eq!(effect["effective_reply"], "always");
    // 模式切换与规则变更同样发到了 Cordis 事件总线。
    let modes = lines
        .iter()
        .filter(|line| line["type"] == "permission/session.mode_changed")
        .map(|line| line["mode"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(modes, vec!["plan", "default"]);
    // 工作区级规则变更在进程内只有一条不带会话的内部事件；对外才按会话分发。
    assert!(
        lines.iter().any(|line| {
            line["type"] == "permission/rules.updated"
                && line["session_id"].is_null()
                && line["allow"]["localSettings"] == json!(["UnrelatedTool"])
        }),
        "{lines:?}"
    );
}

/// 一个没有允许规则的工具，执行前会被转为询问。
fn ordinary_tool(name: &str) -> ToolDefinition {
    let executor: ToolExecutor = Arc::new(|_execution| {
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!(
                {"echo": true}
            ))))
        })
    });
    ToolDefinition::new(
        ToolName::new(name).unwrap(),
        "An ordinary tool without an allow rule",
        json!({"type": "object"}),
        Vec::new(),
        None,
        executor,
        Arc::new(|raw: &ToolRawOutput| {
            Ok(ToolResult {
                content: raw.value().to_string(),
                structured: Some(raw.value().clone()),
                is_error: false,
                truncated: false,
            })
        }),
    )
    .unwrap()
}
