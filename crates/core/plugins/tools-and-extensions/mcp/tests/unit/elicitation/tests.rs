//! 问询的登记、等待与答复，以及问询前后的两个 Hook 挂点。

use super::*;
use cordis_plugin_sdk::{InjectSpec, Listener, Plugin, PluginRunContext, Runtime};
use mcp_contracts::ElicitationAction;
use serde_json::json;
use std::{convert::Infallible, io};

/// 一个带真实事件总线的登记表。运行时必须比登记表活得久，所以一起返回。
fn registry() -> (Arc<Runtime>, Arc<ElicitationRegistry>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let hooks = runtime.context().clone();
    let registry = ElicitationRegistry::new(hooks, Arc::new(InFlightSessions::default()));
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
    let registry = Arc::clone(registry);
    tokio::spawn(async move {
        registry
            .request(
                server,
                "please confirm",
                None,
                form(),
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
