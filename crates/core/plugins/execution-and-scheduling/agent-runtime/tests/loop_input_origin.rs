//! 验证 Loop 按输入来源把本次 Run 的输入写入会话，并把这条消息的标识随报告交出去。
//!
//! 首条消息标识是监听器在会话里定位“这次 Run 的消息”的起点：它必须等于会话里那条消息的
//! `uuid`；没有会话服务或写入失败时为空。

#[path = "support/loop_services.rs"]
mod loop_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeService, LoopFactory, LoopHandle,
};
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock, MessageExt};
use cordis_plugin_sdk::{FiberHandle, InjectSpec, Runtime};
use futures_util::StreamExt;
use loop_services::{
    RecordingSessions, TestContext, TestModel, final_answer_model, loop_context, prepared,
    publish_context, publish_model, publish_sessions,
};
use model_access_contracts::inference::{Chunk, LlmRuntimeApi};
use model_access_contracts::services::LlmRuntimeService;
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// 插件生成的输入：系统来源。
fn system_origin() -> InputOrigin {
    InputOrigin::System {
        plugin: "goal".into(),
        kind: "continuation".into(),
    }
}

fn input(origin: InputOrigin) -> LoopInput {
    LoopInput {
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("continue the goal"),
        cancellation: Default::default(),
        is_mute: None,
        origin,
        limits: LoopLimits::default(),
    }
}

/// 一次直接运行 Loop 的宿主资源。
struct Harness {
    /// 宿主和 Fiber 句柄必须活到运行结束，否则运行上下文会提前关闭。
    _host: Runtime,
    _fiber: FiberHandle,
    engine: LoopEngine,
    /// 会话服务替身；测试选择不发布会话服务时为空。
    sessions: Option<RecordingSessions>,
}

/// 装配宿主并返回 Loop 引擎：发布给定的模型；`with_sessions` 为真时再发布会话服务替身，
/// 并让上下文服务按会话已写入的消息装配请求（与生产的上下文插件一致）。
async fn harness(model: impl LlmRuntimeApi + 'static, with_sessions: bool) -> Harness {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let sessions = if with_sessions {
        Some(publish_sessions(&host).await)
    } else {
        None
    };
    let context = TestContext::default();
    if let Some(sessions) = &sessions {
        context.attach_sessions(sessions);
    }
    publish_context(&host, context).await;
    publish_model(&host, model).await;
    // Loop 通过运行上下文查找会话服务，查找前必须在这里声明它。
    let (plugin_ctx, fiber) = loop_context(
        &host,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>()
            .optional::<SessionService>(),
    )
    .await;
    Harness {
        _host: host,
        _fiber: fiber,
        engine: LoopEngine::new().with_plugin_ctx(plugin_ctx),
        sessions,
    }
}

/// 运行一次 Loop 并返回报告。
async fn run(engine: &LoopEngine, origin: InputOrigin) -> LoopReport {
    engine.create(input(origin)).unwrap().run().await
}

/// 模型请求一直不返回：它开始后通知测试，然后等待运行被取消。
fn waiting_model(started: Arc<tokio::sync::Notify>) -> impl LlmRuntimeApi + 'static {
    TestModel(move |_| {
        let started = started.clone();
        Ok(prepared(move |call| {
            futures_util::stream::once(async move {
                started.notify_one();
                call.signal.cancelled().await;
                Chunk::Finish(Err(core_contracts::ErrorCategory::Cancelled.into()))
            })
            .boxed()
        }))
    })
}

/// 提交给 Runtime 的一条输入。
fn request(text: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        "s".into(),
        Prompt::text(text),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

/// 等到一条提交的终态，取出其中被执行的运行报告。
fn executed(report: SubmissionReport) -> RunReport {
    match report.outcome {
        SubmissionOutcome::Executed(run) => run,
        other => panic!("expected an executed run, got {other:?}"),
    }
}

/// 系统来源的输入写成一条合成的用户消息，带三个来源标记；报告里的首条消息标识就是它。
#[tokio::test]
async fn system_origin_input_is_written_with_origin_markers() {
    let h = harness(final_answer_model(), true).await;
    let sessions = h
        .sessions
        .as_ref()
        .expect("the session service is published");

    let report = run(&h.engine, system_origin()).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let first = &sessions.appended()[0];
    assert!(matches!(first, Message::User(_)));
    let body = first.conversation().expect("a user message has a body");
    assert!(body.synthesized);
    assert_eq!(
        body.head.meta.get("inputOrigin").and_then(Value::as_str),
        Some("system")
    );
    assert_eq!(
        body.head.meta.get("inputPlugin").and_then(Value::as_str),
        Some("goal")
    );
    assert_eq!(
        body.head.meta.get("inputKind").and_then(Value::as_str),
        Some("continuation")
    );
    assert_eq!(
        report.first_message_id.as_deref(),
        Some(first.head().uuid.as_str())
    );
}

/// 用户来源的输入写成一条普通的用户消息，并带上“真实用户提示”标记。
#[tokio::test]
async fn user_origin_input_is_marked_as_a_user_prompt() {
    let h = harness(final_answer_model(), true).await;
    let sessions = h
        .sessions
        .as_ref()
        .expect("the session service is published");

    let report = run(&h.engine, InputOrigin::User).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let first = &sessions.appended()[0];
    assert!(matches!(first, Message::User(_)));
    let body = first.conversation().expect("a user message has a body");
    assert!(!body.synthesized);
    assert_eq!(
        body.head
            .meta
            .get("isUserPrompt")
            .and_then(|value| value.as_bool()),
        Some(true),
        "用户输入带用户提示标记，实际为 {:?}",
        body.head.meta
    );
    assert_eq!(
        report.first_message_id.as_deref(),
        Some(first.head().uuid.as_str())
    );
}

/// 首条消息标识指的是这次 Run 的输入，不是会话里更早的消息：会话里先有别的消息时，
/// 标识仍然是输入那一条的。
#[tokio::test]
async fn the_first_message_id_names_the_input_not_earlier_messages() {
    let h = harness(final_answer_model(), true).await;
    let sessions = h
        .sessions
        .as_ref()
        .expect("the session service is published");
    // 一次更早的运行先在会话里留下自己的输入与回复。
    run(&h.engine, InputOrigin::User).await;
    let earlier = sessions.appended().len();
    assert!(earlier >= 1, "更早的运行写入了它的输入");

    let report = run(&h.engine, system_origin()).await;

    // 一次运行会追加多条消息（输入与回复），所以要按内容认领本次运行的输入，而不是按位置。
    let appended = sessions.appended();
    let new_messages = &appended[earlier..];
    let input_message = new_messages
        .iter()
        .find(|message| {
            message
                .conversation()
                .is_some_and(|body| body.head.meta.contains_key("inputKind"))
        })
        .expect("本次运行的输入在新增消息里");
    assert_eq!(
        report.first_message_id.as_deref(),
        Some(input_message.head().uuid.as_str())
    );
    assert_ne!(
        report.first_message_id.as_deref(),
        Some(appended[0].head().uuid.as_str()),
        "标识不能落到会话里更早的消息上"
    );
}

/// 用户输入写入失败：运行失败，记在循环开始阶段，报告里没有首条消息标识。
#[tokio::test]
async fn a_failed_input_write_leaves_the_first_message_id_empty() {
    let h = harness(final_answer_model(), true).await;
    let sessions = h
        .sessions
        .as_ref()
        .expect("the session service is published");
    sessions.refuse_appends();

    let report = run(&h.engine, system_origin()).await;

    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert_eq!(report.errors[0].phase, ErrorPhase::LoopStart);
    assert_eq!(report.errors[0].reason, LoopErrorReason::HandlerFailed);
    assert!(sessions.appended().is_empty(), "被拒绝的写入不留在会话里");
    assert_eq!(
        report.first_message_id, None,
        "输入没有写入成功，没有可以定位的消息"
    );
}

/// 没有会话服务：会话服务是 Loop 的必需依赖，运行在写入用户输入处失败，报告里没有首条消息标识。
#[tokio::test]
async fn without_a_session_service_the_run_fails_before_any_turn() {
    let h = harness(final_answer_model(), false).await;

    let report = run(&h.engine, system_origin()).await;

    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert_eq!(report.errors[0].phase, ErrorPhase::LoopStart);
    assert_eq!(report.errors[0].reason, LoopErrorReason::HandlerFailed);
    assert_eq!(
        report.first_message_id, None,
        "输入没有写入成功，没有可以定位的消息"
    );
}

/// 输入写入之后运行被中止：报告仍然带上首条消息标识，被中止的 Run 同样能定位到它的消息。
#[tokio::test]
async fn an_interrupted_run_still_reports_its_first_message_id() {
    let started = Arc::new(tokio::sync::Notify::new());
    let h = harness(waiting_model(started.clone()), true).await;
    let sessions = h
        .sessions
        .as_ref()
        .expect("the session service is published");
    let handle = Arc::new(h.engine.create(input(system_origin())).unwrap());
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("the aborted run did not end")
        .unwrap();

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    let appended = sessions.appended();
    assert_eq!(appended.len(), 2, "输入和终止说明各一条");
    assert_eq!(
        appended
            .iter()
            .filter(|message| {
                message
                    .conversation()
                    .is_some_and(|body| body.head.meta.contains_key("agentInterrupted"))
            })
            .count(),
        1,
        "终止说明照常写入一次"
    );
    assert_eq!(
        report.first_message_id.as_deref(),
        Some(appended[0].head().uuid.as_str()),
        "标识是输入那一条，不是终止说明"
    );
}

/// 经 Runtime 运行时，Runtime 交给调用方的运行报告带上同一个首条消息标识。
#[tokio::test]
async fn the_run_report_carries_the_first_message_id_of_the_loop_report() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    publish_model(&host, final_answer_model()).await;
    let sessions = publish_sessions(&host).await;
    context_api.attach_sessions(&sessions);
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();

    let receipt = runtime.api.run_agent(request("hello")).await.unwrap();
    let report = runtime
        .api
        .wait_submission(&"s".into(), &receipt.submission_id)
        .await
        .unwrap();
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();

    let run = executed(report);
    assert_eq!(run.outcome, LoopOutcome::Completed);
    let first = &sessions.appended()[0];
    assert!(matches!(
        first.blocks(),
        [MessageBlock::Text { text }] if text == "hello"
    ));
    assert_eq!(
        run.first_message_id.as_deref(),
        Some(first.head().uuid.as_str()),
        "Runtime 的运行报告必须带上 Loop 报告里的标识"
    );
}

/// 系统来源的输入照样交给模型：装配请求时它是一条用户消息，内容就是输入正文。
///
/// 来源标记只留在会话消息上；模型请求是由会话消息装配出来的，这里核对模型实际收到的内容。
#[tokio::test]
async fn a_system_origin_input_reaches_the_model_as_its_text() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock().unwrap().push(
                call.messages
                    .iter()
                    .map(|message| message.clone())
                    .collect::<Vec<_>>(),
            );
            futures_util::stream::iter([loop_services::final_answer()]).boxed()
        }))
    });
    let h = harness(model, true).await;

    let report = run(&h.engine, system_origin()).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "只发出一次模型请求");
    let last = requests[0].last().expect("the request carries the input");
    assert_eq!(
        last.content,
        model_access_contracts::inference::MessageContent::Text("continue the goal".into()),
        "系统来源的输入作为最后一条用户消息交给模型"
    );
}
