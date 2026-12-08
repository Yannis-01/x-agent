use super::*;
use agent_runtime_contracts::execution_and_scheduling::{LoopLimits, LoopOutcome, Prompt};
use cordis_plugin_sdk::Listener;
use core_contracts::ErrorCategory;
use loop_services::{TestModel, prepared};
use model_access_contracts::inference::{Chunk, LlmRuntimeApi};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Sender},
};
use futures_util::StreamExt;
use std::sync::mpsc::Receiver;

#[tokio::test]
async fn settled_turn_is_cleared_before_run_returns() {
    for (max_tool_calls, outcome) in [
        (None, LoopOutcome::Completed),
        (Some(0), LoopOutcome::Stopped),
    ] {
        let input = LoopInput {
            runtime_id: "runtime".into(),
            session_id: "session".into(),
            agent_instance_id: "instance".into(),
            submission_id: "submission".into(),
            run_id: "run".into(),
            prompt: Prompt::text("test"),
            agent_context: Default::default(),
            cancellation: Default::default(),
        };
        let limits = LoopLimits {
            max_tool_calls,
            ..Default::default()
        };
        let handle =
            DefaultLoopHandle::new(input.clone(), LoopEngine::new().with_limits(limits.clone()));
        let mut ctx = LoopContext::for_test(input, limits);
        handle.control.lock().unwrap().status = LoopStatus::Running;

        handle.execute(&mut ctx).await;

        assert_eq!(ctx.report.outcome, outcome);
        assert_eq!(ctx.report.turns.len(), 1);
        assert!(ctx.report.turns[0].finalize_complete);
        assert!(!ctx.report.turns[0].turn_id.is_empty());
        assert!(ctx.current_turn().turn_id.is_empty());
    }
}

#[path = "../../../support/loop_services.rs"]
mod loop_services;

/// 把一次状态迁移停在“已登记、未通知”的位置，由测试决定何时继续。
struct TransitionGate {
    armed: AtomicBool,
    reached: Sender<()>,
    wait_reached: Mutex<Receiver<()>>,
    resume: Sender<()>,
    wait_resume: Mutex<Receiver<()>>,
}

impl TransitionGate {
    fn new() -> Arc<Self> {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        Arc::new(Self {
            armed: AtomicBool::new(false),
            reached: reached_tx,
            wait_reached: Mutex::new(reached_rx),
            resume: resume_tx,
            wait_resume: Mutex::new(resume_rx),
        })
    }

    /// 只拦住下一次状态通知。
    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    fn callback(self: &Arc<Self>) -> Arc<dyn Fn() + Send + Sync> {
        let gate = Arc::clone(self);
        Arc::new(move || {
            if gate.armed.swap(false, Ordering::SeqCst) {
                gate.reached.send(()).unwrap();
                gate.wait_resume.lock().unwrap().recv().unwrap();
            }
        })
    }

    /// 等到被拦住的那次通知已经到达暂停点。
    fn wait_reached(&self) {
        self.wait_reached.lock().unwrap().recv().unwrap();
    }

    /// 放行被拦住的那次通知。
    fn release(&self) {
        self.resume.send(()).unwrap();
    }
}

fn status_input() -> LoopInput {
    LoopInput {
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("hello"),
        cancellation: Default::default(),
    }
}

fn waiting_model(started: Arc<tokio::sync::Notify>) -> impl LlmRuntimeApi {
    TestModel(move |_| {
        let started = started.clone();
        Ok(prepared(move |call| {
            futures_util::stream::once(async move {
                started.notify_one();
                call.signal.cancelled().await;
                Chunk::Finish(Err(ErrorCategory::Cancelled.into()))
            })
            .boxed()
        }))
    })
}

/// 按发出顺序记录状态迁移。
fn observe_status(ctx: &PluginRunContext) -> Arc<Mutex<Vec<(LoopStatus, LoopStatus)>>> {
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&statuses);
    ctx.on::<LoopStatusEvent>(Listener::sync(move |_, notice: LoopStatusNotification| {
        observed.lock().unwrap().push((notice.previous, notice.current));
        Ok(())
    }))
    .unwrap();
    statuses
}

const ORDERED_TRANSITIONS: [(LoopStatus, LoopStatus); 3] = [
    (LoopStatus::Idle, LoopStatus::Running),
    (LoopStatus::Running, LoopStatus::Interrupting),
    (LoopStatus::Interrupting, LoopStatus::Idle),
];

/// 中止已登记但通知未发出时运行结束：通知仍按迁移顺序发出，回到 Idle 的是最后一条。
#[tokio::test]
async fn ut_abort_notification_held_until_run_settles_keeps_transition_order() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (_runtime, plugin_ctx) = loop_services::model_context(waiting_model(started.clone())).await;
    let statuses = observe_status(&plugin_ctx);
    let gate = TransitionGate::new();
    let handle = Arc::new(
        DefaultLoopHandle::new(status_input(), LoopEngine::new().with_plugin_ctx(plugin_ctx))
            .with_transition_gate(gate.callback()),
    );
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    gate.arm();
    let aborting = {
        let handle = Arc::clone(&handle);
        std::thread::spawn(move || handle.abort())
    };
    gate.wait_reached();
    let report = tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    gate.release();
    assert_eq!(aborting.join().unwrap(), AbortResult::Accepted);
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(*statuses.lock().unwrap(), ORDERED_TRANSITIONS);
}

/// 运行刚登记 Running、通知未发出时被中止：先通知 Idle → Running，再通知 Running → Interrupting。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ut_abort_during_start_is_notified_after_running() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (_runtime, plugin_ctx) = loop_services::model_context(waiting_model(started.clone())).await;
    let statuses = observe_status(&plugin_ctx);
    let gate = TransitionGate::new();
    let handle = Arc::new(
        DefaultLoopHandle::new(status_input(), LoopEngine::new().with_plugin_ctx(plugin_ctx))
            .with_transition_gate(gate.callback()),
    );
    gate.arm();
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    gate.wait_reached();
    assert_eq!(handle.abort(), AbortResult::Accepted);
    gate.release();
    let report = tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(*statuses.lock().unwrap(), ORDERED_TRANSITIONS);
}
