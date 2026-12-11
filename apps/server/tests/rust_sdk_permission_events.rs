//! 用 Rust SDK 走 v2 接口验证权限事件：SDK 创建会话并订阅事件流，服务进程内触发一次需要审批的工具调用，
//! SDK 收到 `permission.asked` 后回复，再收到 `permission.replied`。收到的事件必须能按 SDK 的类型解码。
//! 服务进程内另挂一个 Cordis 监听器，核对内部事件确实发到了 Cordis 事件总线。
use codeagent_sdk::{
    ClientCredentials, EventData, ServerOptions, SseOptions, create_code_agent,
    types::{
        events::{
            event::Event as SdkEvent,
            permission::{
                EventPermissionRepliedPropertiesEffectiveReply,
                EventPermissionRepliedPropertiesReply,
            },
        },
        requests::{
            event::EventSubscribeQuery,
            permission::{
                PermissionReplyQuery, PermissionReplyRequest, PermissionReplyRequestReply,
            },
            prompt::PermissionModeInput,
            session::{SessionCreateQuery, SessionCreateRequest},
        },
    },
};
use cordis_rs::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext};
use core_bootstrap::LocalService;
use core_contracts::{CallContext, PluginId, ToolCallId};
use futures_util::StreamExt;
use permission_contracts::events::{
    EventEnvelope, PermissionRequestAsked, PermissionRequestAskedProperties,
    PermissionRequestResolved, PermissionRequestResolvedProperties,
};
use serde_json::json;
use std::{
    convert::Infallible,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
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
/// SDK 创建会话并订阅事件之后写下这个文件，通知服务进程内发起工具调用。
const TRIGGER: &str = "permission-events.trigger";
/// 服务进程内 Cordis 监听器收到的事件。
const CORDIS_LOG: &str = "permission-events-cordis.json";
/// 工具调用的最终结果。
const RESULT: &str = "permission-events-result.json";
const DEADLINE: Duration = Duration::from_secs(20);

/// 记录 Cordis 事件总线上收到的权限事件。
#[derive(Default)]
struct Seen(Mutex<Vec<String>>);

/// 测试专用的 Cordis 插件：监听审批插件发布的内部事件。
struct ListenerPlugin;

impl Plugin for ListenerPlugin {
    type Config = Arc<Seen>;
    type Input = Arc<Seen>;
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
        seen: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let asked = Arc::clone(seen);
        ctx.on::<PermissionRequestAsked>(
            Listener::observer_sync(
                move |_, event: EventEnvelope<PermissionRequestAskedProperties>| {
                    asked
                        .0
                        .lock()
                        .unwrap()
                        .push(format!("{}:{}", event.r#type, event.properties.request_id));
                    Ok(())
                },
            )
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
        let resolved = Arc::clone(seen);
        ctx.on::<PermissionRequestResolved>(
            Listener::observer_sync(
                move |_, event: EventEnvelope<PermissionRequestResolvedProperties>| {
                    resolved.0.lock().unwrap().push(format!(
                        "{}:{}:{:?}",
                        event.r#type, event.properties.request_id, event.properties.outcome
                    ));
                    Ok(())
                },
            )
            .options(ListenerOptions::global()),
        )
        .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 子进程运行真实的服务端和 Cordis 运行时，登记一个需要审批的工具和一个内部事件监听器。
#[tokio::test]
async fn sdk_permission_events_child_host() {
    let Some(data) = std::env::var_os(FIXTURE_DATA) else {
        return;
    };
    let data = PathBuf::from(data);
    let mut service = LocalService::open(&data, "127.0.0.1:0".parse().unwrap(), TOKEN)
        .await
        .unwrap();
    let runtime = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let scope = runtime.authority.root_scope();
    let access = ToolAccessPolicy::new(
        runtime
            .authority
            .caller("agent".into(), SESSION.into(), vec![])
            .unwrap(),
        scope.clone(),
        None,
        Default::default(),
    )
    .unwrap();
    runtime
        .service
        .register(
            &scope,
            ordinary_tool(),
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new("test/ordinary").unwrap(),
            ),
        )
        .unwrap();
    let seen = Arc::new(Seen::default());
    let listener = service
        .mount_plugin(
            PluginId::from("test.permission-events-listener"),
            ListenerPlugin,
            Arc::clone(&seen),
        )
        .await
        .unwrap();
    listener.ready().await.unwrap();
    // SDK 通过标准输出上的这一行判断服务端已就绪。
    println!(
        "{}",
        json!({
            "type": "codeagent.server.ready",
            "base_url": format!("http://{}", service.local_addr().unwrap()),
            "auth": { "scheme": "bearer", "token": TOKEN }
        })
    );

    let invoking = {
        let service = runtime.service.clone();
        tokio::spawn(async move {
            while !data.join(TRIGGER).exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let mut request = CallContext::new(
                "request".into(),
                "trace".into(),
                Instant::now() + Duration::from_secs(20),
                "subject".into(),
            );
            request.session_id = Some(SESSION.into());
            let context = ToolCallContext::new(request, access).unwrap();
            let call = ToolCall {
                call_id: ToolCallId::from("call-1".to_owned()),
                name: ToolName::new("Ordinary").unwrap(),
                arguments: json!({}),
            };
            let prepared = match service.prepare(call, context).await.unwrap() {
                ToolPreparation::Ready(prepared) => prepared,
                ToolPreparation::Finished(result) => {
                    panic!("finished early: {:?}", result.outcome())
                }
            };
            let result = service.invoke(prepared).await.unwrap();
            let completed = matches!(result.outcome(), Ok(ToolOutcome::Completed(_)));
            let _ = std::fs::write(
                data.join(RESULT),
                json!({ "completed": completed }).to_string(),
            );
            let seen = seen.0.lock().unwrap().clone();
            let _ = std::fs::write(data.join(CORDIS_LOG), json!(seen).to_string());
        })
    };
    service
        .serve_until(async move {
            let _ = invoking.await;
            std::future::pending::<()>().await;
        })
        .await
        .unwrap();
}

/// SDV for the permission events on the v2 event stream.
/// # Brief
/// The SDK creates a session over v2, subscribes to the event stream, receives `permission.asked`
/// for a tool call that needs approval, replies over v2 and receives `permission.replied`. Every
/// event decodes as its SDK type, and the in-process listener sees the same facts on the Cordis bus.
#[tokio::test]
async fn sdv_sdk_receives_permission_events_over_v2() {
    let data = tempfile::tempdir().unwrap();
    let data_path = data.path().canonicalize().unwrap();
    let mut options = ServerOptions::new(&data_path, &data_path);
    options.binary_path = Some(std::env::current_exe().unwrap());
    options.binary_args = [
        "--exact",
        "sdk_permission_events_child_host",
        "--nocapture",
        "--",
    ]
    .map(Into::into)
    .into();
    options
        .env
        .insert(FIXTURE_DATA.into(), data_path.as_os_str().into());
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

    let mut events = v2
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
    std::fs::write(data_path.join(TRIGGER), "").unwrap();

    let asked = next_permission_event(&mut events, "permission.asked").await;
    let Some(Ok(EventData::Known(SdkEvent::EventPermissionAsked(asked)))) = asked else {
        panic!("expected permission.asked, got {asked:?}");
    };
    let id = asked.properties.id.clone();
    assert_eq!(asked.properties.session_id, SESSION);
    assert_eq!(asked.properties.permission, "Ordinary");
    assert!(asked.properties.patterns.is_empty());
    assert!(asked.properties.always.is_empty());

    let replied = v2
        .permission_reply(
            &id,
            Some(&PermissionReplyQuery {
                directory: Some(workspace.clone()),
                workspace: None,
            }),
            &PermissionReplyRequest {
                reply: Some(PermissionReplyRequestReply::Once),
                message: None,
            },
        )
        .await
        .unwrap()
        .data
        .expect("the reply is accepted");
    assert!(replied);

    let answered = next_permission_event(&mut events, "permission.replied").await;
    let Some(Ok(EventData::Known(SdkEvent::EventPermissionReplied(replied)))) = answered else {
        panic!("expected permission.replied, got {answered:?}");
    };
    assert_eq!(replied.properties.session_id, SESSION);
    assert_eq!(replied.properties.request_id, id);
    assert_eq!(
        replied.properties.reply,
        EventPermissionRepliedPropertiesReply::Once
    );
    assert_eq!(
        replied.properties.effective_reply,
        Some(EventPermissionRepliedPropertiesEffectiveReply::Once)
    );

    let (cordis, result) = timeout(DEADLINE, async {
        loop {
            match (
                std::fs::read(data_path.join(CORDIS_LOG)),
                std::fs::read(data_path.join(RESULT)),
            ) {
                (Ok(cordis), Ok(result)) => {
                    let cordis: Vec<String> = serde_json::from_slice(&cordis).unwrap();
                    let result: serde_json::Value = serde_json::from_slice(&result).unwrap();
                    break (cordis, result);
                }
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .expect("the tool call finished");
    assert_eq!(
        cordis,
        vec![
            format!("permission-approval/request.asked:{id}"),
            format!("permission-approval/request.resolved:{id}:Approved"),
        ],
        "the in-process listener sees the same facts on the Cordis bus"
    );
    assert_eq!(result["completed"], true, "{result}");
    agent.server.close().await.unwrap();
}

/// 读取事件流，直到出现指定类型的权限事件；跳过会话生命周期等其他事件。
async fn next_permission_event(
    events: &mut codeagent_sdk::EventStream<SdkEvent>,
    expected: &str,
) -> Option<Result<EventData<SdkEvent>, codeagent_sdk::SdkError>> {
    timeout(DEADLINE, async {
        for _ in 0..50 {
            match events.next().await {
                Some(Ok(EventData::Known(event))) => {
                    let name = match &event {
                        SdkEvent::EventPermissionAsked(_) => "permission.asked",
                        SdkEvent::EventPermissionReplied(_) => "permission.replied",
                        SdkEvent::EventPermissionTimeout(_) => "permission.timeout",
                        SdkEvent::EventPermissionModeChanged(_) => "permission.mode_changed",
                        SdkEvent::EventPermissionRulesUpdated(_) => "permission.rules_updated",
                        _ => continue,
                    };
                    if name == expected {
                        return Some(Ok(EventData::Known(event)));
                    }
                    panic!("unexpected {name} before {expected}");
                }
                // 连接帧等传输层事件不是 SDK 的业务事件，跳过。
                Some(Ok(EventData::Json(_))) => continue,
                other => return other,
            }
        }
        None
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {expected}"))
}

/// 一个没有允许规则的工具，执行前会被转为询问。
fn ordinary_tool() -> ToolDefinition {
    let executor: ToolExecutor = Arc::new(|_execution| {
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!(
                {"echo": true}
            ))))
        })
    });
    ToolDefinition::new(
        ToolName::new("Ordinary").unwrap(),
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
