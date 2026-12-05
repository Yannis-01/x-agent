//! The plugin publishes the question service, and withdrawing it takes the
//! service back. Without a mounted tool runtime the plugin still provides the
//! service, so the HTTP reply and reject paths stay reachable.
#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_tool_ask_user::{
    ASK_USER_QUESTION_TOOL_NAME, AskRequest, AskUserQuestionConfig, AskUserQuestionOutcome,
    AskUserQuestionService, AskUserQuestionToolPlugin, PendingQuestion, PendingQuestionStore,
    QuestionDecision, QuestionOrigin, QuestionStoreError,
};
use cordis_plugin_sdk::{PreparationError, PreparedPlugin, Runtime};
use serde_json::json;
use std::error::Error;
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
