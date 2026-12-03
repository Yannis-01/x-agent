//! 通过可控制完成时机的 Loop 句柄验证调度、代次隔离和终态交付。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{AgentHandle, AgentRuntimeService};
use codeagent_plugin_agent_runtime::{DefaultLoopFactory, v2::runtime::PersistentTurnReport};
use core_contracts::SessionId;

mod support;

fn request(session: &str, text: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        session.into(),
        Prompt::text(text),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

/// 轮询实例快照直到满足条件；超时报告最后一次观测。
async fn wait_for_snapshot<H: LoopHandle + 'static>(
    handle: &AgentHandle<H>,
    predicate: impl Fn(&AgentSnapshot) -> bool,
) -> AgentSnapshot {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let snapshot = handle.status();
        if predicate(&snapshot) {
            return snapshot;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "snapshot condition was not reached: {snapshot:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// SQLite 标识按原值区分，达到容量时可回收空闲持久代次。
#[tokio::test]
async fn persistent_slots_keep_exact_ids_and_recycle_an_idle_generation() {
    let test_context = support::test_context().await;
    let runtime = AgentRuntimeService::with_delegates(
        test_context.ctx.clone(),
        RuntimeConfig {
            max_instances: 1,
            ..Default::default()
        },
        DefaultLoopFactory::default(),
        InMemorySessionDelegate::default(),
    )
    .unwrap();
    let spaced = SessionId::from(" session ");
    let plain = SessionId::from("session");
    let complete = async |_| {
        (
            PersistentTurnReport {
                outcome: LoopOutcome::Completed,
                reply: Some("reply".into()),
                usage: UsageSummary::default(),
            },
            (),
        )
    };
    runtime
        .run_persistent_turn(spaced.clone(), "first".into(), complete)
        .await
        .unwrap();
    let first = runtime.persistent_handle(&spaced).unwrap();
    assert_eq!(first.identity().session_id, spaced);
    assert!(runtime.persistent_handle(&plain).is_none());

    runtime
        .run_persistent_turn(plain.clone(), "second".into(), complete)
        .await
        .unwrap();
    let second = runtime.persistent_handle(&plain).unwrap();
    assert_ne!(
        first.identity().agent_instance_id,
        second.identity().agent_instance_id
    );
    assert!(runtime.persistent_handle(&spaced).is_none());
    assert_eq!(first.status().status, AgentStatus::Disposed);
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 宿主执行的 Run 没有 Loop 句柄可轮询，关闭必须在受理门禁内直接登记观测到的中断。
#[tokio::test]
async fn shutdown_marks_a_hosted_run_disposing_and_interrupting() {
    let test_context = support::test_context().await;
    let runtime = Arc::new(
        AgentRuntimeService::with_delegates(
            test_context.ctx.clone(),
            RuntimeConfig::default(),
            DefaultLoopFactory::default(),
            InMemorySessionDelegate::default(),
        )
        .unwrap(),
    );
    let session = SessionId::from("hosted");
    let (started, started_rx) = oneshot::channel::<()>();
    let (release, release_rx) = oneshot::channel::<()>();
    let hosted_run = {
        let runtime = runtime.clone();
        let session = session.clone();
        tokio::spawn(async move {
            runtime
                .run_persistent_turn(session, "turn".into(), async move |_cancellation| {
                    started.send(()).ok();
                    let _ = release_rx.await;
                    (
                        PersistentTurnReport {
                            outcome: LoopOutcome::Completed,
                            reply: Some("reply".into()),
                            usage: UsageSummary::default(),
                        },
                        (),
                    )
                })
                .await
        })
    };
    started_rx.await.unwrap();
    let handle = runtime.persistent_handle(&session).unwrap();
    let running = wait_for_snapshot(&handle, |snapshot| {
        snapshot.status == AgentStatus::Running && snapshot.loop_status == Some(LoopStatus::Running)
    })
    .await;
    assert!(!running.abort_requested);
    assert!(running.active_run.is_some());

    let shutdown = {
        let runtime = runtime.clone();
        tokio::spawn(async move { runtime.shutdown(ShutdownMode::AbortActive).await })
    };
    let disposing = wait_for_snapshot(&handle, |snapshot| {
        snapshot.status == AgentStatus::Disposing
            && snapshot.loop_status == Some(LoopStatus::Interrupting)
    })
    .await;
    assert!(
        !disposing.abort_requested,
        "shutdown must not fabricate an abort request"
    );

    release.send(()).unwrap();
    hosted_run.await.unwrap().unwrap();
    shutdown.await.unwrap().unwrap();
}

/// 旧句柄应能领取已结算报告，且无法取消同会话的新代次。
#[tokio::test]
async fn run_is_waitable_after_disposal_and_new_generation_is_distinct() {
    let test_context = support::test_context().await;
    let runtime = AgentRuntimeService::with_delegates(
        test_context.ctx.clone(),
        RuntimeConfig::default(),
        DefaultLoopFactory::default(),
        InMemorySessionDelegate::default(),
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
use codeagent_plugin_agent_runtime::InMemorySessionDelegate;
use std::sync::{
    Arc,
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
    test_context: &support::TestContext,
    config: RuntimeConfig,
) -> (
    AgentRuntimeService<Factory, InMemorySessionDelegate>,
    mpsc::UnboundedReceiver<Driver>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        AgentRuntimeService::with_delegates(
            test_context.ctx.clone(),
            config,
            Factory(tx),
            InMemorySessionDelegate::default(),
        )
        .unwrap(),
        rx,
    )
}

/// Loop 自中断（未经 abort）也应从实时句柄进入快照与订阅流。
#[tokio::test]
async fn loop_interrupting_is_visible_in_status_and_subscription_without_abort() {
    let test_context = support::test_context().await;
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
    let test_context = support::test_context().await;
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
    let test_context = support::test_context().await;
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
    let parallel = runtime.run_agent(request("b", "other")).await.unwrap();
    let other = calls.recv().await.unwrap();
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
    let test_context = support::test_context().await;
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
        let test_context = support::test_context().await;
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
    let test_context = support::test_context().await;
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
    let test_context = support::test_context().await;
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
    let test_context = support::test_context().await;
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
    assert_eq!(
        first_call.input.agent_context.tool_policy.allow,
        Some(vec!["tool".into()])
    );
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
