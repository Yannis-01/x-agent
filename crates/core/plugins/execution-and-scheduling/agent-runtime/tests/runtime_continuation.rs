//! Run 结算后的续推：Runtime 占位、询问监听器、复核后启动下一 Run。
//!
//! 本文件现在覆盖的是续推成立之前的前提：每条输入的来源和限额随受理进入队列，
//! 由活动 Run 原样交给 Loop。占位、询问与复核由后续任务接入后在这里补测试。

#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::AgentRuntimeController;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{mpsc, oneshot};

fn request(session: &str, text: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        session.into(),
        Prompt::text(text),
        AgentOptions::new(session.into(), "main"),
    )
}

/// 用户提交、未声明限额的输入以用户来源到达 Loop，限额是不设上限的默认值。
#[tokio::test]
async fn a_user_input_reaches_the_loop_with_a_user_origin_and_default_limits() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "hello")).await.unwrap();
    let driver = calls.recv().await.unwrap();
    assert_eq!(driver.input.origin, InputOrigin::User);
    assert_eq!(driver.input.limits, LoopLimits::default());
    driver.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 调用方在请求里声明的限额必须到达 Loop：经 run_agent 设置的限额对这次 Run 生效。
#[tokio::test]
async fn a_request_with_limits_reaches_the_loop_with_them() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let limits = LoopLimits {
        max_turns: Some(3),
        ..Default::default()
    };
    let mut limited = request("s", "hello");
    limited.limits = limits.clone();
    let receipt = runtime.run_agent(limited).await.unwrap();
    let driver = calls.recv().await.unwrap();
    assert_eq!(driver.input.limits, limits);
    assert_eq!(driver.input.origin, InputOrigin::User);
    driver.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 会话已有实例时，输入经复用实例的受理路径进入 Run；请求里的限额同样要到达 Loop。
#[tokio::test]
async fn a_request_with_limits_reaches_the_loop_when_the_instance_is_reused() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    // 第一条输入建立会话的实例，不带限额。
    let first = runtime.run_agent(request("s", "first")).await.unwrap();
    calls.recv().await.unwrap().complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(first.submission_id)
        .await
        .unwrap();
    let limits = LoopLimits {
        max_turns: Some(3),
        ..Default::default()
    };
    let mut limited = request("s", "second");
    limited.limits = limits.clone();
    let receipt = runtime.run_agent(limited).await.unwrap();
    let driver = calls.recv().await.unwrap();
    assert_eq!(driver.input.limits, limits);
    assert_eq!(driver.input.origin, InputOrigin::User);
    driver.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

struct Driver {
    input: LoopInput,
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
