//! 通过可控制完成时机的 Loop 句柄验证调度、代次隔离和终态交付。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{
    AgentRuntimeController, AgentRuntimePlugin, DefaultLoopFactory, QueueConsumedEvent,
    QueueSnapshotEvent,
};
use codeagent_plugin_task_jobs::plugin::jobs::{TaskNotification, TaskNotificationProperties};
use context_management_contracts::EventEnvelope;
use context_management_contracts::context::context_attachments::attachment_subtype;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::session::events::SessionClosedEvent;
use context_management_contracts::session::session::events::{
    SessionCloseReason, SessionClosedPayload,
};
use cordis_plugin_sdk::{Listener, Runtime};
use core_contracts::SessionId;
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{ContentBlock, ModelTargetOptions, PrepareCallOptions};
use task_jobs_contracts::TaskEvent;

mod support;
use support::loop_services::{
    TestContext, TestModel, final_answer, prepared, publish_context, publish_model,
    publish_sessions, publish_turn_attachment_collection, reply, tool_call_answer,
};

fn request(session: &str, text: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        session.into(),
        Prompt::text(text),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

/// 客户端请求声明静音时，输入照常写入会话，但写入的消息带静音标记。
#[tokio::test]
async fn muted_request_writes_a_muted_user_message() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let (_, sessions) = support::loop_services::publish_session_backed_context(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let mut input = request("muted-session", "goal objective");
    input.is_mute = Some(true);
    let receipt = runtime.api.run_agent(input).await.unwrap();
    let report = runtime
        .api
        .wait_submission(&"muted-session".into(), &receipt.submission_id)
        .await
        .unwrap();
    assert!(matches!(
        report.outcome,
        SubmissionOutcome::Executed(run) if run.outcome == LoopOutcome::Completed
    ));
    let persisted = sessions
        .appended()
        .into_iter()
        .find(|message| {
            matches!(
                message,
                context_management_contracts::session::Message::User(_)
            )
        })
        .expect("the muted input must still be persisted");
    assert!(
        persisted.head().is_mute,
        "the muted request must write a muted message"
    );
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 首次提交立即返回实际 Run，仍可按提交标识等待结果。
#[tokio::test]
async fn idle_run_uses_context_and_model_services() {
    let model = TestModel(|_| {
        Ok(prepared(|call| {
            assert_eq!(call.system[0].text, "system from context");
            assert_eq!(
                call.messages.last().unwrap().content,
                model_access_contracts::inference::MessageContent::Text("hello".into())
            );
            let text = ContentBlock::Text {
                text: "from runtime API".into(),
                citations: None,
                cache_control: None,
            };
            stream::iter([reply(vec![text], 3)]).boxed()
        }))
    });
    let host = Runtime::new(tokio::runtime::Handle::current());
    let session_context = TestContext::default();
    publish_context(&host, session_context.clone()).await;
    publish_model(&host, model).await;
    let sessions = publish_sessions(&host).await;
    session_context.attach_sessions(&sessions);
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let receipt = runtime
        .api
        .run_agent(request("queued-session", "hello"))
        .await
        .unwrap();
    let RunDisposition::Started { run_id } = receipt.disposition else {
        panic!("idle prompt must start immediately");
    };
    let result = runtime
        .api
        .wait_submission(&"queued-session".into(), &receipt.submission_id)
        .await
        .unwrap();
    let SubmissionOutcome::Executed(report) = result.outcome else {
        panic!("expected an executed run");
    };
    assert_eq!(run_id, report.run_id);
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.reply.as_deref(), Some("from runtime API"));
    assert_eq!(report.usage.model_requests, 1);
    assert_eq!(report.usage.prompt_tokens, 3);
    // Runtime 受理输入时先获取会话（未创建则创建），Loop 装配请求上下文时再读取一次。
    assert_eq!(
        session_context.events(),
        ["get", "create", "get", "snapshot"]
    );
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

#[tokio::test]
async fn queued_run_without_llm_service_finishes_without_submission() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    support::loop_services::publish_session_backed_context(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let receipt = runtime
        .api
        .run_agent(request("queued-session", "hello"))
        .await
        .unwrap();
    let result = runtime
        .api
        .wait_submission(&"queued-session".into(), &receipt.submission_id)
        .await
        .unwrap();
    let SubmissionOutcome::Executed(report) = result.outcome else {
        panic!("expected an executed run");
    };
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turn_count, 1);
    assert_eq!(report.usage.model_requests, 0);
    assert!(report.reply.is_none());
    assert!(report.errors.is_empty());
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

#[tokio::test]
async fn session_closed_disposes_the_runtime_instance_for_that_session() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    support::loop_services::publish_session_backed_context(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let receipt = runtime
        .api
        .run_agent(request("closed-session", "hello"))
        .await
        .unwrap();
    let report = runtime
        .api
        .wait_submission(&"closed-session".into(), &receipt.submission_id)
        .await
        .unwrap();
    assert!(matches!(
        report.outcome,
        SubmissionOutcome::Executed(run) if run.outcome == LoopOutcome::Completed
    ));
    context
        .emit::<SessionClosedEvent>(
            EventEnvelope::new(
                "00000000-0000-7000-8000-000000000000",
                "test",
                "1970-01-01T00:00:00.000Z",
                SessionClosedPayload {
                    cwd: None,
                    reason: SessionCloseReason::UserRequest,
                    parent_session_id: None,
                    parent_type: None,
                },
            )
            .with_session_id("closed-session"),
        )
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(matches!(
        runtime.api.status(&"closed-session".into()),
        Err(AgentError::NotFound)
    ));
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 调用方未指定模型时实例快照保持 `None`，不把运行时默认值当作真实模型写进实例。
#[tokio::test]
async fn unspecified_model_stays_empty_in_the_instance_snapshot() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "hello")).await.unwrap();
    let control = calls.recv().await.unwrap();
    assert_eq!(control.input.agent_context.presenter.model, None);
    control.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 交互式语义来自进程的启动方式：宿主没有发布启动上下文时，实例按交互式受理。
#[tokio::test]
async fn an_undeclared_launch_is_interactive() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime
        .run_agent(request("declared", "hello"))
        .await
        .unwrap();
    let control = calls.recv().await.unwrap();
    assert!(control.input.agent_context.interactive);
    control.complete();
    runtime
        .get(&"declared".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    assert!(runtime.status(&"declared".into()).unwrap().interactive);
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 宿主发布非交互式启动后，同一进程里的实例在上下文与快照中一致。
#[tokio::test]
async fn a_non_interactive_launch_is_shared_by_every_instance() {
    let test_context = support::non_interactive_context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime
        .run_agent(request("headless", "hello"))
        .await
        .unwrap();
    let control = calls.recv().await.unwrap();
    assert!(!control.input.agent_context.interactive);
    control.complete();
    // 同一实例的后续 Run 沿用进程的启动方式。
    let revisit_receipt = runtime
        .run_agent(request("headless", "again"))
        .await
        .unwrap();
    let revisit = calls.recv().await.unwrap();
    assert!(!revisit.input.agent_context.interactive);
    revisit.complete();
    let handle = runtime.get(&"headless".into()).unwrap();
    handle.wait(receipt.submission_id).await.unwrap();
    handle.wait(revisit_receipt.submission_id).await.unwrap();
    let snapshots = runtime.list().unwrap();
    assert_eq!(snapshots.len(), 1);
    assert!(!snapshots[0].interactive);
    assert!(!runtime.status(&"headless".into()).unwrap().interactive);
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 未指定模型时不提交模型目标；显式指定时按规范化后的快照提交。
#[tokio::test]
async fn model_target_and_output_limit_are_sent_for_a_specified_model() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&observed);
    let model = TestModel(move |options: Option<PrepareCallOptions>| {
        recorder.lock().unwrap().push(options.map(|options| {
            let limit = options
                .controls
                .and_then(|controls| controls.max_output_tokens_override);
            (options.target, limit)
        }));
        Ok(prepared(|_| stream::iter([final_answer()]).boxed()))
    });
    let host = Runtime::new(tokio::runtime::Handle::current());
    support::loop_services::publish_session_backed_context(&host).await;
    publish_model(&host, model).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();

    let unspecified = runtime
        .api
        .run_agent(request("without-model", "hello"))
        .await
        .unwrap();
    runtime
        .api
        .wait_submission(&"without-model".into(), &unspecified.submission_id)
        .await
        .unwrap();
    let mut options = AgentOptions::new("agent".into(), "assistant");
    let mut selected = ModelRef::new(" provider ", " model ");
    selected.max_tokens = Some(64);
    options.presenter.model = Some(selected);
    let specified = runtime
        .api
        .run_agent(RunAgentRequest::new(
            "with-model".into(),
            Prompt::text("hello"),
            options,
        ))
        .await
        .unwrap();
    runtime
        .api
        .wait_submission(&"with-model".into(), &specified.submission_id)
        .await
        .unwrap();

    {
        let targets = observed.lock().unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(
            targets[0], None,
            "an unspecified model must not send a target"
        );
        assert_eq!(
            targets[1],
            Some((
                Some(ModelTargetOptions {
                    route: Some("provider".into()),
                    model_id: Some("model".into()),
                }),
                Some(64),
            )),
            "the model and its output limit are passed during preparation"
        );
    }

    let mut invalid = AgentOptions::new("agent".into(), "assistant");
    invalid.presenter.model = Some(ModelRef::new(" ", "model"));
    assert_eq!(
        runtime
            .api
            .run_agent(RunAgentRequest::new(
                "invalid-model".into(),
                Prompt::text("hello"),
                invalid,
            ))
            .await
            .unwrap_err(),
        AgentError::InvalidInput
    );
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// `agent_type` 是可选标签：空串表示调用方未指定类型，不被当作非法输入。
#[tokio::test]
async fn unset_agent_type_is_accepted_as_an_empty_label() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    support::loop_services::publish_session_backed_context(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let mut request = request("empty-agent-type", "hello");
    request.agent_options.agent_type = String::new();
    let receipt = runtime.api.run_agent(request).await.unwrap();
    let report = runtime
        .api
        .wait_submission(&SessionId::from("empty-agent-type"), &receipt.submission_id)
        .await
        .unwrap();
    assert!(matches!(report.outcome, SubmissionOutcome::Executed(_)));
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 契约接口上的等待不需要实现类的句柄：排队输入等到执行完成，未知目标按稳定错误码返回。
#[tokio::test]
async fn wait_submission_on_the_api_delivers_the_report_without_a_handle() {
    let model = TestModel(|_| {
        Ok(prepared(|call| {
            assert_eq!(
                call.messages.last().unwrap().content,
                model_access_contracts::inference::MessageContent::Text("hello".into())
            );
            let text = ContentBlock::Text {
                text: "done".into(),
                citations: None,
                cache_control: None,
            };
            stream::iter([reply(vec![text], 1)]).boxed()
        }))
    });
    let host = Runtime::new(tokio::runtime::Handle::current());
    support::loop_services::publish_session_backed_context(&host).await;
    publish_model(&host, model).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let session = SessionId::from("wait-session");
    let receipt = runtime
        .api
        .run_agent(request("wait-session", "hello"))
        .await
        .unwrap();
    let report = runtime
        .api
        .wait_submission(&session, &receipt.submission_id)
        .await
        .unwrap();
    assert_eq!(report.submission_id, receipt.submission_id);
    let SubmissionOutcome::Executed(run) = report.outcome else {
        panic!("expected an executed run");
    };
    assert_eq!(run.reply.as_deref(), Some("done"));
    assert!(!report.abort_requested);

    assert_eq!(
        runtime
            .api
            .wait_submission(&session, &SubmissionId::from("unknown"))
            .await
            .unwrap_err(),
        AgentError::UnknownId
    );
    assert_eq!(
        runtime
            .api
            .wait_submission(&SessionId::from("missing"), &receipt.submission_id)
            .await
            .unwrap_err(),
        AgentError::NotFound
    );
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 旧句柄应能领取已结算报告，且无法取消同会话的新代次。
#[tokio::test]
async fn run_is_waitable_after_disposal_and_new_generation_is_distinct() {
    let test_context = support::context_test_context().await;
    let runtime = AgentRuntimeController::with_delegates(
        test_context.ctx.clone(),
        RuntimeConfig::default(),
        DefaultLoopFactory::default(),
    )
    .unwrap();
    let session = SessionId::from("session");
    let receipt = runtime.run_agent(request("session", "one")).await.unwrap();
    let handle = runtime.get(&session).unwrap();
    let completed = handle.wait(receipt.submission_id.clone()).await.unwrap();
    assert!(matches!(&completed.outcome, SubmissionOutcome::Executed(run) if run.safe_exit));
    handle.dispose().await.unwrap();
    assert_eq!(completed, handle.wait(receipt.submission_id).await.unwrap());
    let next = runtime.run_agent(request("session", "two")).await.unwrap();
    assert_ne!(next.instance_id, receipt.instance_id);
    assert_eq!(handle.abort().await.unwrap_err(), AgentError::StaleInstance);
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
    assert_eq!(
        runtime
            .run_agent(request("session", "three"))
            .await
            .unwrap_err(),
        AgentError::RuntimeClosed
    );
}
use std::sync::{Arc, Mutex, atomic::Ordering};
use support::controlled_loop::controlled;

/// 读取时的 Loop 采样会写回状态机并进入本次返回的 AgentState，但不改变已发布的快照，也不发布。
#[tokio::test]
async fn loop_interrupting_is_a_read_time_observation_without_publishing() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "status")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let driver = calls.recv().await.unwrap();
    let updates = handle.subscribe_state();

    driver.interrupting.store(true, Ordering::SeqCst);
    let snapshot = handle.status();
    assert_eq!(
        snapshot.agent_state.agent_status,
        AgentStatus::Running,
        "loop observation must not drive the instance status"
    );
    assert_eq!(
        snapshot.agent_state.loop_status,
        LoopStatus::Interrupting,
        "the read samples the loop handle"
    );

    // watch 只承载 Runtime 的调度事件；Loop 侧的观测不发布，也不唤醒订阅者。
    assert!(
        !updates.has_changed().unwrap(),
        "a loop-side observation must not publish to the watch"
    );
    let published = *updates.borrow();
    assert_eq!(published.agent_status, AgentStatus::Running);
    assert_eq!(
        published.loop_status,
        LoopStatus::Running,
        "the published state keeps the transition-time loop status"
    );

    driver.complete();
    handle.wait(receipt.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 读取快照时采样 Loop 并写回状态机，但不发布；发布只由调度事件触发。
#[tokio::test]
async fn status_reads_sample_the_loop_without_publishing() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "version")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let driver = calls.recv().await.unwrap();
    let updates = handle.subscribe_state();

    let first = handle.status();
    assert_eq!(first.agent_state.agent_status, AgentStatus::Running);
    assert_eq!(first.agent_state.loop_status, LoopStatus::Running);
    let second = handle.status();
    assert_eq!(
        second.agent_state, first.agent_state,
        "a stable read repeats"
    );

    driver.interrupting.store(true, Ordering::SeqCst);
    let observed = handle.status();
    assert_eq!(
        observed.agent_state.agent_status,
        AgentStatus::Running,
        "a loop-side interrupt is an observation, not an instance status"
    );
    assert_eq!(observed.agent_state.loop_status, LoopStatus::Interrupting);
    // 已发布快照不承载 Loop 观测。
    let published = *updates.borrow();
    assert_eq!(published.loop_status, LoopStatus::Running);

    driver.complete();
    handle.wait(receipt.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}
/// 让多个会话同时持有活动 Run，核对会话内 FIFO 与取消隔离。
#[tokio::test]
async fn fifo_isolated_by_session_and_abort_only_affects_target_run() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(
        &test_context,
        RuntimeConfig {
            max_pending_inputs: 1,
            ..RuntimeConfig::default()
        },
    );
    let first = runtime.run_agent(request("a", "first")).await.unwrap();
    let control = calls.recv().await.unwrap();
    let handle = runtime.get(&"a".into()).unwrap();
    let next = runtime.run_agent(request("a", "next")).await.unwrap();
    assert_eq!(next.disposition, RunDisposition::Queued { position: 1 });
    assert_eq!(
        runtime.run_agent(request("a", "excess")).await.unwrap_err(),
        AgentError::QueueFull
    );
    let mut parallel_request = request("b", "other");
    parallel_request.agent_options.source = "compact".into();
    let parallel = runtime.run_agent(parallel_request).await.unwrap();
    let other = calls.recv().await.unwrap();
    assert!(control.input.agent_context.source.is_none());
    assert_eq!(other.input.agent_context.source.as_deref(), Some("compact"));
    assert_ne!(first.instance_id, parallel.instance_id);
    assert!(!Arc::ptr_eq(
        &control.input.agent_context,
        &other.input.agent_context
    ));
    assert_eq!(
        handle
            .abort_run(other.input.run_id.clone())
            .await
            .unwrap()
            .disposition,
        AbortDisposition::StaleRun
    );
    assert_eq!(
        handle.abort().await.unwrap().disposition,
        AbortDisposition::Accepted
    );
    assert_eq!(
        handle.abort().await.unwrap().disposition,
        AbortDisposition::AlreadyInterrupting
    );
    assert_eq!(control.aborts.load(Ordering::SeqCst), 1);
    assert!(!other.input.cancellation.is_cancelled());
    assert!(calls.try_recv().is_err());
    let context = control.input.agent_context.clone();
    let first_run = control.input.run_id.clone();
    control.complete();
    let result = handle.wait(first.submission_id).await.unwrap();
    assert!(result.abort_requested);
    assert!(
        matches!(result.outcome,SubmissionOutcome::Executed(run) if run.outcome==LoopOutcome::Completed)
    );
    let second = calls.recv().await.unwrap();
    // 配置快照按 Run 现拼：同一实例的下一 Run 换一份 `AgentContext`，身份与代次不变。
    assert_eq!(context.identity, second.input.agent_context.identity);
    assert_eq!(context.generation, second.input.agent_context.generation);
    assert_ne!(first_run, second.input.run_id);
    assert!(!second.input.cancellation.is_cancelled());
    assert_eq!(second.input.submission_id, next.submission_id);
    assert_eq!(
        handle.abort_run(first_run).await.unwrap().disposition,
        AbortDisposition::StaleRun
    );
    second.complete();
    other.complete();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 在进入 Loop 前取消或创建失败时，队首都应继续获得执行机会。
#[tokio::test]
async fn pending_abort_and_creation_failure_release_the_next_input() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let pending = runtime.run_agent(request("s", "skip")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    handle.abort().await.unwrap();
    let failed = runtime
        .run_agent(request("s", "create-fails"))
        .await
        .unwrap();
    let next = runtime.run_agent(request("s", "next")).await.unwrap();
    // 取消与启动之间没有同步点：worker 可能已经进入 Loop。把它放行，让这条输入仍有终态，
    // 而不是让测试悬在 "启动前取消" 这一侧。
    while let Ok(driver) = calls.try_recv() {
        assert_eq!(
            driver.input.submission_id, pending.submission_id,
            "only the aborted run may reach the loop before the queue advances"
        );
        driver.complete();
    }
    let result = handle.wait(pending.submission_id).await.unwrap();
    assert!(result.abort_requested);
    match result.outcome {
        SubmissionOutcome::CancelledBeforeStart => {}
        SubmissionOutcome::Executed(run) => {
            assert_eq!(run.outcome, LoopOutcome::Completed);
        }
        other => panic!("unexpected terminal outcome: {other:?}"),
    }
    let failure = handle.wait(failed.submission_id).await.unwrap();
    assert_eq!(
        failure.outcome,
        SubmissionOutcome::NotProcessed(NotProcessedReason::StartFailed)
    );
    assert_eq!(
        handle.wait_run(failure.run_id.unwrap()).await.unwrap_err(),
        AgentError::LoopCreateFailed
    );
    let only = calls.recv().await.unwrap();
    assert_eq!(only.input.submission_id, next.submission_id);
    only.complete();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 身份错配、清理不安全或 worker panic 后实例应隔离并结算等候输入。
#[tokio::test]
async fn malformed_report_cleanup_failure_and_panics_quarantine_the_instance() {
    for mode in ["mismatch", "unsafe", "panic"] {
        let test_context = support::context_test_context().await;
        let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
        let first = runtime.run_agent(request("s", "one")).await.unwrap();
        let queued = runtime.run_agent(request("s", "two")).await.unwrap();
        let handle = runtime.get(&"s".into()).unwrap();
        let control = calls.recv().await.unwrap();
        let mut report = control.report();
        match mode {
            "mismatch" => {
                report.submission_id = "wrong".into();
                control.reply.send(report).unwrap();
            }
            "unsafe" => {
                report.cleanup.errors.push(failure());
                control.reply.send(report).unwrap();
            }
            _ => drop(control.reply),
        }
        let result = handle.wait(first.submission_id).await.unwrap();
        if mode == "unsafe" {
            assert!(matches!(result.outcome,SubmissionOutcome::Executed(run) if !run.safe_exit))
        } else {
            assert_eq!(
                result.outcome,
                SubmissionOutcome::NotProcessed(NotProcessedReason::Faulted)
            );
            assert_eq!(
                handle.wait_run(result.run_id.unwrap()).await.unwrap_err(),
                if mode == "mismatch" {
                    AgentError::StaleReport
                } else {
                    AgentError::WorkerFaulted
                }
            );
        }
        assert_eq!(
            handle.wait(queued.submission_id).await.unwrap().outcome,
            SubmissionOutcome::NotProcessed(NotProcessedReason::Faulted)
        );
        // 清理不安全时保留占用，禁止命令或新 Run 越过未核实的执行。
        let state = test_context
            .host
            .context()
            .lease::<session_state_contracts::SessionStateService>()
            .unwrap();
        assert_eq!(
            state.api.get_status(&"s".into()).unwrap().status,
            session_state_contracts::SessionStatus::Busy
        );
        assert_eq!(
            handle.abort().await.unwrap().disposition,
            AbortDisposition::NotRunning
        );
        assert_eq!(
            runtime.run_agent(request("s", "three")).await.unwrap_err(),
            AgentError::InstanceFaulted
        );
        handle.dispose().await.unwrap();
    }
}
fn failure() -> LoopError {
    LoopError {
        turn_id: None,
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::HandlerFailed,
        message: "fixture".into(),
        retryable: false,
    }
}

/// 模型失败保留本次失败报告，未接管的输入仍可独立执行。
#[tokio::test]
async fn failed_run_preserves_errors_and_retries_unwritten_input() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let first = runtime.run_agent(request("s", "one")).await.unwrap();
    let queued = runtime.run_agent(request("s", "two")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let control = calls.recv().await.unwrap();
    let mut report = control.report();
    let run_id = report.run_id.clone();
    report.outcome = LoopOutcome::Failed;
    report.errors.push(failure());
    control.reply.send(report).unwrap();
    let outcome = handle.wait(first.submission_id).await.unwrap().outcome;
    assert!(
        matches!(outcome,SubmissionOutcome::Executed(run) if run.safe_exit && run.errors==vec![failure()])
    );
    let next = calls.recv().await.unwrap();
    assert_ne!(next.input.run_id, run_id);
    assert_eq!(next.input.submission_id, queued.submission_id);
    next.complete();
    assert!(
        matches!(handle.wait(queued.submission_id).await.unwrap().outcome, SubmissionOutcome::Executed(run) if run.outcome == LoopOutcome::Completed)
    );
    handle.wait_idle().await.unwrap();
    assert!(calls.try_recv().is_err());
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 关闭超时仍拒绝新提交，重试时继续等待原先的运行。
#[tokio::test]
async fn shutdown_timeout_closes_admission_retry_joins_original_run() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(
        &test_context,
        RuntimeConfig {
            drain_timeout: std::time::Duration::from_millis(5),
            ..Default::default()
        },
    );
    let first = runtime.run_agent(request("s", "one")).await.unwrap();
    let control = calls.recv().await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let queued = runtime.run_agent(request("s", "two")).await.unwrap();
    assert_eq!(
        runtime
            .shutdown(ShutdownMode::AbortActive)
            .await
            .unwrap_err(),
        AgentError::CleanupTimeout
    );
    assert_eq!(runtime.lifecycle(), RuntimeLifecycle::Closing);
    // 关闭把 Agent 状态推进到 Disposing；活动 Run 仍在取消/结算。
    assert_eq!(
        handle.status().agent_state.agent_status,
        AgentStatus::Disposing
    );
    assert!(control.input.cancellation.is_cancelled());
    assert_eq!(
        runtime
            .run_agent(request("other", "three"))
            .await
            .unwrap_err(),
        AgentError::RuntimeClosed
    );
    assert_eq!(
        handle.wait(queued.submission_id).await.unwrap().outcome,
        SubmissionOutcome::NotProcessed(NotProcessedReason::Closing)
    );
    control.complete();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
    assert!(
        !handle
            .wait(first.submission_id)
            .await
            .unwrap()
            .abort_requested
    );
    assert_eq!(runtime.lifecycle(), RuntimeLifecycle::Closed);
}
/// 规范化的名单可以复用同一实例，过期和从未分配的标识返回不同错误。
#[tokio::test]
async fn admission_normalizes_tool_policy_and_distinguishes_expired_from_unknown() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(
        &test_context,
        RuntimeConfig {
            max_instances: 1,
            outcome_capacity: 1,
            ..Default::default()
        },
    );
    let mut first_request = request("s", "same prompt");
    first_request.agent_options.presenter.tool_policy = Some(ToolPolicy {
        allow: Some(vec![" tool ".into(), "tool".into(), " ".into()]),
        deny: vec!["blocked".into()],
        ..ToolPolicy::default()
    });
    let first = runtime.run_agent(first_request.clone()).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let first_call = calls.recv().await.unwrap();
    let first_run = first_call.input.run_id.clone();
    let policy = first_call
        .input
        .agent_context
        .presenter
        .tool_policy
        .as_ref()
        .expect("normalized tool policy");
    assert_eq!(policy.allow, Some(vec!["tool".into()]));
    assert_eq!(
        runtime
            .run_agent(request("another", "busy"))
            .await
            .unwrap_err(),
        AgentError::InstanceLimit
    );
    first_call.complete();
    handle.wait(first.submission_id.clone()).await.unwrap();
    first_request
        .agent_options
        .presenter
        .tool_policy
        .as_mut()
        .unwrap()
        .allow = Some(vec!["tool".into()]);
    let next = runtime.run_agent(first_request).await.unwrap();
    assert_ne!(first.submission_id, next.submission_id);
    calls.recv().await.unwrap().complete();
    handle.wait(next.submission_id).await.unwrap();
    assert_eq!(
        handle.wait(first.submission_id).await.unwrap_err(),
        AgentError::ReportExpired
    );
    assert_eq!(
        handle.wait_run(first_run).await.unwrap_err(),
        AgentError::ReportExpired
    );
    assert_eq!(
        handle.wait("other".into()).await.unwrap_err(),
        AgentError::UnknownId
    );
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 状态机对外只呈现 idle/busy，并按动作发出事件。
#[tokio::test]
async fn state_machine_emits_lifecycle_events_through_ctx() {
    let test_context = support::context_test_context().await;
    let seen = Arc::new(Mutex::new(Vec::<(&'static str, String)>::new()));
    let abort_requested = Arc::new(Mutex::new(None));
    let mut guards = Vec::new();
    macro_rules! listen_lifecycle {
        ($event:ty, $name:literal) => {{
            let sink = seen.clone();
            guards.push(
                test_context
                    .ctx
                    .on(Listener::<$event>::sync(move |_, payload| {
                        let payload = &payload.properties;
                        sink.lock().unwrap().push((
                            $name,
                            format!(
                                "{}|{:?}",
                                payload.identity.session_id, payload.agent_state.agent_status
                            ),
                        ));
                        Ok(())
                    }))
                    .unwrap(),
            );
        }};
    }
    listen_lifecycle!(ev::AgentCreatedEvent, "agent-runtime/agent.created");
    listen_lifecycle!(ev::AgentStartedEvent, "agent-runtime/agent.started");
    listen_lifecycle!(ev::AgentAbortingEvent, "agent-runtime/agent.aborting");
    listen_lifecycle!(ev::AgentDisposingEvent, "agent-runtime/agent.disposing");
    listen_lifecycle!(ev::AgentDisposedEvent, "agent-runtime/agent.disposed");
    listen_lifecycle!(ev::LoopStartedEvent, "agent-runtime/loop.started");
    listen_lifecycle!(ev::LoopAbortingEvent, "agent-runtime/loop.aborting");
    {
        let sink = seen.clone();
        let abort_requested = abort_requested.clone();
        guards.push(
            test_context
                .ctx
                .on(Listener::<ev::AgentCompletedEvent>::sync(
                    move |_, payload| {
                        let payload = &payload.properties;
                        *abort_requested.lock().unwrap() = Some(payload.abort_requested);
                        sink.lock().unwrap().push((
                            "agent-runtime/agent.completed",
                            format!("{}|{:?}", payload.run_id, payload.outcome),
                        ));
                        Ok(())
                    },
                ))
                .unwrap(),
        );
    }

    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "state")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let control = calls.recv().await.unwrap();

    // 等 Loop 句柄绑定，此时 created/started 与 loop.started 已经同步发出。
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if handle.status().agent_state.loop_status == LoopStatus::Running {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("loop must be bound");

    let mut cursor = 0;
    let take = |cursor: &mut usize| {
        let all = seen.lock().unwrap();
        let names: Vec<&str> = all[*cursor..].iter().map(|(name, _)| *name).collect();
        *cursor = all.len();
        names
    };
    assert_eq!(
        take(&mut cursor),
        [
            "agent-runtime/agent.created",
            "agent-runtime/agent.started",
            "agent-runtime/loop.started"
        ]
    );
    let view = handle.snapshot_view();
    assert_eq!(view.identity.session_id.as_str(), "s");
    assert_eq!(
        view.agent_state.status,
        VisibilityStatus::Busy,
        "an active run is busy"
    );

    handle.abort().await.unwrap();
    assert_eq!(
        take(&mut cursor),
        [
            "agent-runtime/agent.aborting",
            "agent-runtime/loop.aborting"
        ]
    );

    control.complete();
    handle.wait(receipt.submission_id).await.unwrap();
    assert_eq!(take(&mut cursor), ["agent-runtime/agent.completed"]);
    {
        let all = seen.lock().unwrap();
        let (_, summary) = all.last().unwrap();
        // 受控 Loop 不响应中止，仍按完成报告；中止请求由载荷的 abort_requested 单独携带。
        assert!(
            summary.ends_with("|Completed"),
            "the controlled loop reports Completed: {summary}"
        );
    }
    assert_eq!(*abort_requested.lock().unwrap(), Some(true));
    assert_eq!(
        handle.snapshot_view().agent_state.status,
        VisibilityStatus::Idle,
        "a settled run is idle"
    );

    handle.dispose().await.unwrap();
    assert_eq!(
        take(&mut cursor),
        [
            "agent-runtime/agent.disposing",
            "agent-runtime/agent.disposed"
        ]
    );
    {
        let all = seen.lock().unwrap();
        let (_, summary) = all.last().unwrap();
        assert_eq!(summary, "s|Disposed");
    }

    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 运行结束与对外状态变化经 ctx.emit 发布：completed → status_changed。
#[tokio::test]
async fn run_completion_and_status_are_emitted_through_ctx() {
    let test_context = support::context_test_context().await;
    let seen = Arc::new(Mutex::new(
        Vec::<(&'static str, Option<String>, String)>::new(),
    ));
    let mut guards = Vec::new();
    macro_rules! listen {
        ($event:ty, $name:literal, $session:expr, |$payload:ident| $detail:expr) => {{
            let sink = seen.clone();
            guards.push(
                test_context
                    .ctx
                    .on(Listener::<$event>::sync(move |_, $payload| {
                        let $payload = &$payload.properties;
                        sink.lock().unwrap().push(($name, $session, $detail));
                        Ok(())
                    }))
                    .unwrap(),
            );
        }};
    }
    listen!(
        ev::AgentCompletedEvent,
        "agent-runtime/agent.completed",
        None,
        |payload| format!("{}:{:?}", payload.run_id, payload.outcome)
    );
    listen!(
        ev::AgentStatusChangedEvent,
        "agent-runtime/agent.status_changed",
        Some(payload.identity.session_id.to_string()),
        |payload| format!("{:?}", payload.status)
    );
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "events")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let control = calls.recv().await.unwrap();
    let run_id = control.input.run_id.clone();
    assert_eq!(
        receipt.disposition,
        RunDisposition::Started {
            run_id: run_id.clone()
        }
    );
    control.complete();
    handle.wait(receipt.submission_id).await.unwrap();

    let recorded = seen.lock().unwrap().clone();
    let names: Vec<&str> = recorded.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(
        names,
        [
            "agent-runtime/agent.completed",
            "agent-runtime/agent.status_changed"
        ]
    );
    assert_eq!(recorded[0].2, format!("{run_id}:Completed"));
    assert_eq!(recorded[1].2, "Idle");
    assert_eq!(recorded[1].1.as_deref(), Some("s"));

    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 错过末轮的输入原位退回，后面的命令仍然阻止第三次提交。
#[tokio::test]
async fn leftover_steer_input_starts_the_next_run() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let first = runtime.run_agent(request("s", "first")).await.unwrap();
    let control = calls.recv().await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();

    let steered = runtime.run_agent(request("s", "steer")).await.unwrap();
    assert_eq!(steered.disposition, RunDisposition::Queued { position: 1 });
    let state = test_context
        .host
        .context()
        .lease::<session_state_contracts::SessionStateService>()
        .unwrap();
    use session_state_contracts::{EnqueueRequest, WorkDisplay, WorkKind, WorkPayload, WorkSource};
    state
        .api
        .enqueue(EnqueueRequest {
            session_id: "s".into(),
            id: "cmd-compact".into(),
            owner: "compact".into(),
            principal: "launcher".into(),
            source: WorkSource::Client,
            kind: WorkKind::Command("compact".into()),
            payload: WorkPayload::Command {
                intent: "test".into(),
            },
            display: Some(WorkDisplay {
                text: "/compact".into(),
            }),
        })
        .unwrap();
    let queued = runtime.run_agent(request("s", "queued")).await.unwrap();
    assert_eq!(queued.disposition, RunDisposition::Queued { position: 3 });
    // 末轮收集后才到达的通知不得越过等待中的命令和后续客户端输入。
    for _ in 0..2 {
        test_context
            .host
            .context()
            .emit::<TaskNotification>(task_event(task_notification("s")))
            .unwrap();
    }
    assert_eq!(state.api.list(&"s".into()).unwrap().items.len(), 3);
    let waiter = handle.wait(steered.submission_id.clone());
    tokio::pin!(waiter);
    assert!(futures_util::poll!(&mut waiter).is_pending());

    control.complete();
    handle.wait(first.submission_id).await.unwrap();

    // 第一条插队输入按受理顺序排到已有排队输入之前，作为下一轮 Run 的输入。
    let next = calls.recv().await.unwrap();
    assert_eq!(next.input.prompt.text, "steer");
    assert_eq!(next.input.submission_id, steered.submission_id);
    assert!(futures_util::poll!(&mut waiter).is_pending());
    let next_run = next.input.run_id.clone();
    next.complete();
    assert_eq!(waiter.await.unwrap().run_id, Some(next_run));
    handle.wait_idle().await.unwrap();
    assert_eq!(
        state
            .api
            .list(&"s".into())
            .unwrap()
            .ready_command
            .as_deref(),
        Some("cmd-compact")
    );
    assert!(calls.try_recv().is_err());
    let after = state.api.list(&"s".into()).unwrap().items;
    assert_eq!(after.len(), 3);
    assert_eq!(after[0].id, "cmd-compact");
    assert_eq!(after[1].id, queued.submission_id.as_str());
    assert_eq!(after[2].source, WorkSource::Internal);
    session_state_contracts::with_queue_principal("launcher", || {
        state.api.remove(&"s".into(), &"cmd-compact".into())
    })
    .unwrap();
    let tail = calls.recv().await.unwrap();
    assert_eq!(tail.input.prompt.text, "queued");
    tail.complete();
    handle.wait(queued.submission_id).await.unwrap();
    let notification = tokio::time::timeout(std::time::Duration::from_secs(5), calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(notification.input.submission_id.as_str(), after[2].id);
    assert_eq!(notification.input.is_mute, Some(true));
    notification.complete();
    handle.wait_idle().await.unwrap();
    assert!(calls.try_recv().is_err());
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// State 统一发布快照和消费事件，消费事实复用同一提交标识。
#[tokio::test]
async fn queue_changes_publish_internal_events() {
    let test_context = support::context_test_context().await;
    let snapshots = Arc::new(Mutex::new(Vec::new()));
    let consumed = Arc::new(Mutex::new(Vec::new()));
    let mut guards = Vec::new();
    guards.push(
        test_context
            .ctx
            .on(Listener::<QueueSnapshotEvent>::sync({
                let sink = snapshots.clone();
                move |_, payload| {
                    sink.lock().unwrap().push(payload.properties.clone());
                    Ok(())
                }
            }))
            .unwrap(),
    );
    guards.push(
        test_context
            .ctx
            .on(Listener::<QueueConsumedEvent>::sync({
                let sink = consumed.clone();
                move |_, payload| {
                    sink.lock().unwrap().push(payload.properties.clone());
                    Ok(())
                }
            }))
            .unwrap(),
    );

    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let first = runtime.run_agent(request("s", "first")).await.unwrap();
    let control = calls.recv().await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();

    let steered = runtime.run_agent(request("s", "steer")).await.unwrap();
    let mut followup = request("s", "queued");
    followup.steer = Some(false);
    let queued = runtime.run_agent(followup).await.unwrap();

    // 立即启动的首项不产生队列事件，只有后两条等待输入进入快照。
    let recorded = snapshots.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[0]
            .queue
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["steer"]
    );
    assert_eq!(
        recorded[0].queue[0].submission_id,
        steered.submission_id.as_str()
    );
    assert_eq!(
        recorded[1]
            .queue
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["steer", "queued"]
    );
    assert!(
        consumed.lock().unwrap().is_empty(),
        "nothing has left the queue yet"
    );

    // 第一轮结束后残留的插队输入转入排队队列并立即成为下一轮：这是一次出队。
    control.complete();
    handle.wait(first.submission_id).await.unwrap();
    let next = calls.recv().await.unwrap();
    assert_eq!(next.input.prompt.text, "steer");
    {
        let recorded = consumed.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].items[0].submission_id,
            steered.submission_id.as_str()
        );
        assert_eq!(recorded[0].items[0].text, "steer");
    }
    next.complete();
    handle.wait(steered.submission_id).await.unwrap();

    // 第二条排队输入随后被取走：消费事实带它自己的提交标识。
    let tail = calls.recv().await.unwrap();
    assert_eq!(tail.input.prompt.text, "queued");
    {
        let recorded = consumed.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(
            recorded[1].items[0].submission_id,
            queued.submission_id.as_str()
        );
    }
    tail.complete();
    handle.wait(queued.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 已领取但未写入的插队输入仍占用统一的客户端额度。
#[tokio::test]
async fn steer_and_followup_share_capacity_until_confirmed() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(
        &test_context,
        RuntimeConfig {
            max_pending_inputs: 1,
            ..Default::default()
        },
    );
    runtime.run_agent(request("s", "first")).await.unwrap();
    let control = calls.recv().await.unwrap();

    let steered = runtime.run_agent(request("s", "steer")).await.unwrap();
    assert_eq!(steered.disposition, RunDisposition::Queued { position: 1 });
    assert_eq!(
        runtime
            .run_agent(request("s", "steer again"))
            .await
            .unwrap_err(),
        AgentError::QueueFull
    );
    let mut followup = request("s", "queued");
    followup.steer = Some(false);
    assert_eq!(
        runtime.run_agent(followup.clone()).await.unwrap_err(),
        AgentError::QueueFull
    );

    control.complete();
    let next = calls.recv().await.unwrap();
    assert_eq!(next.input.prompt.text, "steer");
    let queued = runtime.run_agent(followup).await.unwrap();
    assert_eq!(queued.disposition, RunDisposition::Queued { position: 1 });
    next.complete();
    let tail = calls.recv().await.unwrap();
    assert_eq!(tail.input.prompt.text, "queued");
    tail.complete();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 第一轮模型流先停住，让插队输入在下一轮上下文装配之前入队。
fn gated_tool_model(
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    requests: Arc<Mutex<Vec<Vec<model_access_contracts::inference::AdapterMessage>>>>,
) -> impl model_access_contracts::inference::LlmRuntimeApi {
    TestModel(move |_| {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        let requests = Arc::clone(&requests);
        Ok(prepared(move |call| {
            let index = {
                let mut requests = requests.lock().unwrap();
                requests.push(call.messages.clone());
                requests.len()
            };
            if index > 1 {
                return futures_util::stream::iter([final_answer()]).boxed();
            }
            futures_util::stream::once(async move {
                entered.notify_one();
                release.notified().await;
                tool_call_answer()
            })
            .flat_map(futures_util::stream::iter)
            .boxed()
        }))
    })
}

/// 并发查询计数期间出现新请求，旧回复或旧 Run 的迟到回复均不能恢复运行。
#[tokio::test]
async fn only_current_permission_epoch_resumes_the_active_run() {
    use permission_contracts::events::*;
    use session_state_contracts::{SessionStateService, SessionStatus};
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let host = Runtime::new(tokio::runtime::Handle::current());
    support::loop_services::publish_session_backed_context(&host).await;
    publish_model(
        &host,
        gated_tool_model(entered.clone(), release.clone(), Arc::default()),
    )
    .await;
    let (backend, mut queries, gate) = support::pending_asks::FakePendingAsks::gated_counts([0, 0]);
    support::pending_asks::publish_pending_asks(&host, backend.clone()).await;
    let ctx = host.context();
    let _activation = ctx.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = ctx.lease::<AgentRuntimeService>().unwrap();
    let state = ctx.lease::<SessionStateService>().unwrap();
    let sid = SessionId::from("approval");
    let receipt = runtime
        .api
        .run_agent(request("approval", "ask"))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    let ask = |id: &str| {
        ctx.emit::<PermissionRequestAsked>(PermissionRequestAsked::envelope(
            format!("ask-{id}"),
            "2026-12-19T00:00:00.000Z".into(),
            Some("approval"),
            None,
            PermissionRequestAskedProperties {
                request_id: id.into(),
                tool: "test".into(),
                input: Default::default(),
                extras: Default::default(),
                patterns: vec![],
                always: vec![],
                call_id: None,
                message_id: None,
                identity: None,
                is_danger: None,
            },
        ))
        .unwrap();
    };
    let reply = |id: &str| {
        ctx.emit::<PermissionRequestResolved>(PermissionRequestResolved::envelope(
            format!("reply-{id}"),
            "2026-12-19T00:00:00.000Z".into(),
            Some("approval"),
            None,
            PermissionRequestResolvedProperties {
                request_id: id.into(),
                outcome: PermissionRequestOutcome::Approved,
                reply: Some(PermissionReply::Once),
                extras: Default::default(),
                revision: 1,
                identity: None,
            },
        ))
        .unwrap();
    };
    let status = || state.api.get_status(&sid).unwrap().status;
    ask("a");
    assert_eq!(status(), SessionStatus::RequiresAction);
    reply("old-run");
    reply("a");
    tokio::time::timeout(std::time::Duration::from_secs(5), queries.recv())
        .await
        .unwrap()
        .unwrap();
    ask("b");
    gate.notify_one();
    tokio::task::yield_now().await;
    assert_eq!(status(), SessionStatus::RequiresAction);
    reply("b");
    gate.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while status() != SessionStatus::Busy {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(backend.calls().len(), 2);
    release.notify_one();
    runtime
        .api
        .wait_submission(&sid, &receipt.submission_id)
        .await
        .unwrap();
}

/// 第二条插队写入失败时，第一条按原 Run 结算，未写后缀保留原身份重新启动。
#[tokio::test]
async fn only_written_steer_prefix_belongs_to_the_active_run() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    let sessions = publish_sessions(&host).await;
    context_api.attach_sessions(&sessions);
    publish_model(
        &host,
        gated_tool_model(entered.clone(), release.clone(), Arc::default()),
    )
    .await;
    publish_turn_attachment_collection(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let sid = SessionId::from("partial");
    let first = runtime
        .api
        .run_agent(request("partial", "hello"))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    // 后续写入依次为工具调用、工具结果和两条插队输入。
    sessions.refuse_append_at(sessions.appended().len() + 4);
    let prefix = runtime
        .api
        .run_agent(request("partial", "prefix"))
        .await
        .unwrap();
    let suffix = runtime
        .api
        .run_agent(request("partial", "suffix"))
        .await
        .unwrap();
    release.notify_one();
    let origin = runtime
        .api
        .wait_submission(&sid, &first.submission_id)
        .await
        .unwrap();
    let written = runtime
        .api
        .wait_submission(&sid, &prefix.submission_id)
        .await
        .unwrap();
    let retried = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        runtime.api.wait_submission(&sid, &suffix.submission_id),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(written.run_id, origin.run_id);
    assert_ne!(retried.run_id, origin.run_id);
    assert!(matches!(retried.outcome, SubmissionOutcome::Executed(_)));
    for id in [prefix.submission_id, suffix.submission_id] {
        assert_eq!(
            sessions
                .appended()
                .iter()
                .filter(|message| message.head().id.0 == id.to_string())
                .count(),
            1
        );
    }
}

/// 上下文装配阶段通过附件收集 waterfall 一次性注入插队输入，并写入会话。
#[tokio::test]
async fn steer_input_is_injected_into_the_next_turn() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    let sessions = publish_sessions(&host).await;
    context_api.attach_sessions(&sessions);
    publish_model(
        &host,
        gated_tool_model(
            Arc::clone(&entered),
            Arc::clone(&release),
            Arc::clone(&requests),
        ),
    )
    .await;
    // 上下文插件的轮次开始收集：dispatch waterfall 并把插队输入写成会话消息。
    publish_turn_attachment_collection(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let session = SessionId::from("steer-session");
    let (observer, _fiber) =
        support::loop_services::loop_context(&host, cordis_plugin_sdk::InjectSpec::none()).await;
    let batches = Arc::new(Mutex::new(Vec::new()));
    let sink = batches.clone();
    let _guard = observer
        .on(Listener::<QueueConsumedEvent>::sync(move |_, payload| {
            sink.lock().unwrap().push(
                payload
                    .properties
                    .items
                    .iter()
                    .map(|item| item.submission_id.clone())
                    .collect::<Vec<_>>(),
            );
            Ok(())
        }))
        .unwrap();

    let first = runtime
        .api
        .run_agent(request("steer-session", "hello"))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("the first model request must start");
    // 第一轮模型请求进行中：插队输入不排队等待 Run 结束。
    let earlier = runtime
        .api
        .run_agent(request("steer-session", "earlier"))
        .await
        .unwrap();
    context
        .emit::<TaskNotification>(task_event(task_notification("steer-session")))
        .unwrap();
    let steered = runtime
        .api
        .run_agent(request("steer-session", "steer now"))
        .await
        .unwrap();
    assert_eq!(steered.disposition, RunDisposition::Queued { position: 2 });
    let mut queued = request("steer-session", "after current run");
    queued.steer = Some(false);
    let followup = runtime.api.run_agent(queued).await.unwrap();
    assert_eq!(followup.disposition, RunDisposition::Queued { position: 3 });
    assert!(batches.lock().unwrap().is_empty());
    release.notify_one();

    let report = runtime
        .api
        .wait_submission(&session, &first.submission_id)
        .await
        .unwrap();
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected an executed run: {report:?}");
    };
    assert_eq!(run.outcome, LoopOutcome::Completed);
    assert_eq!(run.turn_count, 2, "the tool call opens a second turn");

    let queued_report = runtime
        .api
        .wait_submission(&session, &followup.submission_id)
        .await
        .unwrap();
    assert_ne!(queued_report.run_id.as_ref(), Some(&run.run_id));
    assert!(matches!(
        queued_report.outcome,
        SubmissionOutcome::Executed(_)
    ));
    // 第二轮请求把插队输入作为最新的用户消息。
    assert_eq!(
        *batches.lock().unwrap(),
        vec![
            vec![
                earlier.submission_id.to_string(),
                steered.submission_id.to_string()
            ],
            vec![followup.submission_id.to_string()],
        ]
    );
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(
            requests[2].last().unwrap().content,
            model_access_contracts::inference::MessageContent::Text("after current run".into())
        );
        assert_eq!(
            requests[1].last().unwrap().content,
            model_access_contracts::inference::MessageContent::Text("steer now".into())
        );
    }
    // 插队输入同时写入会话：以 `steer` 为提供方类型的附件消息，正文只存这一份。
    let appended = sessions.appended();
    let attachments=appended.iter().filter(|message|matches!(message,context_management_contracts::session::Message::Attachment(body) if body.subtype==attachment_subtype::STEER)).collect::<Vec<_>>();
    assert_eq!(attachments.len(), 3);
    assert_eq!(attachments[0].head().id.0, earlier.submission_id.as_str());
    assert!(attachments[1].head().is_mute);
    assert_eq!(attachments[2].head().id.0, steered.submission_id.as_str());
    assert!(
        appended.iter().any(|message| {
            matches!(
                message,
                context_management_contracts::session::Message::Attachment(body)
                    if body.subtype == attachment_subtype::STEER
                        && body.content == serde_json::json!("steer now")
            )
        }),
        "the steer input must be persisted: {appended:?}"
    );
    // 插队输入没有独立的 Run，终态借用消费它的这次 Run 的报告。
    let steer_report = runtime
        .api
        .wait_submission(&session, &steered.submission_id)
        .await
        .unwrap();
    assert_eq!(steer_report.run_id.as_ref(), Some(&run.run_id));
    assert!(matches!(
        steer_report.outcome,
        SubmissionOutcome::Executed(_)
    ));
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 一条终态任务通知；`sessionID` 由调用方指定。
/// 把一条终态通知包进统一外层；标识逐次递增，互不相同。
fn task_event(
    properties: TaskNotificationProperties,
) -> task_jobs_contracts::EventEnvelope<TaskNotificationProperties> {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let event_id = format!("0192f0a1-7c3b-7cc8-9d2e-{sequence:012x}");
    let session_id = properties.session_id.clone();
    TaskNotification::envelope(
        event_id,
        "2026-12-16T00:00:00.000Z".into(),
        &session_id,
        properties,
    )
}

fn task_notification(session: &str) -> TaskNotificationProperties {
    TaskNotificationProperties {
        session_id: session.into(),
        task_id: "task_web".into(),
        tool_use_id: Some("toolu_web".into()),
        status: "completed".into(),
        output_file: "C:/tmp/task_web.out".into(),
        summary: "部署完成".into(),
        usage: None,
        foreground: None,
        cancelled: None,
        settled_at_ms: None,
        attributes: [(String::from("agent_type"), serde_json::json!("subagent"))]
            .into_iter()
            .collect(),
        routing: Default::default(),
    }
}

/// 一条带结算标识的终态通知：同一任务的不同结算用各自的时刻与摘要。
fn settled_notification(
    session: &str,
    summary: &str,
    settled_at: i64,
) -> TaskNotificationProperties {
    let mut properties = task_notification(session);
    properties.summary = summary.to_owned();
    properties.settled_at_ms = Some(settled_at);
    properties
}

/// `task.notification` 在 Run 进行中到达：通知按会话投进插队队列，下一轮请求以它为最新的
/// 用户消息，并同时写入会话转录。
#[tokio::test]
async fn task_notification_is_steered_into_the_next_turn() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    let sessions = publish_sessions(&host).await;
    context_api.attach_sessions(&sessions);
    publish_model(
        &host,
        gated_tool_model(
            Arc::clone(&entered),
            Arc::clone(&release),
            Arc::clone(&requests),
        ),
    )
    .await;
    publish_turn_attachment_collection(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let session = SessionId::from("task-notification-session");

    let first = runtime
        .api
        .run_agent(request("task-notification-session", "hello"))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("the first model request must start");
    // 后台任务在第一轮模型请求进行中进入终态：没有调用方 waiting，通知只能靠插队进入下一轮。
    context
        .emit::<TaskNotification>(task_event(task_notification("task-notification-session")))
        .expect("the notification must dispatch");
    context
        .emit::<TaskNotification>(task_event(task_notification("task-notification-session")))
        .expect("redelivery must be idempotent");
    release.notify_one();

    let report = runtime
        .api
        .wait_submission(&session, &first.submission_id)
        .await
        .unwrap();
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected an executed run: {report:?}");
    };
    assert_eq!(run.outcome, LoopOutcome::Completed);
    assert_eq!(run.turn_count, 2, "the tool call opens a second turn");
    let requests = requests.lock().unwrap().clone();
    let text = match &requests[1].last().unwrap().content {
        model_access_contracts::inference::MessageContent::Text(text) => text.clone(),
        other => panic!("the notification must be a text message: {other:?}"),
    };
    assert!(
        text.starts_with("[task.notification] task task_web status=completed"),
        "unexpected notification text: {text}"
    );
    assert!(text.contains("agent_type: subagent"));
    assert!(text.contains("summary:\n部署完成"));
    assert!(text.contains("output_file: C:/tmp/task_web.out"));
    // 通知同时写入会话：是一条 steer 附件消息，元数据就是通知正文；消息标记为 mute，
    // 会话服务不广播 message/created。
    assert_eq!(
        sessions
            .appended()
            .iter()
            .filter(|m| matches!(m,
        context_management_contracts::session::Message::Attachment(body)
        if body.content.as_str().is_some_and(|s|s.starts_with("[task.notification]"))))
            .count(),
        1
    );
    let persisted = sessions
        .appended()
        .into_iter()
        .find(|message| {
            matches!(
                message,
                context_management_contracts::session::Message::Attachment(body)
                    if body.subtype == attachment_subtype::STEER
                        && body.content == serde_json::Value::String(text.clone())
            )
        })
        .expect("the notification must be persisted");
    assert!(
        persisted.head().is_mute,
        "the notification must be a bypass message"
    );
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 同一任务被反复唤醒时每次结算各自送达：重复投递同一次结算幂等，后一次结算不能被丢掉。
///
/// 后台子代理每被唤醒一轮都会重新登记并结算一次，`task_id` 始终不变。投递键若只取任务编号，
/// 第二条起就会被实例当成重复输入丢掉，调用方再也收不到后续完成。
#[tokio::test]
async fn each_settlement_of_a_task_reaches_the_next_turn() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    let sessions = publish_sessions(&host).await;
    context_api.attach_sessions(&sessions);
    publish_model(
        &host,
        gated_tool_model(
            Arc::clone(&entered),
            Arc::clone(&release),
            Arc::clone(&requests),
        ),
    )
    .await;
    publish_turn_attachment_collection(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let session = SessionId::from("repeat-notification-session");

    let first = runtime
        .api
        .run_agent(request("repeat-notification-session", "hello"))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("the first model request must start");
    let first_turn = settled_notification(
        "repeat-notification-session",
        "第1轮完成",
        1_700_000_000_000,
    );
    let second_turn = settled_notification(
        "repeat-notification-session",
        "第2轮完成",
        1_700_000_000_001,
    );
    context
        .emit::<TaskNotification>(task_event(first_turn.clone()))
        .expect("the notification must dispatch");
    context
        .emit::<TaskNotification>(task_event(first_turn))
        .expect("redelivery must be idempotent");
    context
        .emit::<TaskNotification>(task_event(second_turn))
        .expect("a later settlement of the same task must dispatch");
    release.notify_one();

    let report = runtime
        .api
        .wait_submission(&session, &first.submission_id)
        .await
        .unwrap();
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected an executed run: {report:?}");
    };
    assert_eq!(run.outcome, LoopOutcome::Completed);

    let requests = requests.lock().unwrap().clone();
    let injected = requests[1]
        .iter()
        .filter_map(|message| match &message.content {
            model_access_contracts::inference::MessageContent::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        injected.contains("第1轮完成"),
        "the first settlement must be injected: {injected}"
    );
    assert!(
        injected.contains("第2轮完成"),
        "a later settlement is a new input, not a duplicate: {injected}"
    );
    assert_eq!(
        injected.matches("第1轮完成").count(),
        1,
        "the redelivered settlement must stay deduplicated: {injected}"
    );
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 会话没有在册实例时通知被丢弃：不为通知创建实例，也不留下任何状态。
#[tokio::test]
async fn task_notification_without_an_instance_is_dropped() {
    let host = Runtime::new(tokio::runtime::Handle::current());
    support::loop_services::publish_session_backed_context(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    context
        .emit::<TaskNotification>(task_event(task_notification("ghost-session")))
        .expect("the notification must dispatch");
    assert!(runtime.api.status(&"ghost-session".into()).is_err());
    assert!(runtime.api.list().unwrap().is_empty());
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 前台任务的终态已经作为工具结果返回，通知不再注入第二轮请求。
#[tokio::test]
async fn foreground_task_notifications_are_not_steered() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    let sessions = publish_sessions(&host).await;
    context_api.attach_sessions(&sessions);
    publish_model(
        &host,
        gated_tool_model(
            Arc::clone(&entered),
            Arc::clone(&release),
            Arc::clone(&requests),
        ),
    )
    .await;
    publish_turn_attachment_collection(&host).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let session = SessionId::from("foreground-task-session");

    let first = runtime
        .api
        .run_agent(request("foreground-task-session", "hello"))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("the first model request must start");
    let mut properties = task_notification("foreground-task-session");
    properties.foreground = Some(true);
    context
        .emit::<TaskNotification>(task_event(properties))
        .expect("the notification must dispatch");
    release.notify_one();

    let report = runtime
        .api
        .wait_submission(&session, &first.submission_id)
        .await
        .unwrap();
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected an executed run: {report:?}");
    };
    assert_eq!(run.turn_count, 2, "the tool call opens a second turn");
    let requests = requests.lock().unwrap().clone();
    assert!(
        !requests[1].iter().any(|message| matches!(
            &message.content,
            model_access_contracts::inference::MessageContent::Text(text)
                if text.contains("[task.notification]")
        )),
        "a foreground notification must not be injected again"
    );
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 实例空闲时通知以新 Run 执行：这是“会话被后台任务唤醒”的路径，与插队同一个受理入口。
#[tokio::test]
async fn task_notification_wakes_an_idle_session() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recording = Arc::clone(&requests);
    let model = TestModel(move |_| {
        let recording = Arc::clone(&recording);
        Ok(prepared(move |call| {
            recording.lock().unwrap().push(call.messages.clone());
            stream::iter([final_answer()]).boxed()
        }))
    });
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    let sessions = publish_sessions(&host).await;
    context_api.attach_sessions(&sessions);
    publish_model(&host, model).await;
    let context = host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    let session = SessionId::from("idle-task-session");

    let first = runtime
        .api
        .run_agent(request("idle-task-session", "hello"))
        .await
        .unwrap();
    runtime
        .api
        .wait_submission(&session, &first.submission_id)
        .await
        .unwrap();
    assert_eq!(requests.lock().unwrap().len(), 1);
    // 实例此刻空闲：没有活动 Run 可插队，通知以新的 Run 执行。
    context
        .emit::<TaskNotification>(task_event(task_notification("idle-task-session")))
        .expect("the notification must dispatch");
    for _ in 0..200 {
        if requests.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let requests = requests.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        2,
        "the notification must start a new run: {} requests",
        requests.len()
    );
    let text = match &requests[1].last().unwrap().content {
        model_access_contracts::inference::MessageContent::Text(text) => text.clone(),
        other => panic!("the notification must be a text message: {other:?}"),
    };
    assert!(
        text.starts_with("[task.notification] task task_web status=completed"),
        "unexpected notification text: {text}"
    );
    // 唤醒路径写出的通知消息同样是静音消息：消息照常落盘，但会话服务不广播它的
    // `session-management/message/created`，客户端不会把它当用户说过的话。
    let persisted = sessions
        .appended()
        .into_iter()
        .find(|message| {
            matches!(
                message,
                context_management_contracts::session::Message::User(_)
            ) && matches!(
                message.blocks().first(),
                Some(context_management_contracts::session::MessageBlock::Text { text: persisted })
                    if *persisted == text
            )
        })
        .expect("the notification must be persisted");
    assert!(
        persisted.head().is_mute,
        "the wake notification must be a bypass message"
    );
    // 等这次唤醒 Run 结束再关停，避免把在途 Run 当作退出失败。
    for _ in 0..200 {
        if runtime.api.status(&session).unwrap().agent_state.status == VisibilityStatus::Idle {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 受理时装配身份：根请求自成根，子请求继承父实例的根会话与根代理。
#[tokio::test]
async fn run_context_carries_the_agent_identity() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());

    let mut parent = request("parent", "start");
    parent.agent_options.agent_id = "agent-a".into();
    parent.agent_options.agent_name = "alpha".into();
    runtime.run_agent(parent).await.unwrap();
    let parent_control = calls.recv().await.unwrap();
    let parent_identity = parent_control.input.agent_context.identity.clone();
    assert_eq!(parent_identity.agent_id.as_str(), "agent-a");
    assert_eq!(parent_identity.main_agent_id.as_str(), "agent-a");
    assert_eq!(parent_identity.session_id.as_str(), "parent");
    assert_eq!(parent_identity.main_session_id.as_str(), "parent");
    assert_eq!(parent_identity.parent_agent_id, None);
    assert!(!parent_identity.is_descendant());
    parent_control.complete();

    let mut child = request("child", "start");
    child.agent_options.agent_id = "agent-b".into();
    child.agent_options.agent_name = "beta".into();
    child.agent_options.parent_agent_id = Some("agent-a".into());
    runtime.run_agent(child).await.unwrap();
    let child_control = calls.recv().await.unwrap();
    let child_identity = child_control.input.agent_context.identity.clone();
    assert_eq!(child_identity.agent_id.as_str(), "agent-b");
    // 寻址仍指向子会话，归属指向父实例的根。
    assert_eq!(child_identity.session_id.as_str(), "child");
    assert_eq!(child_identity.main_session_id.as_str(), "parent");
    assert_eq!(child_identity.main_agent_id.as_str(), "agent-a");
    assert_eq!(
        child_identity
            .parent_agent_id
            .as_ref()
            .map(|id| id.as_str()),
        Some("agent-a")
    );
    assert_eq!(
        child_identity
            .parent_session_id
            .as_ref()
            .map(|id| id.as_str()),
        Some("parent")
    );
    assert!(child_identity.is_descendant());
    child_control.complete();

    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// SDV: concurrent clients order by the actor's receipt, not by transport arrival.
#[tokio::test]
async fn concurrent_followups_run_once_in_receipt_order_without_a_second_writer() {
    const N: usize = 32;
    let ctx = support::context_test_context().await;
    let (runtime, mut calls) = controlled(
        &ctx,
        RuntimeConfig {
            max_pending_inputs: N,
            ..Default::default()
        },
    );
    let runtime = Arc::new(runtime);
    runtime.run_agent(request("busy", "head")).await.unwrap();
    let head = calls.recv().await.unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(N));
    let clients = (0..N).map(|i| {
        let runtime = runtime.clone();
        let barrier = barrier.clone();
        async move {
            let text = format!("operation-{i}");
            let mut input = request("busy", &text);
            input.steer = Some(false);
            barrier.wait().await;
            let receipt = runtime.run_agent(input).await.unwrap();
            let RunDisposition::Queued { position } = receipt.disposition else {
                panic!("second writer");
            };
            (position, text)
        }
    });
    let mut expected = futures_util::future::join_all(clients).await;
    expected.sort_by_key(|item| item.0);
    assert!(calls.try_recv().is_err());
    head.complete();
    for (index, (position, text)) in expected.into_iter().enumerate() {
        assert_eq!(position as usize, index + 1);
        let call = tokio::time::timeout(std::time::Duration::from_secs(5), calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.input.prompt.text, text);
        assert!(calls.try_recv().is_err());
        call.complete();
    }
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
    assert!(calls.try_recv().is_err());
}
