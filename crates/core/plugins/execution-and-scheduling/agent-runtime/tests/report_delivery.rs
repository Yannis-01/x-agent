//! 将历史容量限制为一条，验证已注册的等待者仍能领取被立即淘汰的结果。
//!
//! 第一个 Run 由可放行的 Loop 句柄挂住，排队位置才是确定的；`dispose` 打开闸门后
//! 队列按 `Closing` 结算，等待者仍能拿到自己那条输入的终态。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{
    AgentRuntimeController,
    v2::runtime::{InputObserver, RuntimeLoopFactory},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

mod support;

/// 第一个 Run 的闸门：`dispose` 触发的取消把它打开，`run` 才返回。
struct Gate {
    /// 等待首项确认，再断言后续输入位置。
    confirmed: tokio::sync::Notify,
    /// 处置时才打开。
    open: AtomicBool,
    /// 打开时唤醒唯一的运行。
    signal: tokio::sync::Notify,
}

struct GateLoop {
    /// 显式报告首项已由受控执行器接管。
    observer: Option<Arc<dyn InputObserver>>,
    input: LoopInput,
    gate: Arc<Gate>,
}

impl LoopHandle for GateLoop {
    async fn run(&self) -> LoopReport {
        let input = &self.input;
        self.observer
            .as_ref()
            .unwrap()
            .confirm_first(&input.session_id, &input.run_id, &input.submission_id)
            .unwrap();
        self.gate.confirmed.notify_one();
        while !self.gate.open.load(Ordering::SeqCst) {
            self.gate.signal.notified().await;
        }
        let i = &self.input;
        LoopReport::completed(
            i.runtime_id.clone(),
            i.session_id.clone(),
            i.agent_instance_id.clone(),
            i.submission_id.clone(),
            i.run_id.clone(),
        )
    }

    fn run_id(&self) -> &RunId {
        &self.input.run_id
    }

    fn status(&self) -> LoopStatus {
        LoopStatus::Running
    }

    fn abort(&self) -> AbortResult {
        self.gate.open.store(true, Ordering::SeqCst);
        self.gate.signal.notify_one();
        AbortResult::Accepted
    }
}

struct GateFactory {
    /// 显式报告首项已由受控执行器接管。
    observer: Option<Arc<dyn InputObserver>>,
    /// 用于暂停执行。
    gate: Arc<Gate>,
}

impl RuntimeLoopFactory for GateFactory {
    /// 将接管回调传给本次受控执行。
    fn with_input_observer(mut self, observer: Arc<dyn InputObserver>) -> Self {
        self.observer = Some(observer);
        self
    }
}

impl LoopFactory for GateFactory {
    type Handle = GateLoop;

    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        Ok(GateLoop {
            observer: self.observer.clone(),
            input,
            gate: self.gate.clone(),
        })
    }
}

#[tokio::test]
async fn already_waiting_observer_receives_queued_report_even_after_eviction() {
    let config = RuntimeConfig {
        outcome_capacity: 1,
        ..Default::default()
    };
    let test_context = support::context_test_context().await;
    let gate = Arc::new(Gate {
        confirmed: tokio::sync::Notify::new(),
        open: AtomicBool::new(false),
        signal: tokio::sync::Notify::new(),
    });
    let runtime = AgentRuntimeController::with_delegates(
        test_context.ctx.clone(),
        config,
        GateFactory {
            gate: gate.clone(),
            observer: None,
        },
    )
    .unwrap();
    let request = RunAgentRequest::new(
        "session".into(),
        Prompt::text("hello"),
        AgentOptions::new("agent".into(), "assistant"),
    );
    let session = request.session_id.clone();
    runtime.run_agent(request.clone()).await.unwrap();
    gate.confirmed.notified().await;
    let first_queued = runtime.run_agent(request.clone()).await.unwrap();
    let last_queued = runtime.run_agent(request).await.unwrap();
    assert_eq!(
        first_queued.disposition,
        RunDisposition::Queued { position: 1 }
    );
    assert_eq!(
        last_queued.disposition,
        RunDisposition::Queued { position: 2 }
    );

    let handle = runtime.get(&session).unwrap();
    let wait = handle.wait(first_queued.submission_id.clone());
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());

    handle.dispose().await.unwrap();
    let delivered = wait.await.unwrap();
    assert_eq!(delivered.submission_id, first_queued.submission_id);
    assert_eq!(
        delivered.outcome,
        SubmissionOutcome::NotProcessed(NotProcessedReason::Closing)
    );
    assert_eq!(
        handle.wait(first_queued.submission_id).await.unwrap_err(),
        AgentError::ReportExpired
    );
}
