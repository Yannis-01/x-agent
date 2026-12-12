//! 问询的登记、等待与答复，问询前后的两个 Hook 挂点，以及问询的两个通知事件。

use super::*;
use cordis_plugin_sdk::{InjectSpec, Listener, Plugin, PluginRunContext, Runtime};
use mcp_contracts::{
    ElicitationAction, ElicitationCompleted, ElicitationCompletedEvent, ElicitationMode,
    ElicitationOutcome, ElicitationRequested, ElicitationRequestedEvent, EventEnvelope,
    EventVisibility,
};
use serde_json::json;
use std::{convert::Infallible, io, time::Instant};

/// 登记表所在的服务工作目录。
const WORKSPACE: &str = "D:\\work";

/// 一个带真实事件总线的登记表。运行时必须比登记表活得久，所以一起返回。
fn registry() -> (Arc<Runtime>, Arc<ElicitationRegistry>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let hooks = runtime.context().clone();
    let registry = ElicitationRegistry::new(
        hooks,
        Arc::new(InFlightSessions::default()),
        WORKSPACE.to_owned(),
    );
    (Arc::new(runtime), registry)
}

/// 把两个挂点的监听方注册进运行时。监听方只能在插件激活时注册，所以用一个插件
/// 来挂它们；没有给出的挂点不注册。
struct HookListeners {
    decide: Option<Listener<ElicitationWaterfall>>,
    result: Option<Listener<ElicitationResultWaterfall>>,
}

impl Plugin for HookListeners {
    type Config = ();
    type Input = HookListeners;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.mcp.hooks"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Infallible> {
        Ok(HookListeners {
            decide: self.decide.clone(),
            result: self.result.clone(),
        })
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        // 两种监听方的类型不同，分别注册。
        for listener in [&input.decide].into_iter().flatten() {
            context.on(listener.clone()).map_err(io::Error::other)?;
        }
        for listener in [&input.result].into_iter().flatten() {
            context.on(listener.clone()).map_err(io::Error::other)?;
        }
        Ok(())
    }
}

/// 一个带真实事件总线和指定监听方的登记表。
async fn registry_with(listeners: HookListeners) -> (Arc<Runtime>, Arc<ElicitationRegistry>) {
    let (runtime, registry) = registry();
    runtime.context().plugin(listeners, ()).await.unwrap();
    (runtime, registry)
}

/// 收到的两个通知事件。
#[derive(Clone, Default)]
struct EventLog {
    requested: Arc<Mutex<Vec<EventEnvelope<ElicitationRequested>>>>,
    completed: Arc<Mutex<Vec<EventEnvelope<ElicitationCompleted>>>>,
}

/// 把两个通知事件的监听方注册进运行时，记录收到的事件。
struct EventListeners;

impl Plugin for EventListeners {
    type Config = EventLog;
    type Input = EventLog;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.mcp.events"
    }

    fn prepare(&self, log: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(log)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, log: &Self::Input) -> Result<(), io::Error> {
        let requested = Arc::clone(&log.requested);
        context
            .on(Listener::<ElicitationRequestedEvent>::observer(
                move |_, event| {
                    let requested = Arc::clone(&requested);
                    async move {
                        requested.lock().unwrap().push(event);
                        Ok(())
                    }
                },
            ))
            .map_err(io::Error::other)?;
        let completed = Arc::clone(&log.completed);
        context
            .on(Listener::<ElicitationCompletedEvent>::observer(
                move |_, event| {
                    let completed = Arc::clone(&completed);
                    async move {
                        completed.lock().unwrap().push(event);
                        Ok(())
                    }
                },
            ))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 一个带真实事件总线、指定监听方和事件记录的登记表。
async fn registry_with_events(
    listeners: HookListeners,
) -> (Arc<Runtime>, Arc<ElicitationRegistry>, EventLog) {
    let (runtime, registry) = registry();
    runtime.context().plugin(listeners, ()).await.unwrap();
    let log = EventLog::default();
    runtime
        .context()
        .plugin(EventListeners, log.clone())
        .await
        .unwrap();
    (runtime, registry, log)
}

/// 等到 `condition` 成立，最多等一秒。等不到时由后面的断言报告。
async fn settle(mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() && start.elapsed() < Duration::from_secs(1) {
        tokio::task::yield_now().await;
    }
}

/// 声明了必填的文本字段 `name` 的表单。
fn address_form() -> McpElicitationMode {
    McpElicitationMode::Form {
        requested_schema: json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name"],
        }),
    }
}

/// 没有声明任何字段的表单。
fn form() -> McpElicitationMode {
    McpElicitationMode::Form {
        requested_schema: json!({ "type": "object" }),
    }
}

/// 发起一条表单问询，返回它的任务。
fn ask(
    registry: &Arc<ElicitationRegistry>,
    server: &'static str,
) -> tokio::task::JoinHandle<Reply> {
    ask_form(registry, server, form())
}

fn ask_form(
    registry: &Arc<ElicitationRegistry>,
    server: &'static str,
    form: McpElicitationMode,
) -> tokio::task::JoinHandle<Reply> {
    let registry = Arc::clone(registry);
    tokio::spawn(async move {
        registry
            .request(
                server,
                "please confirm",
                None,
                form,
                Duration::from_secs(10),
            )
            .await
    })
}

#[tokio::test]
async fn a_pending_question_is_listed_until_it_is_answered() {
    let (_runtime, registry) = registry();
    let waiter = ask(&registry, "alpha");
    tokio::task::yield_now().await;

    let listed = registry.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].server, "alpha");
    assert_eq!(listed[0].message, "please confirm");
    assert!(matches!(listed[0].mode, McpElicitationMode::Form { .. }));

    registry
        .reply(
            "alpha",
            None,
            ElicitationAction::Accept,
            Some(json!({ "ok": true })),
        )
        .unwrap();
    assert_eq!(waiter.await.unwrap(), Reply::Accept(json!({ "ok": true })));
    assert!(registry.list().is_empty());
}

#[tokio::test]
async fn replies_are_matched_by_server_and_identifier() {
    let (_runtime, registry) = registry();
    let first = ask(&registry, "alpha");
    let second = ask(&registry, "beta");
    tokio::task::yield_now().await;
    assert_eq!(registry.list().len(), 2);

    // 别的服务器不能替它答复；带了标识而标识对不上时也找不到。
    assert!(
        registry
            .reply("gamma", None, ElicitationAction::Decline, None)
            .is_err()
    );
    assert!(
        registry
            .reply("alpha", Some("missing"), ElicitationAction::Decline, None)
            .is_err()
    );

    registry
        .reply("beta", None, ElicitationAction::Decline, None)
        .unwrap();
    assert_eq!(second.await.unwrap(), Reply::Decline);
    assert_eq!(registry.list().len(), 1);

    registry
        .reply("alpha", None, ElicitationAction::Cancel, None)
        .unwrap();
    assert_eq!(first.await.unwrap(), Reply::Cancel);
}

#[tokio::test]
async fn an_unanswered_question_is_cancelled_after_the_wait() {
    let (_runtime, registry) = registry();
    let reply = registry
        .request(
            "alpha",
            "message",
            Some("id-1"),
            McpElicitationMode::Url {
                url: "https://example.test".to_owned(),
            },
            Duration::from_millis(20),
        )
        .await;
    assert_eq!(reply, Reply::Cancel);
    assert!(registry.list().is_empty());
}

#[tokio::test]
async fn disconnecting_a_server_cancels_its_questions() {
    let (_runtime, registry) = registry();
    let waiter = ask(&registry, "alpha");
    tokio::task::yield_now().await;
    registry.cancel_server("alpha");
    assert_eq!(waiter.await.unwrap(), Reply::Cancel);
    assert!(registry.list().is_empty());
}

// ---- `mcp.elicitation`：请求交给用户之前 ----

#[tokio::test]
async fn a_hook_can_answer_the_question_before_the_user_is_asked() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    let (_runtime, registry) = registry_with(HookListeners {
        decide: Some(Listener::responder(move |_, args: ElicitationArgs| {
            let recorded = Arc::clone(&recorded);
            async move {
                recorded.lock().unwrap().push(args);
                Ok(Some(Some(ElicitationDecision {
                    action: ElicitationAction::Accept,
                    content: Some(json!({ "ok": true })),
                })))
            }
        })),
        result: None,
    })
    .await;
    let _session = registry
        .sessions()
        .enter("alpha", SessionId::new("session-1"));

    let reply = registry
        .request(
            "alpha",
            "please confirm",
            Some("id-7"),
            form(),
            Duration::from_secs(10),
        )
        .await;

    // 直接采用 Hook 的决定，没有登记给用户，也没有等待。
    assert_eq!(reply, Reply::Accept(json!({ "ok": true })));
    assert!(registry.list().is_empty());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].mcp_server_name, "alpha");
    assert_eq!(seen[0].elicitation_id.as_deref(), Some("id-7"));
    assert_eq!(seen[0].message, "please confirm");
    assert_eq!(seen[0].requested_schema, Some(json!({ "type": "object" })));
    assert_eq!(seen[0].mode, Some(ElicitationMode::Form));
    assert!(seen[0].url.is_none());
    assert_eq!(seen[0].session_id, SessionId::new("session-1"));
}

#[tokio::test]
async fn a_url_question_reports_the_url() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    let (_runtime, registry) = registry_with(HookListeners {
        decide: Some(Listener::responder(move |_, args: ElicitationArgs| {
            let recorded = Arc::clone(&recorded);
            async move {
                recorded.lock().unwrap().push(args);
                Ok(None)
            }
        })),
        result: None,
    })
    .await;
    let request = Arc::clone(&registry);
    let waiter = tokio::spawn(async move {
        request
            .request(
                "alpha",
                "open this",
                Some("id-2"),
                McpElicitationMode::Url {
                    url: "https://example.test".to_owned(),
                },
                Duration::from_secs(10),
            )
            .await
    });
    tokio::task::yield_now().await;
    assert_eq!(registry.list().len(), 1);
    registry
        .reply("alpha", Some("id-2"), ElicitationAction::Decline, None)
        .unwrap();
    assert_eq!(waiter.await.unwrap(), Reply::Decline);

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].mode, Some(ElicitationMode::Url));
    assert_eq!(seen[0].url.as_deref(), Some("https://example.test"));
    assert!(seen[0].requested_schema.is_none());
    assert!(seen[0].session_id.is_empty());
}

#[tokio::test]
async fn a_declining_hook_is_answered_with_decline() {
    let (_runtime, registry) = registry_with(HookListeners {
        decide: Some(Listener::responder(|_, _: ElicitationArgs| async move {
            Ok(Some(Some(ElicitationDecision {
                action: ElicitationAction::Decline,
                content: None,
            })))
        })),
        result: None,
    })
    .await;

    let reply = registry
        .request("alpha", "message", None, form(), Duration::from_secs(10))
        .await;
    assert_eq!(reply, Reply::Decline);
    assert!(registry.list().is_empty());
}

// ---- `mcp.elicitation_result`：用户的答复送回服务器之前 ----

#[tokio::test]
async fn a_result_hook_can_change_the_users_answer() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    let (_runtime, registry) = registry_with(HookListeners {
        decide: None,
        result: Some(Listener::responder(
            move |_, args: ElicitationResultArgs| {
                let recorded = Arc::clone(&recorded);
                async move {
                    recorded.lock().unwrap().push(args);
                    Ok(Some(ElicitationDecision {
                        action: ElicitationAction::Cancel,
                        content: None,
                    }))
                }
            },
        )),
    })
    .await;
    let waiter = ask(&registry, "alpha");
    tokio::task::yield_now().await;
    assert_eq!(registry.list().len(), 1);

    registry
        .reply(
            "alpha",
            None,
            ElicitationAction::Accept,
            Some(json!({ "city": "Shanghai" })),
        )
        .unwrap();

    // 用户同意了，Hook 把结果改成取消。
    assert_eq!(waiter.await.unwrap(), Reply::Cancel);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].mcp_server_name, "alpha");
    assert_eq!(seen[0].action, ElicitationAction::Accept);
    assert_eq!(seen[0].content, Some(json!({ "city": "Shanghai" })));
    assert_eq!(seen[0].mode, Some(ElicitationMode::Form));
}

#[tokio::test]
async fn a_result_hook_without_content_keeps_what_the_user_filled_in() {
    let (_runtime, registry) = registry_with(HookListeners {
        decide: None,
        result: Some(Listener::responder(
            |_, _: ElicitationResultArgs| async move {
                Ok(Some(ElicitationDecision {
                    action: ElicitationAction::Accept,
                    content: None,
                }))
            },
        )),
    })
    .await;
    let waiter = ask(&registry, "alpha");
    tokio::task::yield_now().await;
    registry
        .reply(
            "alpha",
            None,
            ElicitationAction::Accept,
            Some(json!({ "city": "Shanghai" })),
        )
        .unwrap();

    assert_eq!(
        waiter.await.unwrap(),
        Reply::Accept(json!({ "city": "Shanghai" }))
    );
}

#[tokio::test]
async fn a_result_hook_can_supply_the_content() {
    let (_runtime, registry) = registry_with(HookListeners {
        decide: None,
        result: Some(Listener::responder(
            |_, _: ElicitationResultArgs| async move {
                Ok(Some(ElicitationDecision {
                    action: ElicitationAction::Accept,
                    content: Some(json!({ "city": "Beijing" })),
                }))
            },
        )),
    })
    .await;
    let waiter = ask(&registry, "alpha");
    tokio::task::yield_now().await;
    registry
        .reply("alpha", None, ElicitationAction::Decline, None)
        .unwrap();

    // 用户拒绝了，Hook 改成同意并给出内容。
    assert_eq!(
        waiter.await.unwrap(),
        Reply::Accept(json!({ "city": "Beijing" }))
    );
}

// ---- 正在执行的调用所属的会话 ----

#[test]
fn the_latest_call_in_flight_supplies_the_session() {
    let sessions: Arc<InFlightSessions> = Arc::default();
    assert!(sessions.current("alpha").is_empty());

    let first = sessions.enter("alpha", SessionId::new("session-1"));
    let second = sessions.enter("alpha", SessionId::new("session-2"));
    assert_eq!(sessions.current("alpha"), SessionId::new("session-2"));
    assert!(sessions.current("beta").is_empty());

    drop(second);
    assert_eq!(sessions.current("alpha"), SessionId::new("session-1"));
    drop(first);
    assert!(sessions.current("alpha").is_empty());
}

#[test]
fn an_empty_session_is_not_recorded() {
    let sessions: Arc<InFlightSessions> = Arc::default();
    let guard = sessions.enter("alpha", SessionId::default());
    assert!(sessions.current("alpha").is_empty());
    drop(guard);
    assert!(sessions.current("alpha").is_empty());
}

// ---- 问询的标识、表单内容的校验，以及两个通知事件 ----

#[tokio::test]
async fn a_form_question_gets_an_identifier_that_a_reply_can_use() {
    let (_runtime, registry) = registry();
    let waiter = ask(&registry, "alpha");
    tokio::task::yield_now().await;

    // 表单模式的请求不带标识，MCP 客户端为它生成一个。
    let listed = registry.list();
    assert_eq!(listed[0].elicitation_id, "elicitation-1");
    registry
        .reply(
            "alpha",
            Some("elicitation-1"),
            ElicitationAction::Decline,
            None,
        )
        .unwrap();
    assert_eq!(waiter.await.unwrap(), Reply::Decline);
}

#[tokio::test]
async fn an_answer_that_breaks_the_form_is_refused_and_the_question_keeps_waiting() {
    let (_runtime, registry) = registry();
    let waiter = ask_form(&registry, "alpha", address_form());
    tokio::task::yield_now().await;

    // 必填的字段没有填。
    let refused = registry
        .reply("alpha", None, ElicitationAction::Accept, Some(json!({})))
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("the field \"name\" is required"),
        "{refused}"
    );
    // 字段的类型不对。
    let refused = registry
        .reply(
            "alpha",
            None,
            ElicitationAction::Accept,
            Some(json!({ "name": 7_i64 })),
        )
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("the field \"name\": must be text"),
        "{refused}"
    );
    // 不符合格式的答复没有送回服务器，问询仍在等待。
    assert_eq!(registry.list().len(), 1);

    registry
        .reply(
            "alpha",
            None,
            ElicitationAction::Accept,
            Some(json!({ "name": "amy" })),
        )
        .unwrap();
    assert_eq!(
        waiter.await.unwrap(),
        Reply::Accept(json!({ "name": "amy" }))
    );
    assert!(registry.list().is_empty());
}

#[tokio::test]
async fn declining_and_cancelling_do_not_check_the_form() {
    let (_runtime, registry) = registry();
    let first = ask_form(&registry, "alpha", address_form());
    let second = ask_form(&registry, "beta", address_form());
    tokio::task::yield_now().await;
    registry
        .reply("alpha", None, ElicitationAction::Decline, None)
        .unwrap();
    registry
        .reply("beta", None, ElicitationAction::Cancel, None)
        .unwrap();
    assert_eq!(first.await.unwrap(), Reply::Decline);
    assert_eq!(second.await.unwrap(), Reply::Cancel);
}

#[tokio::test]
async fn events_announce_a_question_and_then_its_answer() {
    let (runtime, registry, log) = registry_with_events(HookListeners {
        decide: None,
        result: None,
    })
    .await;
    let waiter = ask(&registry, "alpha");
    let seen_requested = Arc::clone(&log.requested);
    settle(|| !seen_requested.lock().unwrap().is_empty()).await;

    let requested = log.requested.lock().unwrap().clone();
    assert_eq!(requested.len(), 1);
    let event = &requested[0];
    // 外层：来源是 MCP 客户端，对外发布；没有会话时归属服务的工作目录。
    assert_eq!(event.r#type, "mcp/elicitation.requested");
    assert_eq!(event.source.as_deref(), Some("mcp"));
    assert_eq!(event.visibility, EventVisibility::Public);
    assert_eq!(event.workspace.as_deref(), Some(WORKSPACE));
    assert!(event.session_id.is_none());
    assert_eq!(event.version, "v1");
    assert!(event.timestamp.ends_with('Z'));
    // 属性：客户端据此显示问询，并用标识答复。
    let properties = &event.properties;
    assert_eq!(properties.server_name, "alpha");
    assert_eq!(properties.elicitation_id, "elicitation-1");
    assert_eq!(properties.mode, ElicitationMode::Form);
    assert_eq!(properties.message, "please confirm");
    assert_eq!(
        properties.requested_schema,
        Some(json!({ "type": "object" }))
    );
    assert!(properties.url.is_none());
    assert!(properties.session_id.is_empty());

    registry
        .reply("alpha", None, ElicitationAction::Decline, None)
        .unwrap();
    assert_eq!(waiter.await.unwrap(), Reply::Decline);
    let seen_completed = Arc::clone(&log.completed);
    settle(|| !seen_completed.lock().unwrap().is_empty()).await;
    let completed = log.completed.lock().unwrap();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].r#type, "mcp/elicitation.completed");
    assert_eq!(completed[0].properties.elicitation_id, "elicitation-1");
    assert_eq!(completed[0].properties.outcome, ElicitationOutcome::Decline);
    assert!(completed[0].properties.content.is_none());
    drop(completed);
    drop(registry);
    drop(runtime);
}

#[tokio::test]
async fn an_accepted_answer_is_completed_with_its_content() {
    let (_runtime, registry, log) = registry_with_events(HookListeners {
        decide: None,
        result: None,
    })
    .await;
    let waiter = ask(&registry, "alpha");
    tokio::task::yield_now().await;
    registry
        .reply(
            "alpha",
            None,
            ElicitationAction::Accept,
            Some(json!({ "ok": true })),
        )
        .unwrap();
    assert_eq!(waiter.await.unwrap(), Reply::Accept(json!({ "ok": true })));

    let seen = Arc::clone(&log.completed);
    settle(|| !seen.lock().unwrap().is_empty()).await;
    let completed = log.completed.lock().unwrap();
    assert_eq!(completed[0].properties.outcome, ElicitationOutcome::Accept);
    assert_eq!(completed[0].properties.content, Some(json!({ "ok": true })));
}

#[tokio::test]
async fn a_question_nobody_answers_is_completed_as_a_timeout() {
    let (_runtime, registry, log) = registry_with_events(HookListeners {
        decide: None,
        result: None,
    })
    .await;
    let reply = registry
        .request(
            "alpha",
            "open this",
            Some("id-1"),
            McpElicitationMode::Url {
                url: "https://example.test".to_owned(),
            },
            Duration::from_millis(20),
        )
        .await;
    // 协议里没有“超时”这种答复，送给服务器的按取消处理。
    assert_eq!(reply, Reply::Cancel);

    let seen = Arc::clone(&log.completed);
    settle(|| !seen.lock().unwrap().is_empty()).await;
    let log_requested = log.requested.lock().unwrap();
    assert_eq!(log_requested.len(), 1);
    assert_eq!(log_requested[0].properties.mode, ElicitationMode::Url);
    assert_eq!(log_requested[0].properties.elicitation_id, "id-1");
    assert_eq!(
        log_requested[0].properties.url.as_deref(),
        Some("https://example.test")
    );
    drop(log_requested);
    let completed = log.completed.lock().unwrap();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].properties.outcome, ElicitationOutcome::Timeout);
    assert!(completed[0].properties.content.is_none());
}

#[tokio::test]
async fn a_question_answered_by_a_hook_only_announces_its_completion() {
    let (_runtime, registry, log) = registry_with_events(HookListeners {
        decide: Some(Listener::responder(|_, _: ElicitationArgs| async move {
            Ok(Some(Some(ElicitationDecision {
                action: ElicitationAction::Accept,
                content: Some(json!({ "ok": true })),
            })))
        })),
        result: None,
    })
    .await;

    let reply = registry
        .request(
            "alpha",
            "please confirm",
            None,
            form(),
            Duration::from_secs(10),
        )
        .await;
    assert_eq!(reply, Reply::Accept(json!({ "ok": true })));

    let seen = Arc::clone(&log.completed);
    settle(|| !seen.lock().unwrap().is_empty()).await;
    // 没有交给用户，所以没有请求事件；Hook 的答复照样通知客户端。
    assert!(log.requested.lock().unwrap().is_empty());
    let completed = log.completed.lock().unwrap();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].properties.outcome, ElicitationOutcome::Accept);
    assert_eq!(completed[0].properties.content, Some(json!({ "ok": true })));
}

#[tokio::test]
async fn a_server_that_disconnects_completes_its_questions_once() {
    let (_runtime, registry, log) = registry_with_events(HookListeners {
        decide: None,
        result: None,
    })
    .await;
    let waiter = ask(&registry, "alpha");
    tokio::task::yield_now().await;
    registry.cancel_server("alpha");
    assert_eq!(waiter.await.unwrap(), Reply::Cancel);

    let seen = Arc::clone(&log.completed);
    settle(|| !seen.lock().unwrap().is_empty()).await;
    let completed = log.completed.lock().unwrap();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].properties.server_name, "alpha");
    assert_eq!(completed[0].properties.outcome, ElicitationOutcome::Cancel);
}

#[tokio::test]
async fn an_event_with_a_session_names_the_session_and_not_the_directory() {
    let (_runtime, registry, log) = registry_with_events(HookListeners {
        decide: None,
        result: None,
    })
    .await;
    let _call = registry
        .sessions()
        .enter("alpha", SessionId::new("session-1"));
    let waiter = ask(&registry, "alpha");
    let seen = Arc::clone(&log.requested);
    settle(|| !seen.lock().unwrap().is_empty()).await;

    let requested = log.requested.lock().unwrap().clone();
    assert_eq!(requested[0].session_id.as_deref(), Some("session-1"));
    assert!(requested[0].workspace.is_none());
    assert_eq!(requested[0].properties.session_id, "session-1");
    registry
        .reply("alpha", None, ElicitationAction::Cancel, None)
        .unwrap();
    assert_eq!(waiter.await.unwrap(), Reply::Cancel);
}
