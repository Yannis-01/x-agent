//! The plugin publishes the question service, and withdrawing it takes the
//! service back. Without a mounted tool runtime the plugin still provides the
//! service, so the HTTP reply and reject paths stay reachable.
#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_tool_ask_user::{
    ASK_USER_QUESTION_TOOL_NAME, AskRequest, AskUserQuestionConfig, AskUserQuestionOutcome,
    AskUserQuestionService, AskUserQuestionToolPlugin, EVENT_SOURCE, PendingQuestion,
    PendingQuestionStore, QuestionAnswer, QuestionAsked, QuestionDecision, QuestionOrigin,
    QuestionRejected, QuestionReplied, QuestionStoreError, QuestionToolError,
};
use cordis_plugin_sdk::{
    Listener, PluginRunContext, PreparationError, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use serde_json::json;
use std::{
    error::Error,
    sync::{Arc, Mutex},
};
use support::lookup_service;
use tokio::runtime::Handle;

#[tokio::test]
async fn question_plugin_publishes_its_service_without_a_tool_runtime() -> Result<(), Box<dyn Error>>
{
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    assert!(lookup_service::<AskUserQuestionService>(&context).is_err());

    let fiber = context
        .spawn(PreparedPlugin::prepare(
            AskUserQuestionToolPlugin,
            config_with_origin("/work", "owner"),
        )?)
        .await?;

    let service = lookup_service::<AskUserQuestionService>(&context)?;
    // 服务背后是同一个工具实例，它向运行时声明的工具名与设计逐字一致。
    let definition = service.shared_tool().definition()?;
    assert_eq!(definition.name.as_str(), ASK_USER_QUESTION_TOOL_NAME);

    fiber.dispose().await?;
    assert!(lookup_service::<AskUserQuestionService>(&context).is_err());
    Ok(())
}

/// 带完整归属的配置；归属由装配方给出，缺了它工具不该挂载。
fn config_with_origin(directory: &str, owner: &str) -> AskUserQuestionConfig {
    AskUserQuestionConfig {
        origin: QuestionOrigin {
            directory: directory.to_owned(),
            owner_id: owner.to_owned(),
        },
        ..AskUserQuestionConfig::default()
    }
}

/// 归属不完整时拒绝挂载：否则工具照样登记，提问却记到一个谁也查不到的所有者下。
#[tokio::test]
async fn a_config_without_an_origin_is_rejected_before_the_tool_is_registered() {
    for origin in [
        QuestionOrigin {
            directory: String::new(),
            owner_id: "owner".to_owned(),
        },
        QuestionOrigin {
            directory: "/work".to_owned(),
            owner_id: String::new(),
        },
    ] {
        let config = AskUserQuestionConfig {
            origin,
            tool_scope: None,
            ..AskUserQuestionConfig::default()
        };
        let error = PreparedPlugin::prepare(AskUserQuestionToolPlugin, config)
            .err()
            .expect("an incomplete origin must fail in prepare");
        let PreparationError::Configuration(error) = error else {
            panic!("expected a configuration error, got {error:?}");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
    }
}

/// 插件退役时，已经发出、仍在等待答复的提问必须收到终态。
///
/// 工具注册被注销之后，已启动的执行体仍持有工具句柄并在等答复；如果退役只注销
/// 注册，提问会留在挂起表里，等待方永远收不到终态。
#[tokio::test]
async fn retiring_the_plugin_ends_its_pending_questions() -> Result<(), Box<dyn Error>> {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let store = PendingQuestionStore::new();
    let config = AskUserQuestionConfig {
        store: store.clone(),
        ..config_with_origin("/work", "owner")
    };
    let fiber = context
        .spawn(PreparedPlugin::prepare(AskUserQuestionToolPlugin, config)?)
        .await?;
    let service = lookup_service::<AskUserQuestionService>(&context)?;

    // 发出一次提问：它进入挂起表，执行体在等答复。
    let AskUserQuestionOutcome::Waiting { decision, .. } = service.tool().ask(
        &json!({
            "questions": [{
                "question": "继续吗？",
                "header": "确认",
                "options": [{"label": "继续", "description": "往下执行"}],
            }],
        })
        .to_string(),
        AskRequest {
            session_id: "s1".to_owned(),
            directory: "/work".to_owned(),
            owner_id: "owner".to_owned(),
            turn_id: Some("turn-1".to_owned()),
            tool: None,
            agent: None,
        },
    )?
    else {
        panic!("提问应当进入等待状态");
    };
    assert_eq!(store.len(), 1);

    fiber.dispose().await?;

    // 退役后提问按取消收口，挂起表清空，入口也关闭了。
    assert!(matches!(
        decision.await,
        Ok(QuestionDecision::Rejected { .. })
    ));
    assert!(store.is_empty());
    let blocked = store.register(PendingQuestion {
        id: "q2".to_owned(),
        session_id: "s1".to_owned(),
        directory: "/work".to_owned(),
        owner_id: "owner".to_owned(),
        questions: Vec::new(),
        tool: None,
        agent: None,
        turn_id: None,
    });
    assert_eq!(blocked.err(), Some(QuestionStoreError::SessionClosed));
    Ok(())
}

/// One `question.*` notification as the event bus delivered it: its type, its
/// source, the session it belongs to and the request it is about.
#[derive(Clone, Debug, PartialEq)]
struct SeenEvent {
    event_type: &'static str,
    source: String,
    session_id: String,
    request_id: String,
}

/// Registers a listener that records every `question.*` notification.
///
/// The listener stays registered for as long as the returned fiber lives.
async fn record_question_events(
    context: &cordis_plugin_sdk::Context,
) -> (Arc<Mutex<Vec<SeenEvent>>>, cordis_plugin_sdk::FiberHandle) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let handle = context
        .plugin(
            FunctionPlugin::new(
                "test.question-events",
                move |run: PluginRunContext, _: Arc<()>| {
                    let record = |event_type: &'static str, sink: &Arc<Mutex<Vec<SeenEvent>>>| {
                        let sink = Arc::clone(sink);
                        move |source: Option<String>,
                              session_id: Option<String>,
                              request_id: String| {
                            sink.lock().unwrap().push(SeenEvent {
                                event_type,
                                source: source.unwrap_or_default(),
                                session_id: session_id.unwrap_or_default(),
                                request_id,
                            });
                        }
                    };
                    let asked_sink = Arc::clone(&sink);
                    let asked = run
                        .on(Listener::<QuestionAsked>::sync(move |_, event| {
                            record("question.asked", &asked_sink)(
                                event.source.clone(),
                                event.session_id.clone(),
                                event.properties.id.clone(),
                            );
                            Ok(())
                        }))
                        .map(|_| ());
                    let replied_sink = Arc::clone(&sink);
                    let replied = run
                        .on(Listener::<QuestionReplied>::sync(move |_, event| {
                            record("question.replied", &replied_sink)(
                                event.source.clone(),
                                event.session_id.clone(),
                                event.properties.request_id.clone(),
                            );
                            Ok(())
                        }))
                        .map(|_| ());
                    let rejected_sink = Arc::clone(&sink);
                    let rejected = run
                        .on(Listener::<QuestionRejected>::sync(move |_, event| {
                            record("question.rejected", &rejected_sink)(
                                event.source.clone(),
                                event.session_id.clone(),
                                event.properties.request_id.clone(),
                            );
                            Ok(())
                        }))
                        .map(|_| ());
                    async move { asked.and(replied).and(rejected) }
                },
            ),
            (),
        )
        .await
        .expect("subscribe to question events");
    (events, handle)
}

/// The three `question.*` notifications reach the event bus in the unified
/// envelope. The source is fixed by the event type and the session is the one
/// the question belongs to; the business fields stay under `properties`.
#[tokio::test]
async fn question_notifications_are_published_in_the_unified_envelope() -> Result<(), Box<dyn Error>>
{
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let (events, _listener) = record_question_events(&context).await;
    let fiber = context
        .spawn(PreparedPlugin::prepare(
            AskUserQuestionToolPlugin,
            config_with_origin("/work", "owner"),
        )?)
        .await?;
    let service = lookup_service::<AskUserQuestionService>(&context)?;
    let arguments = json!({
        "questions": [{
            "question": "继续吗？",
            "header": "确认",
            "options": [{"label": "继续", "description": "往下执行"}],
        }],
    })
    .to_string();
    let request = || AskRequest {
        session_id: "s1".to_owned(),
        directory: "/work".to_owned(),
        owner_id: "owner".to_owned(),
        turn_id: Some("turn-1".to_owned()),
        tool: None,
        agent: None,
    };
    let ask = || -> Result<String, QuestionToolError> {
        match service.tool().ask(&arguments, request())? {
            AskUserQuestionOutcome::Waiting { request_id, .. } => Ok(request_id),
            outcome => panic!("提问应当进入等待状态，实际为 {outcome:?}"),
        }
    };

    let replied = ask()?;
    service.tool().reply(
        &replied,
        vec![QuestionAnswer {
            selected: vec!["继续".to_owned()],
            custom: None,
        }],
    )?;
    let rejected = ask()?;
    service.tool().reject(&rejected, Some("不需要"))?;

    fiber.dispose().await?;
    let events = events.lock().unwrap();
    let seen = |event_type: &'static str, request_id: &str| SeenEvent {
        event_type,
        source: EVENT_SOURCE.to_owned(),
        session_id: "s1".to_owned(),
        request_id: request_id.to_owned(),
    };
    assert_eq!(
        *events,
        [
            seen("question.asked", &replied),
            seen("question.replied", &replied),
            seen("question.asked", &rejected),
            seen("question.rejected", &rejected),
        ]
    );
    Ok(())
}
