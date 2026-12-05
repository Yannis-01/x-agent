//! 通过可控制完成时机的 Loop 句柄验证调度、代次隔离和终态交付。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{
    AgentRuntimeController, AgentRuntimePlugin, DefaultLoopFactory,
};
use cordis_plugin_sdk::Runtime;
use core_contracts::SessionId;
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{ContentBlock, ModelTargetOptions, PrepareCallOptions};

mod support;
use support::loop_services::{
    TestContext, TestModel, final_answer, prepared, publish_context, publish_model, reply,
};

fn request(session: &str, text: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        session.into(),
        Prompt::text(text),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

#[tokio::test]
async fn queued_run_uses_context_and_model_services() {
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
    publish_context(&host, TestContext::default()).await;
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

/// 调用方未指定模型时实例快照保持 `None`，不把运行时默认值当作真实模型写进实例。
#[tokio::test]
async fn unspecified_model_stays_empty_in_the_instance_snapshot() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "hello")).await.unwrap();
    let control = calls.recv().await.unwrap();
    assert_eq!(control.input.agent_context.model, None);
    control.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 未指定模型时不提交模型目标；显式指定时按规范化后的快照提交。
#[tokio::test]
async fn model_target_is_sent_only_for_a_specified_model() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&observed);
    let model = TestModel(move |options: Option<PrepareCallOptions>| {
        recorder
            .lock()
            .unwrap()
            .push(options.and_then(|options| options.target));
        Ok(prepared(|_| stream::iter([final_answer()]).boxed()))
    });
    let host = Runtime::new(tokio::runtime::Handle::current());
    publish_context(&host, TestContext::default()).await;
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
    options.model = Some(ModelRef::new(" provider ", " model "));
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
            Some(ModelTargetOptions {
                route: Some("provider".into()),
                model_id: Some("model".into()),
            }),
            "the specified model is trimmed and forwarded as the target"
        );
    }

    let mut invalid = AgentOptions::new("agent".into(), "assistant");
    invalid.model = Some(ModelRef::new(" ", "model"));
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
    publish_context(&host, TestContext::default()).await;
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
    publish_context(&host, TestContext::default()).await;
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
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{mpsc, oneshot};

struct Driver {
    input: LoopInput,
    aborts: Arc<AtomicUsize>,
    interrupting: Arc<AtomicBool>,
    reply: oneshot::Sender<LoopReport>,
}
impl Driver {
    fn report(&self) -> LoopReport {
        let i = &self.input;
        LoopReport::completed(
            i.runtime_id.clone(),
            i.session_id.clone(),
            i.agent_instance_id.clone(),
            i.submission_id.clone(),
            i.run_id.clone(),
        )
    }
    fn complete(self) {
        let report = self.report();
        self.reply.send(report).unwrap();
    }
}
struct Factory(mpsc::UnboundedSender<Driver>);
struct Controlled {
    input: LoopInput,
    tx: mpsc::UnboundedSender<Driver>,
    aborts: Arc<AtomicUsize>,
    interrupting: Arc<AtomicBool>,
}
impl LoopFactory for Factory {
    type Handle = Controlled;
    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        if input.prompt.text == "create-fails" {
            return Err(LoopCreateError {
                reason: "factory failure".into(),
            });
        }
        Ok(Controlled {
            input,
            tx: self.0.clone(),
            aborts: Arc::default(),
            interrupting: Arc::new(AtomicBool::new(false)),
        })
    }
}
impl LoopHandle for Controlled {
    fn run_id(&self) -> &RunId {
        &self.input.run_id
    }
    fn status(&self) -> LoopStatus {
        if self.interrupting.load(Ordering::SeqCst) || self.input.cancellation.is_cancelled() {
            LoopStatus::Interrupting
        } else {
            LoopStatus::Running
        }
    }
    fn abort(&self) -> AbortResult {
        assert!(self.input.cancellation.is_cancelled());
        self.aborts.fetch_add(1, Ordering::SeqCst);
        AbortResult::Accepted
    }
    async fn run(&self) -> LoopReport {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Driver {
                input: self.input.clone(),
                aborts: self.aborts.clone(),
                interrupting: self.interrupting.clone(),
                reply,
            })
            .ok()
            .unwrap();
        rx.await
            .expect("deliberately dropped reply simulates a panicking loop")
    }
}
fn controlled(
    test_context: &support::ContextTestContext,
    config: RuntimeConfig,
) -> (
    AgentRuntimeController<Factory>,
    mpsc::UnboundedReceiver<Driver>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        AgentRuntimeController::with_delegates(test_context.ctx.clone(), config, Factory(tx))
            .unwrap(),
        rx,
    )
}

/// Loop 自中断（未经 abort）也应从实时句柄进入快照与订阅流。
#[tokio::test]
async fn loop_interrupting_is_visible_in_status_and_subscription_without_abort() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "status")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let driver = calls.recv().await.unwrap();
    let mut updates = handle.subscribe_status();

    driver.interrupting.store(true, Ordering::SeqCst);
    let snapshot = handle.status();
    assert_eq!(snapshot.status, AgentStatus::Interrupting);
    assert_eq!(snapshot.loop_status, Some(LoopStatus::Interrupting));
    assert!(
        !snapshot.abort_requested,
        "Interrupting must come from observation, not an abort request"
    );

    tokio::time::timeout(std::time::Duration::from_secs(1), updates.changed())
        .await
        .expect("watch must observe the refreshed loop status")
        .expect("watch sender must stay alive");
    let published = updates.borrow().clone();
    assert_eq!(published.status, AgentStatus::Interrupting);
    assert_eq!(published.loop_status, Some(LoopStatus::Interrupting));
    assert!(
        !published.abort_requested,
        "the published snapshot must also be observation-driven"
    );

    driver.complete();
    handle.wait(receipt.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 状态未变化时重复读取快照不推进版本；真实变化只发布一次。
#[tokio::test]
async fn status_reads_do_not_advance_version_until_the_loop_status_changes() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "version")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let driver = calls.recv().await.unwrap();
    let updates = handle.subscribe_status();

    let first = handle.status();
    assert_eq!(first.status, AgentStatus::Running);
    assert_eq!(first.loop_status, Some(LoopStatus::Running));
    let second = handle.status();
    assert_eq!(
        second.version, first.version,
        "a stable read must not republish"
    );
    assert_eq!(second.status, first.status);
    assert_eq!(second.loop_status, first.loop_status);
    assert_eq!(updates.borrow().clone(), first);

    driver.interrupting.store(true, Ordering::SeqCst);
    let observed = handle.status();
    assert_eq!(observed.status, AgentStatus::Interrupting);
    assert_eq!(observed.loop_status, Some(LoopStatus::Interrupting));
    assert_eq!(
        observed.version,
        first.version + 1,
        "a real observation change must publish exactly once"
    );
    assert_eq!(updates.borrow().clone(), observed);

    let stable = handle.status();
    assert_eq!(stable.version, observed.version);
    assert_eq!(stable.status, observed.status);
    assert_eq!(stable.loop_status, observed.loop_status);
    assert_eq!(updates.borrow().clone(), stable);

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
    assert!(control.input.agent_context.source.is_empty());
    assert_eq!(other.input.agent_context.source, "compact");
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
    assert!(Arc::ptr_eq(&context, &second.input.agent_context));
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
    let result = handle.wait(pending.submission_id).await.unwrap();
    assert_eq!(result.outcome, SubmissionOutcome::CancelledBeforeStart);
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
        assert_eq!(handle.status().status, AgentStatus::Faulted);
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

/// 失败原因必须同时出现在已执行报告及被跳过的后续提交中。
#[tokio::test]
async fn failed_run_preserves_errors_and_settles_queued_followups() {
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
    assert_eq!(
        handle.wait(queued.submission_id).await.unwrap().outcome,
        SubmissionOutcome::NotProcessed(NotProcessedReason::Failed {
            run_id,
            errors: vec![failure()]
        })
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
    assert_eq!(handle.status().status, AgentStatus::Disposing);
    assert!(!handle.status().abort_requested);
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
    first_request.agent_options.tool_policy = Some(ToolPolicy {
        allow: Some(vec![" tool ".into(), "tool".into(), " ".into()]),
        deny: vec!["blocked".into()],
    });
    let first = runtime.run_agent(first_request.clone()).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let first_call = calls.recv().await.unwrap();
    let first_run = first_call.input.run_id.clone();
    let policy = first_call
        .input
        .agent_context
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
